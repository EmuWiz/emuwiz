//! Phase 4 Stage A: the shared address binding for cores that expose their
//! work RAM only through RetroArch's `READ_CORE_RAM` / `WRITE_CORE_RAM`.
//! The pure part (no I/O, no process, no clock).
//!
//! **Tier A, for the reviewer.** Design: ledger
//! `2026-12-01-excalibur-phase4/STAGE-A-WRITE-SAFETY-DRAFT-rev3.md` with
//! VULCAN's conditions N1-N7 (`STAGE-A-ACCEPTANCE-CONDITIONS.md`), accepted
//! by the owner 2026-12-01 for protected Cheat Finder sessions only.
//!
//! RetroArch checks nothing here (1.21.0 `command.c`): the address is looked
//! up once, for the first byte, and a longer command runs past the region
//! into RetroArch's own memory; a write has no reply; a further token, a
//! trailing space or a non-hex token writes on and on. A command for ONE
//! byte is always inside a region or refused. So:
//!
//! - Command text exists only as [`RamRead::line`] and [`RamWrite::line`].
//!   Both types have private fields and are made only by a checked
//!   constructor: a read by a [`RamMap`] that was verified for this session
//!   (or a one-byte [`RamRead::probe`]), a write by [`RamMap::write`], one
//!   byte, inside the binding's PROVED span.
//! - [`check_batch_text`] parses a finished batch again, strictly, before it
//!   may be sent: only the exact forms above, nothing else.
//! - [`RamMap::verify`] (rule R1) accepts the memory RetroArch itself logs
//!   for the running game, and nothing looser.
//!
//! People, searches and saved cheats use the machine's own (CPU) addresses.
//! The binding turns one into RetroArch's offset ([`Binding::wire`]); on the
//! Mega Drive the bytes of each 16-bit word are swapped.

use super::retroarch_stdin::protocol::Parsed;
use super::write::{Refusal, Span};

/// Largest system RAM any binding has (Nintendo 64, 8 MiB of RDRAM).
pub const MAX_SYSTEM_RAM: u32 = 0x80_0000;
/// Largest total (system RAM and save RAM) that is probed.
pub const MAX_TOTAL: u32 = 0x100_0000;
/// Largest single read. RetroArch's reply buffer is `40 + 3n`, and the reply
/// line must fit the link's line limit; this is far below both.
pub const MAX_READ: u32 = 0x4000;
/// Registration lines kept. A core that registers more is not bound.
pub const MAX_ROWS: usize = 8;

/// How RetroArch's offset relates to the machine's address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// offset = address - base.
    Identity,
    /// The two bytes of each 16-bit word are swapped (Mega Drive).
    Swap16,
    /// The four bytes of each 32-bit word are reversed (Nintendo 64 RDRAM
    /// in parallel_n64: measured, CALIBURN 2026-12-02, Super Mario 64's code
    /// at its entry point equals the ROM only under `offset ^ 3`).
    Swap32,
}

/// What RetroArch called a region when it registered it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionKind {
    SystemRam,
    SaveRam,
}

/// One registration line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub len: u32,
    pub kind: RegionKind,
    pub start: u32,
}

const fn system(len: u32) -> Row {
    Row {
        len,
        kind: RegionKind::SystemRam,
        start: 0,
    }
}

const fn save(len: u32, start: u32) -> Row {
    Row {
        len,
        kind: RegionKind::SaveRam,
        start,
    }
}

const fn span(base: u32, len: u32) -> Span {
    Span {
        start: base,
        end: base as u64 + len as u64,
    }
}

/// One measured emulator, core and machine (rows M1 and M2).
#[derive(Debug, PartialEq, Eq)]
pub struct Binding {
    pub profile_id: &'static str,
    /// `GET_STATUS` system name. Not proof of the machine: the same for the
    /// Mega Drive, Master System and Game Gear.
    pub system: &'static str,
    /// The machine's address of the first byte of system RAM.
    pub base: u32,
    /// System RAM RetroArch must report.
    pub system_len: u32,
    /// Writable length from `base`: what calibration proved, first to last
    /// byte. Never save RAM.
    pub proved_len: u32,
    /// `base` for `proved_len`, as the allowlist R4 takes it.
    pub writable: [Span; 1],
    pub layout: Layout,
    /// The registration set measured. Writes need its first row (SYSTEM
    /// RAM at 0 with `system_len`); rows after it may only be save RAM, of
    /// any size (a game's save chip), and are never written.
    pub rows: &'static [Row],
    /// SHA-256 of the emulator and core the calibration ran on: known good,
    /// so the automatic check is not needed. Never the only way in.
    pub exe_sha256: &'static str,
    pub core_sha256: &'static str,
    pub content: ContentRule,
}

/// Which games a binding may change (positive list).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentRule {
    MegaDrive,
    Snes,
    PcEngine,
    MasterSystem,
    GameGear,
    Nintendo64,
    NintendoDs,
    Commodore64,
    AmstradCpc,
    Msx,
    Atari8Bit,
}

/// The RetroArch (1.21.0) the measured cores below ran on. Any other version
/// is held to the same live proof of the memory; changing values then needs
/// the automatic check ([`super::retroarch_stdin::build_check`]).
pub(super) const EXE: &str = "07ecc7728586b3297c7b9101738a03d6f40fd6b6d87911ba051318eb7fdbd4e8";
const GENESIS_PLUS_GX: &str = "6c2d445e98cbc35456980eb20f8051ee7bd904ae5f9bb986b4f620802afa169a";
const PICODRIVE: &str = "7ae16ad3744f22e81b9bc57cf45e1ec336656aab4897412855ce4a4c93e920ed";
const SNES9X: &str = "9d3106f176219204e13e354980b6d58913738326827aa0a6f591e0e6abfdd14c";
const MEDNAFEN_PCE: &str = "aa8577cb8daf6c4646f763e4ff4689dfd5c88e272628df920db2a4718877d094";
const MEDNAFEN_PCE_FAST: &str = "a5675476f0ee2223d59ace6ef851a8ae2e588ea56c8a81a9716f45b716a44547";
// CALIBURN 2026-12-02 (ledger caliburn/FINDINGS.md, real games): the
// distro's mupen64plus_next is a link to this file, so it is one row.
const PARALLEL_N64: &str = "500680aacf4b5ee00b6c6846b9f7da7be00c57b95460b609b88bcdb52e9a9bef";
const MELONDS: &str = "769708f23993cf5c514f8b76331a4c84dafdf9455be25612cd056033dfadd554";
const NOODS: &str = "608eecf1c2df44b5fb4ac2eade7eaf24ea6bf0a020cc1be7b4f9cf9f9ed696a4";
const DESMUME2015: &str = "84803c79a42d4c83a8a43de09f04857a8417ac90862ad4ff0bf89f84d750b2e1";

// EXCALIBUR 2026-12-13 (ledger 2026-12-13-excalibur-classic/home-computers):
// Dropzone, Bombfusion, 1942 and Donkey Kong. Each: one registration, the
// first, last and bank-edge bytes written, read back and restored while
// paused, the game running on, and a cheat entry held and let go.
const VICE_X64SC: &str = "7c2c863379f9513c9595ad7c7d422fcd9943585e43bfa0d3fc73e2fcc4ed4822";
const CAP32: &str = "f306c22e8b197af48f2d5e8394bdf9cccf696e1d2e4d6717edda802048ebf7b6";
const FMSX: &str = "ac70a618fcefbcbb549e5b954baf094d25e1606380926e50faccbbd2176b2477";
const ATARI800: &str = "187e10a74022d19c08604bd0e0168be4483634e1dcab0b561b6ee21ccac8fa30";

/// Every binding: the seven native rows of the 2026-12-01 calibration
/// (stage-a-evidence/rev3/r4.jsonl), then CALIBURN's rows measured on real
/// games (2026-12-02, ledger caliburn/FINDINGS.md: registration set, a byte
/// written, read back and restored, and a counter the game kept counting on
/// from the written value). Flatpak rows are not here: EmuWiz's finder does
/// not start Flatpak, and its writes need their own validation.
///
/// Nintendo 64 and Nintendo DS addresses are RetroAchievements' (RDRAM
/// offset; main RAM offset, the console's 0x0200_0000 + address).
pub const BINDINGS: &[Binding] = &[
    Binding {
        profile_id: "mega-drive-genesis-plus-gx",
        system: "mega_drive",
        base: 0xFF_0000,
        system_len: 0x1_0000,
        proved_len: 0x1_0000,
        writable: [span(0xFF_0000, 0x1_0000)],
        layout: Layout::Swap16,
        rows: &[system(0x1_0000), save(0x1_0000, 0x1_0000)],
        exe_sha256: EXE,
        core_sha256: GENESIS_PLUS_GX,
        content: ContentRule::MegaDrive,
    },
    Binding {
        profile_id: "mega-drive-picodrive",
        system: "mega_drive",
        base: 0xFF_0000,
        system_len: 0x1_0000,
        proved_len: 0x1_0000,
        writable: [span(0xFF_0000, 0x1_0000)],
        layout: Layout::Swap16,
        rows: &[system(0x1_0000)],
        exe_sha256: EXE,
        core_sha256: PICODRIVE,
        content: ContentRule::MegaDrive,
    },
    Binding {
        profile_id: "snes-snes9x",
        system: "super_nes",
        base: 0x7E_0000,
        system_len: 0x2_0000,
        proved_len: 0x2_0000,
        writable: [span(0x7E_0000, 0x2_0000)],
        layout: Layout::Identity,
        rows: &[system(0x2_0000)],
        exe_sha256: EXE,
        core_sha256: SNES9X,
        content: ContentRule::Snes,
    },
    Binding {
        profile_id: "pc-engine-mednafen-pce",
        system: "pc_engine",
        base: 0x1F_0000,
        system_len: 0x6000,
        proved_len: 0x2000,
        writable: [span(0x1F_0000, 0x2000)],
        layout: Layout::Identity,
        rows: &[system(0x6000), save(0x800, 0x6000)],
        exe_sha256: EXE,
        core_sha256: MEDNAFEN_PCE,
        content: ContentRule::PcEngine,
    },
    Binding {
        profile_id: "pc-engine-mednafen-pce-fast",
        system: "pc_engine",
        base: 0x1F_0000,
        system_len: 0x8000,
        proved_len: 0x2000,
        writable: [span(0x1F_0000, 0x2000)],
        layout: Layout::Identity,
        rows: &[system(0x8000), save(0x800, 0x8000)],
        exe_sha256: EXE,
        core_sha256: MEDNAFEN_PCE_FAST,
        content: ContentRule::PcEngine,
    },
    Binding {
        profile_id: "master-system-genesis-plus-gx",
        system: "mega_drive",
        base: 0xC000,
        system_len: 0x2000,
        proved_len: 0x2000,
        writable: [span(0xC000, 0x2000)],
        layout: Layout::Identity,
        rows: &[system(0x2000), save(0x2000, 0x2000)],
        exe_sha256: EXE,
        core_sha256: GENESIS_PLUS_GX,
        content: ContentRule::MasterSystem,
    },
    Binding {
        profile_id: "game-gear-genesis-plus-gx",
        system: "mega_drive",
        base: 0xC000,
        system_len: 0x2000,
        proved_len: 0x2000,
        writable: [span(0xC000, 0x2000)],
        layout: Layout::Identity,
        rows: &[system(0x2000), save(0x2000, 0x2000)],
        exe_sha256: EXE,
        core_sha256: GENESIS_PLUS_GX,
        content: ContentRule::GameGear,
    },
    Binding {
        profile_id: "nintendo-64-parallel-n64",
        system: "nintendo_64",
        base: 0,
        system_len: 0x80_0000,
        proved_len: 0x80_0000,
        writable: [span(0, 0x80_0000)],
        layout: Layout::Swap32,
        rows: &[system(0x80_0000), save(0x4_8800, 0x80_0000)],
        exe_sha256: EXE,
        core_sha256: PARALLEL_N64,
        content: ContentRule::Nintendo64,
    },
    nds("nintendo-ds-melonds", MELONDS),
    nds("nintendo-ds-noods", NOODS),
    nds("nintendo-ds-desmume2015", DESMUME2015),
    // The computer's whole RAM by RAM address, also where the processor sees
    // a ROM or a chip instead.
    computer(
        "commodore-64-vice-x64sc",
        "commodore_c64",
        &[system(0x1_0000)],
        &[span(0, 0x1_0000)],
        VICE_X64SC,
        ContentRule::Commodore64,
    ),
    // 128 KiB: the first 64 KiB, then the four extra 16 KiB banks.
    computer(
        "amstrad-cpc-cap32",
        "cpc",
        &[system(0x2_0000)],
        &[span(0, 0x2_0000)],
        CAP32,
        ContentRule::AmstradCpc,
    ),
    // The 256 KiB memory mapper, by place in the mapper.
    computer(
        "msx-fmsx",
        "msx",
        &[system(0x4_0000)],
        &[span(0, 0x4_0000)],
        FMSX,
        ContentRule::Msx,
    ),
    // RetroArch names this core's games after its first machine.
    computer(
        "atari-8bit-atari800",
        "atari_5200",
        &[system(0x1_0000)],
        &[span(0, 0x1_0000)],
        ATARI800,
        ContentRule::Atari8Bit,
    ),
];

/// A home computer whose whole RAM is registered as one region from 0.
const fn computer(
    profile_id: &'static str,
    system: &'static str,
    rows: &'static [Row],
    writable: &'static [Span; 1],
    core_sha256: &'static str,
    content: ContentRule,
) -> Binding {
    Binding {
        profile_id,
        system,
        base: 0,
        system_len: rows[0].len,
        proved_len: rows[0].len,
        writable: *writable,
        layout: Layout::Identity,
        rows,
        exe_sha256: EXE,
        core_sha256,
        content,
    }
}

const NDS_ROWS: &[Row] = &[system(0x40_0000)];

/// Nintendo DS: 4 MiB of main RAM and nothing else registered, measured
/// identical on all three cores (New Super Mario Bros.).
const fn nds(profile_id: &'static str, core_sha256: &'static str) -> Binding {
    Binding {
        profile_id,
        system: "nds",
        base: 0,
        system_len: 0x40_0000,
        proved_len: 0x40_0000,
        writable: [span(0, 0x40_0000)],
        layout: Layout::Identity,
        rows: NDS_ROWS,
        exe_sha256: EXE,
        core_sha256,
        content: ContentRule::NintendoDs,
    }
}

/// The binding of a profile that uses the CORE_RAM commands.
pub fn binding(profile_id: &str) -> Option<&'static Binding> {
    BINDINGS.iter().find(|b| b.profile_id == profile_id)
}

impl Binding {
    /// The writable addresses, as the machine numbers them.
    pub fn proved_span(&self) -> Span {
        self.writable[0]
    }

    /// RetroArch's offset for one machine address, inside system RAM.
    pub fn wire(&self, address: u64) -> Option<u32> {
        let offset = address.checked_sub(u64::from(self.base))?;
        if offset >= u64::from(self.system_len) {
            return None;
        }
        let offset = offset as u32;
        Some(match self.layout {
            Layout::Identity => offset,
            Layout::Swap16 => offset ^ 1,
            Layout::Swap32 => offset ^ 3,
        })
    }
}

/// A `READ_CORE_RAM` command that is inside the verified memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RamRead {
    offset: u32,
    len: u32,
}

impl RamRead {
    /// One byte at any offset up to [`MAX_TOTAL`]: always inside a region or
    /// refused by RetroArch, so it needs no map. For rule R1 only.
    pub fn probe(offset: u32) -> Result<Self, Refusal> {
        if offset > MAX_TOTAL {
            return Err(Refusal("the probe is beyond the largest memory".into()));
        }
        Ok(Self { offset, len: 1 })
    }

    pub fn offset(&self) -> u32 {
        self.offset
    }

    pub fn len(&self) -> u32 {
        self.len
    }

    /// Never true; a read has at least one byte.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn line(&self) -> String {
        format!("READ_CORE_RAM {:x} {}\n", self.offset, self.len)
    }
}

/// A `WRITE_CORE_RAM` command: one value of 1, 2 or 4 bytes inside the
/// proved span, as ONE contiguous run of RetroArch offsets (never split).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RamWrite {
    /// The run's first RetroArch offset.
    offset: u32,
    /// The bytes in RetroArch (wire) order, `len` of them.
    wire: [u8; 4],
    len: u8,
    /// For each byte of the value in the machine's order, its position in
    /// the run.
    at: [u8; 4],
}

impl RamWrite {
    pub fn offset(&self) -> u32 {
        self.offset
    }

    pub fn len(&self) -> u32 {
        u32::from(self.len)
    }

    /// Never true; a write has at least one byte.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The bytes as RetroArch holds them, first offset first.
    pub fn wire_bytes(&self) -> &[u8] {
        &self.wire[..usize::from(self.len)]
    }

    /// Bytes read from the run (wire order) in the machine's order.
    pub fn machine_order(&self, wire: &[u8]) -> Option<Vec<u8>> {
        (wire.len() == usize::from(self.len)).then(|| {
            self.at[..usize::from(self.len)]
                .iter()
                .map(|&i| wire[usize::from(i)])
                .collect()
        })
    }

    pub fn line(&self) -> String {
        let bytes: String = self
            .wire_bytes()
            .iter()
            .map(|b| format!(" {b:02x}"))
            .collect();
        format!("WRITE_CORE_RAM {:x}{bytes}\n", self.offset)
    }
}

/// The memory of the running game, verified for this session (R1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RamMap {
    binding: &'static Binding,
    total: u32,
    /// Registration lines seen when it was verified. Any further line ends
    /// this map.
    lines: u64,
    exact: bool,
}

impl RamMap {
    /// R1, from the rows logged between the first read and its reply.
    /// Anything that is not the plain form is refused: a first row that is
    /// not `SYSTEM RAM` at 0 with the binding's length, a second `SYSTEM
    /// RAM`, a gap or overlap, an empty or too large region. `lines` is the
    /// number of lines that made the rows.
    pub fn verify(binding: &'static Binding, rows: &[Row], lines: u64) -> Result<Self, Refusal> {
        let no = |why: &str| {
            Err(Refusal(format!(
                "the memory this game reports is not the measured one ({why})"
            )))
        };
        if rows.is_empty() || rows.len() > MAX_ROWS || lines != rows.len() as u64 {
            return no("wrong number of regions");
        }
        if rows[0] != system(binding.system_len) {
            return no("the first region is not this machine's work memory");
        }
        let mut end: u32 = 0;
        for (i, row) in rows.iter().enumerate() {
            if i > 0 && row.kind != RegionKind::SaveRam {
                return no("more than one work memory region");
            }
            if row.start != end || row.len == 0 {
                return no("the regions do not follow each other");
            }
            end = match end.checked_add(row.len) {
                Some(e) if e <= MAX_TOTAL => e,
                _ => return no("too large"),
            };
        }
        if binding.system_len > MAX_SYSTEM_RAM || binding.proved_len > binding.system_len {
            return no("binding out of range");
        }
        Ok(Self {
            binding,
            total: end,
            lines,
            exact: rows == binding.rows,
        })
    }

    pub fn binding(&self) -> &'static Binding {
        self.binding
    }

    /// All registered bytes; a one-byte read here must be refused and one at
    /// `total - 1` answered.
    pub fn total(&self) -> u32 {
        self.total
    }

    pub fn lines(&self) -> u64 {
        self.lines
    }

    /// The registration set is exactly the measured one. Writes do not need
    /// it: [`Self::verify`] already holds every map to the measured work
    /// memory first and only save RAM after it, which cannot move the work
    /// memory, and writes stay inside its proved span.
    pub fn exact(&self) -> bool {
        self.exact
    }

    /// A read of `len` bytes at RetroArch's `offset`, inside system RAM.
    pub fn read(&self, offset: u32, len: u32) -> Result<RamRead, Refusal> {
        let end = offset.checked_add(len);
        if len == 0 || len > MAX_READ {
            return Err(Refusal("the read is empty or too long".into()));
        }
        if !end.is_some_and(|e| e <= self.binding.system_len) {
            return Err(Refusal("the read leaves the work memory".into()));
        }
        Ok(RamRead { offset, len })
    }

    /// One byte at a machine address.
    pub fn read_at(&self, address: u64) -> Result<RamRead, Refusal> {
        match self.binding.wire(address) {
            Some(offset) => self.read(offset, 1),
            None => Err(Refusal("the address is not in the work memory".into())),
        }
    }

    /// One byte written at a machine address, inside the proved span of the
    /// measured work memory.
    pub fn write(&self, address: u32, value: u8) -> Result<RamWrite, Refusal> {
        self.write_bytes(address, &[value])
    }

    /// One value of 1, 2 or 4 bytes (given in the machine's order) at a
    /// naturally aligned machine address: every byte inside the proved span,
    /// and together ONE contiguous run of RetroArch offsets (Identity: same
    /// order; Swap16 16-bit and Swap32 16/32-bit: reversed). Anything else
    /// (unaligned, a run the layout splits) is refused, never split.
    pub fn write_bytes(&self, address: u32, value: &[u8]) -> Result<RamWrite, Refusal> {
        let n = value.len() as u32;
        if !matches!(n, 1 | 2 | 4) {
            return Err(Refusal("a value is 1, 2 or 4 bytes".into()));
        }
        if !address.is_multiple_of(n) {
            return Err(Refusal(format!(
                "a {}-bit value must start at a multiple of {n}",
                n * 8
            )));
        }
        if !self.binding.proved_span().contains(&Span::of(address, n)) {
            return Err(Refusal(
                "this address is not in the machine's writable memory".into(),
            ));
        }
        let mut wires = [0u32; 4];
        for i in 0..n {
            wires[i as usize] = self
                .binding
                .wire(u64::from(address) + u64::from(i))
                .ok_or_else(|| Refusal("the address is not in the work memory".into()))?;
        }
        let wires = &wires[..n as usize];
        let first = *wires.iter().min().unwrap_or(&0);
        let mut seen = [false; 4];
        let mut at = [0u8; 4];
        let mut wire = [0u8; 4];
        for (i, &w) in wires.iter().enumerate() {
            let pos = w - first;
            if pos >= n || seen[pos as usize] {
                return Err(Refusal(
                    "this value is not one run in RetroArch's memory here, so it is not written"
                        .into(),
                ));
            }
            seen[pos as usize] = true;
            at[i] = pos as u8;
            wire[pos as usize] = value[i];
        }
        // The run keeps the value's order or reverses it exactly; any other
        // shuffle (a Swap16 32-bit value) is refused, never sent.
        let same = (0..n as usize).all(|i| usize::from(at[i]) == i);
        let reversed = (0..n as usize).all(|i| usize::from(at[i]) == n as usize - 1 - i);
        if !same && !reversed {
            return Err(Refusal(
                "this value is not one run in RetroArch's memory here, so it is not written".into(),
            ));
        }
        Ok(RamWrite {
            offset: first,
            wire,
            len: n as u8,
            at,
        })
    }
}

/// `%x`: lowercase, no prefix, no leading zeros, at most 8 digits.
fn hex_word(s: &str) -> Option<u32> {
    let ok = !s.is_empty()
        && s.len() <= 8
        && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && (s == "0" || !s.starts_with('0'));
    ok.then(|| u32::from_str_radix(s, 16).ok()).flatten()
}

fn decimal_word(s: &str) -> Option<u32> {
    let ok = !s.is_empty()
        && s.len() <= 10
        && s.bytes().all(|b| b.is_ascii_digit())
        && !s.starts_with('0');
    ok.then(|| s.parse().ok()).flatten()
}

/// The last check before a batch is sent: every line is exactly
/// `GET_STATUS`, a read inside the map's system RAM, or the one write the
/// batch was made for, which appears exactly once. One pipe write of at most
/// [`super::write::BATCH_TEXT_LIMIT`] bytes, ending in one newline.
pub fn check_batch_text(text: &str, map: &RamMap, write: &RamWrite) -> Result<(), Refusal> {
    let no = |why: &str| Err(Refusal(format!("the command check failed ({why})")));
    if text.is_empty() || text.len() > super::write::BATCH_TEXT_LIMIT {
        return no("length");
    }
    let Some(body) = text.strip_suffix('\n') else {
        return no("no final newline");
    };
    let mut writes = 0;
    for line in body.split('\n') {
        let fields: Vec<&str> = line.split(' ').collect();
        match fields.as_slice() {
            ["GET_STATUS"] => {}
            ["READ_CORE_RAM", offset, len] => {
                let (Some(offset), Some(len)) = (hex_word(offset), decimal_word(len)) else {
                    return no("read format");
                };
                map.read(offset, len)?;
            }
            ["WRITE_CORE_RAM", ..] => {
                if format!("{line}\n") != write.line() {
                    return no("write format");
                }
                writes += 1;
            }
            _ => return no("unknown command"),
        }
    }
    if writes != 1 {
        return no("not exactly one write");
    }
    Ok(())
}

/// One write with everything that surrounds it, as one text for one pipe
/// write: `GET_STATUS`, the byte and its neighbours, the write, the byte and
/// its neighbours again, `GET_STATUS`. Not `Clone`; the link consumes it, so
/// it is sent at most once. Made only here, and checked again here.
#[derive(Debug, PartialEq, Eq)]
pub struct RamBatch {
    text: String,
    write: RamWrite,
    /// The run's bytes first (RetroArch order), then each neighbour inside
    /// the proved part.
    reads: Vec<RamRead>,
}

/// What came back for a [`RamBatch`], in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RamReplies {
    pub status_before: super::retroarch_stdin::protocol::Status,
    /// One byte for each read, before and after the write.
    pub before: Vec<u8>,
    pub after: Vec<u8>,
    pub status_after: super::retroarch_stdin::protocol::Status,
}

impl RamBatch {
    pub(crate) fn build(map: &RamMap, write: RamWrite) -> Result<Self, Refusal> {
        let last = map.binding.proved_len - 1;
        // Every byte of the run first (in RetroArch order), then the
        // neighbours just outside it.
        let mut reads = Vec::with_capacity(write.len() as usize + 2);
        for i in 0..write.len() {
            reads.push(map.read(write.offset + i, 1)?);
        }
        if write.offset > 0 {
            reads.push(map.read(write.offset - 1, 1)?);
        }
        let end = write.offset + write.len() - 1;
        if end < last {
            reads.push(map.read(end + 1, 1)?);
        }
        let status = super::retroarch_stdin::protocol::Request::GetStatus.line();
        let around: String = reads.iter().map(RamRead::line).collect();
        let text = format!("{status}{around}{}{around}{status}", write.line());
        check_batch_text(&text, map, &write)?;
        Ok(Self { text, write, reads })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn write(&self) -> RamWrite {
        self.write
    }

    pub fn reads(&self) -> &[RamRead] {
        &self.reads
    }
}

/// RetroArch's reply to `READ_CORE_RAM`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RamReply {
    Bytes { offset: u32, bytes: Vec<u8> },
    Refused { offset: u32 },
}

pub const RAM_PREFIX: &str = "READ_CORE_RAM ";

/// `READ_CORE_RAM <offset %x>` then ` %.2X` per byte, or ` -1`.
pub fn parse_ram(line: &str) -> Parsed<RamReply> {
    let Some(rest) = line.strip_prefix(RAM_PREFIX) else {
        return Parsed::NotThisReply;
    };
    let bad = |why: &str| {
        Parsed::Malformed(format!(
            "{why}: {}",
            super::retroarch_stdin::protocol::clip(line)
        ))
    };
    let mut fields = rest.split(' ');
    let Some(offset) = fields.next().and_then(hex_word) else {
        return bad("offset is not in RetroArch's format");
    };
    let rest: Vec<&str> = fields.collect();
    if rest == ["-1"] {
        return Parsed::Reply(RamReply::Refused { offset });
    }
    let mut bytes = Vec::with_capacity(rest.len());
    for token in &rest {
        let upper = token.len() == 2
            && token
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'));
        match u8::from_str_radix(token, 16) {
            Ok(b) if upper => bytes.push(b),
            _ => return bad("byte is not two upper-case hex digits"),
        }
    }
    if bytes.is_empty() {
        return bad("no bytes");
    }
    Parsed::Reply(RamReply::Bytes { offset, bytes })
}

/// What one line of RetroArch's log says about registered memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLine {
    /// Nothing about registered memory.
    Other,
    Row(Row),
    /// About registered memory, but not exactly RetroArch's form (a split
    /// line, an unknown region, another version, a core's own text).
    Unreadable,
}

/// Reads one log line (without its newline). Anything that mentions a
/// registration counts; only RetroArch's exact form is a row (from 1.22 on
/// without the first colon):
/// `[INFO] [RCHEEVOS]: Registered 0x2000 bytes of SRAM at $002000 (offset 0x000000)`.
pub fn read_log_line(line: &[u8]) -> LogLine {
    let has = |needle: &[u8]| line.windows(needle.len()).any(|w| w == needle);
    let lower = line.to_ascii_lowercase();
    let mentions = lower
        .windows(b"registered 0x".len())
        .any(|w| w == b"registered 0x")
        || (has(b"RCHEEVOS") && has(b"memory regions"));
    if !mentions {
        return LogLine::Other;
    }
    std::str::from_utf8(line)
        .ok()
        .and_then(exact_row)
        .map_or(LogLine::Unreadable, LogLine::Row)
}

fn exact_row(line: &str) -> Option<Row> {
    // 1.21 writes `[RCHEEVOS]: `, 1.22 `[RCHEEVOS] ` (both measured).
    let rest = line.strip_prefix("[INFO] [RCHEEVOS]")?;
    let rest = rest.strip_prefix(':').unwrap_or(rest);
    let rest = rest.strip_prefix(" Registered 0x")?;
    let (len, rest) = rest.split_once(" bytes of ")?;
    let (kind, rest) = rest.split_once(" at $")?;
    let (start, rest) = rest.split_once(' ')?;
    // The first bytes of the region in the core's memory: always 0 here.
    if rest != "(offset 0x000000)" {
        return None;
    }
    // %04X and %06X: upper case, at least that many digits.
    let upper = |s: &str, least: usize| -> Option<u32> {
        let ok = s.len() >= least
            && s.len() <= 8
            && (s.len() == least || !s.starts_with('0'))
            && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'));
        ok.then(|| u32::from_str_radix(s, 16).ok()).flatten()
    };
    Some(Row {
        len: upper(len, 4)?,
        kind: match kind {
            "SYSTEM RAM" => RegionKind::SystemRam,
            "SRAM" => RegionKind::SaveRam,
            _ => return None,
        },
        start: upper(start, 6)?,
    })
}

impl ContentRule {
    /// Whether this game file is a plain game of the rule's machine, by its
    /// own header: an exact positive list, everything else is only searched.
    /// `bytes` is the whole file.
    pub fn allows(self, name: &std::path::Path, bytes: &[u8]) -> bool {
        match self {
            Self::MegaDrive => is_mega_drive(bytes),
            Self::Snes => is_plain_snes(bytes),
            Self::PcEngine => is_plain_hucard(name, bytes),
            Self::MasterSystem => sega_8bit_region(bytes).is_some_and(|r| matches!(r, 3 | 4)),
            Self::GameGear => sega_8bit_region(bytes).is_some_and(|r| matches!(r, 5..=7)),
            Self::Nintendo64 => is_n64(bytes),
            Self::NintendoDs => is_plain_nds(bytes),
            Self::Commodore64 => is_c64(name, bytes),
            Self::AmstradCpc => is_cpc(name, bytes),
            Self::Msx => is_msx(name, bytes),
            Self::Atari8Bit => is_atari_8bit(name, bytes),
        }
    }

    /// For rules decided by the header and the file's size alone (N64, DS:
    /// cartridges far larger than any read budget), the header bytes needed;
    /// `None`: the rule needs the whole file.
    pub fn header_len(self) -> Option<usize> {
        match self {
            Self::Nintendo64 => Some(4),
            Self::NintendoDs => Some(0x160),
            _ => None,
        }
    }

    /// [`Self::allows`] from the first [`Self::header_len`] bytes and the
    /// file's real size, never the whole image; `false` for other rules.
    pub fn allows_header(self, header: &[u8], size: u64) -> bool {
        match self {
            Self::Nintendo64 => n64_parts(header, size),
            Self::NintendoDs => nds_parts(header, size),
            _ => false,
        }
    }
}

/// A Nintendo 64 cartridge image in any of its three byte orders (`.z64`
/// big-endian, `.v64` 16-bit swapped, `.n64` 32-bit swapped): the header's
/// first word, and a size of whole 1 MiB steps up to the 64 MiB cartridge
/// space. A 64DD disk is not one.
pub fn is_n64(bytes: &[u8]) -> bool {
    n64_parts(bytes, bytes.len() as u64)
}

fn n64_parts(header: &[u8], size: u64) -> bool {
    const FIRST: [[u8; 4]; 3] = [
        [0x80, 0x37, 0x12, 0x40],
        [0x37, 0x80, 0x40, 0x12],
        [0x40, 0x12, 0x37, 0x80],
    ];
    (0x10_0000..=0x400_0000).contains(&size)
        && size.is_multiple_of(0x10_0000)
        && header.len() >= 4
        && FIRST.iter().any(|f| header[..4] == f[..])
}

/// A Nintendo DS cartridge image: the header's logo checksum (0xCF56, the
/// same in every licensed game) and the header checksum over its first
/// 0x15E bytes (CRC-16/MODBUS) both agree; at most the 512 MiB card size.
/// A DSi-only or a damaged header is searched, never changed.
pub fn is_plain_nds(bytes: &[u8]) -> bool {
    nds_parts(bytes, bytes.len() as u64)
}

fn nds_parts(bytes: &[u8], size: u64) -> bool {
    if !(0x200..=0x2000_0000).contains(&size) || bytes.len() < 0x160 {
        return false;
    }
    let mut crc: u16 = 0xFFFF;
    for &b in &bytes[..0x15E] {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            };
        }
    }
    let logo = u16::from_le_bytes([bytes[0x15C], bytes[0x15D]]);
    let header = u16::from_le_bytes([bytes[0x15E], bytes[0x15F]]);
    logo == 0xCF56 && header == crc && bytes[0x12] == 0
}

/// Exactly one of the two plain console names at 0x100 (not 32X, Pico, CD or
/// a mapper variant), and no larger than the plain 4 MiB cartridge space.
pub fn is_mega_drive(bytes: &[u8]) -> bool {
    const NAMES: [&[u8; 16]; 2] = [b"SEGA MEGA DRIVE ", b"SEGA GENESIS    "];
    (0x200..=0x40_0000).contains(&bytes.len()) && NAMES.iter().any(|n| bytes[0x100..0x110] == n[..])
}

/// `TMR SEGA` at 0x7FF0; the region nibble at 0x7FFF.
fn sega_8bit_region(bytes: &[u8]) -> Option<u8> {
    let plain = (0x8000..=0x10_0000).contains(&bytes.len())
        && bytes.len().is_multiple_of(0x4000)
        && bytes[0x7FF0..0x7FF8] == *b"TMR SEGA";
    plain.then(|| bytes[0x7FFF] >> 4)
}

/// A LoROM or HiROM game with no added chip and no copier header: whole
/// 32 KiB banks, a header whose checksum and complement agree, a plain map
/// mode and at most RAM with a battery.
pub fn is_plain_snes(bytes: &[u8]) -> bool {
    if !(0x8000..=0x40_0000).contains(&bytes.len()) || !bytes.len().is_multiple_of(0x8000) {
        return false;
    }
    let header = |at: usize, modes: [u8; 2]| -> bool {
        let Some(h) = bytes.get(at..at + 0x20) else {
            return false;
        };
        let complement = u16::from_le_bytes([h[0x1C], h[0x1D]]);
        let checksum = u16::from_le_bytes([h[0x1E], h[0x1F]]);
        complement ^ checksum == 0xFFFF && modes.contains(&h[0x15]) && h[0x16] <= 2
    };
    // Exactly one of the two places: a file that fits both is not plain.
    header(0x7FC0, [0x20, 0x30]) != header(0xFFC0, [0x21, 0x31])
}

fn has_type(name: &std::path::Path, types: &[&str]) -> bool {
    name.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| types.iter().any(|t| e.eq_ignore_ascii_case(t)))
}

/// One Commodore 64 cartridge, program, tape or 1541 disk image, by its own
/// header, or by type and exact size where the format has none.
pub fn is_c64(name: &std::path::Path, bytes: &[u8]) -> bool {
    // 35 and 40 tracks, each also with its error bytes.
    const D64: [usize; 4] = [174_848, 175_531, 196_608, 197_376];
    (has_type(name, &["crt"]) && bytes.starts_with(b"C64 CARTRIDGE"))
        || (has_type(name, &["tap"]) && bytes.starts_with(b"C64-TAPE-RAW"))
        || (has_type(name, &["t64"]) && bytes.starts_with(b"C64"))
        || (has_type(name, &["prg"]) && (3..=0x1_0002).contains(&bytes.len()))
        || (has_type(name, &["d64"]) && D64.contains(&bytes.len()))
}

/// One Amstrad CPC disk or tape image, by its header.
pub fn is_cpc(name: &std::path::Path, bytes: &[u8]) -> bool {
    (has_type(name, &["dsk"])
        && (bytes.starts_with(b"MV - CPC") || bytes.starts_with(b"EXTENDED CPC DSK")))
        || (has_type(name, &["cdt"]) && bytes.starts_with(b"ZXTape!\x1a"))
}

/// One MSX cartridge (its "AB" header in the first or second 16 KiB), disk
/// (360 or 720 KiB) or tape image.
pub fn is_msx(name: &std::path::Path, bytes: &[u8]) -> bool {
    const TAPE: &[u8] = &[0x1F, 0xA6, 0xDE, 0xBA, 0xCC, 0x13, 0x7D, 0x74];
    (has_type(name, &["rom", "mx1", "mx2"])
        && bytes.len() <= 0x40_0000
        && [0, 0x4000]
            .iter()
            .any(|at| bytes.get(*at..at + 2) == Some(b"AB")))
        || (has_type(name, &["dsk"]) && [368_640, 737_280].contains(&bytes.len()))
        || (has_type(name, &["cas"]) && bytes.starts_with(TAPE))
}

/// One Atari 8-bit disk, program or headed cartridge image. A bare `.rom` or
/// `.bin` may also be an Atari 5200 cartridge, so it is only searched.
pub fn is_atari_8bit(name: &std::path::Path, bytes: &[u8]) -> bool {
    (has_type(name, &["atr"]) && bytes.starts_with(&[0x96, 0x02]))
        || (has_type(name, &["xex"]) && bytes.starts_with(&[0xFF, 0xFF]))
        || (has_type(name, &["car"]) && bytes.starts_with(b"CART"))
}

/// A HuCard has no header: the file type, a plain HuCard size and a reset
/// vector in the first bank. SuperGrafx files (`.sgx`) and CD images are not.
pub fn is_plain_hucard(name: &std::path::Path, bytes: &[u8]) -> bool {
    const SIZES: [usize; 6] = [0x2_0000, 0x4_0000, 0x6_0000, 0x8_0000, 0xC_0000, 0x10_0000];
    let pce = name
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pce"));
    pce && SIZES.contains(&bytes.len())
        && u16::from_le_bytes([bytes[0x1FFE], bytes[0x1FFF]]) >= 0xE000
}

#[cfg(test)]
mod tests;

//! Per-core memory profiles for the Cheat Finder (Tier B: data only).
//!
//! A profile says what is known about one libretro core's memory map, and
//! how each fact is known. It is chosen by the core the finder launched
//! (`core_file`), never by the system name RetroArch reports: mgba reports
//! `game_boy_advance` for a Game Boy game (measured).
//!
//! A profile is only *applied* to a session when this session's memory map
//! is accepted by [`Profile::map_matches`] (every required range, plus only
//! optional ranges) and every [`ByteCheck`] passes
//! (see `finder.rs`). Only then do its region labels reach the engine, with
//! provenance `VerifiedProfile`; facts the profile itself marks as not
//! measured stay `Unknown`. A map or check mismatch refuses the session.
//!
//! Every [`Basis`] below records where a fact came from:
//! - `Spike`: measured in the 2026-11-23 spike (UDP or stdin probe script,
//!   evidence in the ledger `2026-11-23-cheat-finder/evidence/logs`);
//! - `Adapter`: measured through the reviewed stdin adapter (live sandbox
//!   runs, Stage C);
//! - `Source`: from the machine's documented memory map, not measured;
//! - `NotMeasured`: unknown; nothing may depend on it.

use std::path::Path;

use archivefs_memscan::{BankIdentity, ByteOrder, MemoryDomain, MemoryKind};

use super::retroarch_stdin::{DiscoveryPlan, FrameWitness, InputPolling};

/// Where a profile fact came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    Spike,
    Adapter,
    Source,
    NotMeasured,
}

/// How far a profile may be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    /// `probe` and `find` allowed.
    Supported,
    /// `probe` and `find` allowed; some memory is labelled bank unknown or
    /// some capabilities are not measured.
    PartlyUsable,
    /// `probe` allowed; `find` refused with [`Profile::find_refusal`].
    ProbeOnly,
    /// Refused before anything is started.
    NotSupported,
}

/// Bytes that must be at an address for the profile to apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteCheck {
    pub address: u64,
    pub bytes: &'static [u8],
    /// Plain words for the log, e.g. "48K ROM start".
    pub what: &'static str,
    pub basis: Basis,
}

/// One labelled part of the map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub start: u64,
    pub len: u64,
    pub name: &'static str,
    pub domain: MemoryDomain,
    pub kind: MemoryKind,
    pub bank: BankIdentity,
    /// Basis of the domain, kind and bank labels.
    pub labels: Basis,
}

/// A capability as known for this profile, per route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Measured {
    /// Measured in the spike (UDP/probe script).
    pub spike: bool,
    /// Measured through the reviewed stdin adapter.
    pub adapter: bool,
}

impl Measured {
    pub const NO: Self = Self {
        spike: false,
        adapter: false,
    };
    pub const SPIKE: Self = Self {
        spike: true,
        adapter: false,
    };
    pub const BOTH: Self = Self {
        spike: true,
        adapter: true,
    };
}

/// The capability matrix row for one profile. Filled from measurements only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapabilityRow {
    pub read: Measured,
    pub pause: Measured,
    pub frame_advance: Measured,
    /// Paused passes byte-identical.
    pub paused_stable: Measured,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    /// Stable id used on the command line, e.g. `spectrum-48k-fuse`.
    pub id: &'static str,
    /// For people, e.g. "ZX Spectrum 48K (Fuse core)".
    pub title: &'static str,
    /// The core library's file stem, e.g. `fuse_libretro`.
    pub core_file: &'static str,
    /// Core options the finder must set in its scratch core-options file.
    pub core_options: &'static [(&'static str, &'static str)],
    pub support: Support,
    /// Shown when `find` (or everything, for `NotSupported`) is refused.
    pub find_refusal: Option<&'static str>,
    /// A real test showed this core does not work with the finder yet.
    /// Searching is then refused (`ProbeOnly` or `NotSupported`), and people
    /// are told "not working yet" (see [`Profile::status_label`]). The CLI
    /// probe stays allowed under `ProbeOnly`, for investigation only; the
    /// GUI offers neither search nor probe for such a profile.
    pub not_working_yet: bool,
    pub discovery: DiscoveryPlan,
    /// Ranges that must be present, `(start, len)`. Empty for a core that
    /// exposes no memory.
    pub required_map: &'static [(u64, u64)],
    /// Ranges accepted when present, each whole or not at all (for example
    /// cartridge RAM, which only some games have). Anything outside the
    /// required and optional ranges refuses the session.
    pub optional_map: &'static [(u64, u64)],
    /// For a machine whose memory is mapped only while its game runs
    /// (the PlayStation 3 under RPCS3): when not empty, the map found is
    /// accepted if every part of it lies wholly inside one of these
    /// windows, instead of being compared with the required and optional
    /// ranges. Each found part is labelled by the area that holds it.
    pub window: &'static [(u64, u64)],
    /// The most bytes one snapshot may hold; 0 means memscan's default
    /// (64 MiB). The PlayStation 3's program and heap together are more.
    pub snapshot_limit: u64,
    pub checks: &'static [ByteCheck],
    pub areas: &'static [Area],
    /// Byte order of multi-byte values, and how it is known.
    pub byte_order: (ByteOrder, Basis),
    /// A system frame counter, if the machine has one (it is named here,
    /// so a scan finding it is a pipeline check, not a discovery).
    pub witness: Option<FrameWitness>,
    pub input_polling: InputPolling,
    pub capabilities: CapabilityRow,
    /// Limits people should know, in plain words.
    pub notes: &'static [&'static str],
}

const FIXED: BankIdentity = BankIdentity::Fixed;
const BANK_UNKNOWN: BankIdentity = BankIdentity::Banked {
    selector_known: false,
    bank: None,
};

const SPECTRUM_48K_ROM: ByteCheck = ByteCheck {
    address: 0x0000,
    bytes: &[0xF3, 0xAF, 0x11, 0xFF],
    what: "48K ROM start (DI; XOR A; LD DE,0xFFFF)",
    basis: Basis::Spike,
};

/// First four bytes of the Nintendo logo in the cartridge header.
const GAME_BOY_LOGO: ByteCheck = ByteCheck {
    address: 0x0104,
    bytes: &[0xCE, 0xED, 0x66, 0x66],
    what: "Nintendo logo in the cartridge header",
    basis: Basis::Spike,
};

/// The whole Nintendo logo in a Game Boy cartridge header (0x0104-0x0133),
/// the same in Game Boy and Game Boy Color games; checked against five
/// Game Boy game copies on 2026-11-24. A Game Boy Advance game has its own
/// logo elsewhere, so it never matches.
pub(crate) const GAME_BOY_HEADER_LOGO: [u8; 48] = [
    0xCE, 0xED, 0x66, 0x66, 0xCC, 0x0D, 0x00, 0x0B, 0x03, 0x73, 0x00, 0x83, 0x00, 0x0C, 0x00, 0x0D,
    0x00, 0x08, 0x11, 0x1F, 0x88, 0x89, 0x00, 0x0E, 0xDC, 0xCC, 0x6E, 0xE6, 0xDD, 0xDD, 0xD9, 0x99,
    0xBB, 0xBB, 0x67, 0x63, 0x6E, 0x0E, 0xEC, 0xCC, 0xDD, 0xDC, 0x99, 0x9F, 0xBB, 0xB9, 0x33, 0x3E,
];

/// Why the mgba profile is refused (F-mgba-stdin).
const MGBA_NOT_WORKING: &str = "The mgba core is not working with the finder yet: in a real \
     test it answered none of the commands sent to RetroArch, so nothing could be read. For an \
     original Game Boy game, the gambatte core can be used instead. Game Boy Color games are not \
     supported yet.";

const GAME_BOY_COMMON_AREAS: [Area; 5] = [
    Area {
        start: 0x0000,
        len: 0x4000,
        name: "cartridge ROM bank 0",
        domain: MemoryDomain::CpuBus,
        kind: MemoryKind::Rom,
        bank: FIXED,
        labels: Basis::Source,
    },
    Area {
        start: 0x4000,
        len: 0x4000,
        name: "cartridge ROM, switchable bank",
        domain: MemoryDomain::CpuBus,
        kind: MemoryKind::Rom,
        bank: BANK_UNKNOWN,
        labels: Basis::Source,
    },
    Area {
        // Two banks on Game Boy Color: not known which is mapped.
        start: 0x8000,
        len: 0x2000,
        name: "video RAM",
        domain: MemoryDomain::VideoRam,
        kind: MemoryKind::Ram,
        bank: BankIdentity::Unknown,
        labels: Basis::Source,
    },
    Area {
        start: 0xC000,
        len: 0x1000,
        name: "work RAM bank 0",
        domain: MemoryDomain::WorkRam,
        kind: MemoryKind::Ram,
        bank: FIXED,
        labels: Basis::Source,
    },
    Area {
        // Switchable (1-7) on Game Boy Color: not known which is mapped.
        start: 0xD000,
        len: 0x1000,
        name: "work RAM bank 1 (switchable on Game Boy Color)",
        domain: MemoryDomain::WorkRam,
        kind: MemoryKind::Ram,
        bank: BankIdentity::Unknown,
        labels: Basis::Source,
    },
];

/// Cartridge RAM, present only on games that have it (battery saves and
/// some others). Not seen in a measurement yet; accepted when present.
const GAME_BOY_CART_RAM: (u64, u64) = (0xA000, 0x2000);

const GAME_BOY_CART_RAM_AREA: Area = Area {
    start: 0xA000,
    len: 0x2000,
    name: "cart RAM, bank unknown",
    domain: MemoryDomain::CartRam,
    kind: MemoryKind::Ram,
    // Up to 16 banks: never known which is mapped, so never exportable.
    bank: BankIdentity::Unknown,
    labels: Basis::Source,
};

/// Stage A: a core whose work memory is reached through the CORE_RAM
/// commands ([`super::core_ram`]). `range` is the part calibration proved.
const fn ram_profile(
    id: &'static str,
    title: &'static str,
    core_file: &'static str,
    range: &'static [(u64, u64)],
    areas: &'static [Area],
    order: ByteOrder,
) -> Profile {
    Profile {
        id,
        title,
        core_file,
        core_options: &[],
        support: Support::PartlyUsable,
        find_refusal: None,
        not_working_yet: false,
        // Not probed: RetroArch reports the memory (rule R1).
        discovery: DiscoveryPlan::SIXTY_FOUR_K,
        required_map: range,
        optional_map: &[],
        window: &[],
        snapshot_limit: 0,
        checks: &[],
        areas,
        byte_order: (order, Basis::Source),
        witness: None,
        input_polling: InputPolling::Unknown,
        capabilities: CapabilityRow {
            read: Measured::SPIKE,
            pause: Measured::NO,
            frame_advance: Measured::NO,
            paused_stable: Measured::NO,
        },
        notes: &[
            "Work RAM only, as RetroArch reports it for the running game.",
            "Values change one byte at a time (also 16-bit values on the N64, and 16- and 32-bit values on the DS with melonDS, each as one change), in plain game files only.",
            "If RetroArch restarts the game or sets up its memory again at the very moment of a change, that one change (one byte; up to two on the N64, four on the DS) may land in the restarted game. The session's saves are copies; yours are not touched.",
        ],
    }
}

const fn work_ram(start: u64, len: u64) -> Area {
    Area {
        start,
        len,
        name: "work RAM",
        domain: MemoryDomain::SystemRam,
        kind: MemoryKind::Ram,
        bank: FIXED,
        labels: Basis::Spike,
    }
}

const MEGA_DRIVE_RANGE: &[(u64, u64)] = &[(0xFF_0000, 0x1_0000)];
const MEGA_DRIVE_AREAS: &[Area] = &[work_ram(0xFF_0000, 0x1_0000)];
const SNES_RANGE: &[(u64, u64)] = &[(0x7E_0000, 0x2_0000)];
const SNES_AREAS: &[Area] = &[work_ram(0x7E_0000, 0x2_0000)];
const PC_ENGINE_RANGE: &[(u64, u64)] = &[(0x1F_0000, 0x2000)];
const PC_ENGINE_AREAS: &[Area] = &[work_ram(0x1F_0000, 0x2000)];
const SEGA_8BIT_RANGE: &[(u64, u64)] = &[(0xC000, 0x2000)];
const SEGA_8BIT_AREAS: &[Area] = &[work_ram(0xC000, 0x2000)];
// CALIBURN 2026-12-02: RetroAchievements addresses (RDRAM offset; DS main
// RAM offset, the console's 0x0200_0000 + address).
const N64_RANGE: &[(u64, u64)] = &[(0, 0x80_0000)];
const N64_AREAS: &[Area] = &[work_ram(0, 0x80_0000)];
const NDS_RANGE: &[(u64, u64)] = &[(0, 0x40_0000)];
const NDS_AREAS: &[Area] = &[work_ram(0, 0x40_0000)];
// EXCALIBUR 2026-12-13: a home computer's whole RAM, by RAM address.
const RAM_64K_RANGE: &[(u64, u64)] = &[(0, 0x1_0000)];
const RAM_64K_AREAS: &[Area] = &[work_ram(0, 0x1_0000)];
const CPC_RANGE: &[(u64, u64)] = &[(0, 0x2_0000)];
const CPC_AREAS: &[Area] = &[
    Area {
        name: "main RAM",
        ..work_ram(0, 0x1_0000)
    },
    Area {
        name: "extra RAM banks",
        ..work_ram(0x1_0000, 0x1_0000)
    },
];
const MSX_RANGE: &[(u64, u64)] = &[(0, 0x4_0000)];
const MSX_AREAS: &[Area] = &[Area {
    name: "RAM (by place in the memory mapper)",
    ..work_ram(0, 0x4_0000)
}];
const PS2_RANGE: &[(u64, u64)] = &[(0, 0x200_0000)];
const PS2_AREAS: &[Area] = &[work_ram(0, 0x200_0000)];
/// The profile of a standalone PCSX2 session ([`super::pine`]). It has no
/// core file: it is never chosen by a RetroArch core, only by starting a
/// PCSX2 session.
pub const PCSX2_PROFILE_ID: &str = "playstation-2-pcsx2";
// PHOENIX 2026-12-04: the original Xbox's 64 MiB, by physical address.
const XBOX_RANGE: &[(u64, u64)] = &[(0, 0x400_0000)];
const XBOX_AREAS: &[Area] = &[work_ram(0, 0x400_0000)];
/// The profile of an xemu session ([`super::xemu_session`]). Like PCSX2's
/// it has no core file: it is chosen only by starting an xemu session.
pub const XEMU_PROFILE_ID: &str = "xbox-xemu";
// CALIBURN 2026-12-22: the PlayStation 3 as RPCS3 shows it. Its memory is
// mapped while the game runs (measured on a real game: a 6 MiB program and a
// 101 MiB heap, found after boot), so the profile names the three places a
// game's memory can be and accepts whatever of them exists; one snapshot may
// be larger than the 64 MiB the other rows allow.
const PS3_WINDOW: &[(u64, u64)] = &[
    (0x0001_0000, 0x0FFF_0000),
    (0x3000_0000, 0x2000_0000),
    (0xD000_0000, 0x1000_0000),
];
const fn ps3_area(start: u64, len: u64, name: &'static str) -> Area {
    Area {
        start,
        len,
        name,
        domain: MemoryDomain::SystemRam,
        kind: MemoryKind::Ram,
        bank: FIXED,
        labels: Basis::Spike,
    }
}
const PS3_AREAS: &[Area] = &[
    ps3_area(0x0001_0000, 0x0FFF_0000, "program and its data"),
    ps3_area(0x3000_0000, 0x2000_0000, "game heap"),
    ps3_area(0xD000_0000, 0x1000_0000, "thread stacks (read only)"),
];
/// The most one PlayStation 3 snapshot may hold (a real game: about 107 MiB).
const PS3_SNAPSHOT: u64 = 192 * 1024 * 1024;
/// The id RPCS3 sessions write under (see [`super::rpcs3_work`]). Like
/// PCSX2's it has no core file: it is chosen only by starting an RPCS3
/// session.
pub const RPCS3_PROFILE_ID: &str = "playstation-3-rpcs3";

/// Every profile, in the owner's scope order.
pub const PROFILES: &[Profile] = &[
    Profile {
        id: "spectrum-48k-fuse",
        title: "ZX Spectrum 48K (Fuse core)",
        core_file: "fuse_libretro",
        core_options: &[("fuse_machine", "Spectrum 48K")],
        support: Support::Supported,
        find_refusal: None,
        not_working_yet: false,
        discovery: DiscoveryPlan::SIXTY_FOUR_K,
        required_map: &[(0x0000, 0x1_0000)],
        optional_map: &[],
        window: &[],
        snapshot_limit: 0,
        checks: &[SPECTRUM_48K_ROM],
        areas: &[
            Area {
                start: 0x0000,
                len: 0x4000,
                name: "ROM",
                domain: MemoryDomain::CpuBus,
                kind: MemoryKind::Rom,
                bank: FIXED,
                labels: Basis::Spike,
            },
            Area {
                start: 0x4000,
                len: 0x1B00,
                name: "screen (pixels and colours)",
                domain: MemoryDomain::VideoRam,
                kind: MemoryKind::Ram,
                bank: FIXED,
                labels: Basis::Source,
            },
            Area {
                start: 0x5B00,
                len: 0xA500,
                name: "RAM",
                domain: MemoryDomain::SystemRam,
                kind: MemoryKind::Ram,
                bank: FIXED,
                labels: Basis::Source,
            },
        ],
        byte_order: (ByteOrder::Little, Basis::Spike),
        witness: Some(FrameWitness::SPECTRUM_FRAMES),
        input_polling: InputPolling::OncePerFrameObserved,
        capabilities: CapabilityRow {
            read: Measured::BOTH,
            pause: Measured::BOTH,
            frame_advance: Measured::BOTH,
            paused_stable: Measured::BOTH,
        },
        notes: &[
            "Little-endian, measured by a counter carrying into the next byte.",
            "FRAMES at 0x5C78 is named by this profile; finding it is a pipeline check.",
        ],
    },
    Profile {
        id: "spectrum-128k-fuse",
        title: "ZX Spectrum 128K (Fuse core)",
        core_file: "fuse_libretro",
        core_options: &[("fuse_machine", "Spectrum 128K")],
        support: Support::PartlyUsable,
        find_refusal: None,
        not_working_yet: false,
        discovery: DiscoveryPlan::SIXTY_FOUR_K,
        required_map: &[(0x0000, 0x1_0000)],
        // The 128K ROM start was not measured; no check until it is.
        optional_map: &[],
        window: &[],
        snapshot_limit: 0,
        checks: &[],
        areas: &[
            Area {
                start: 0x0000,
                len: 0x4000,
                name: "ROM (one of two, not known which)",
                domain: MemoryDomain::CpuBus,
                kind: MemoryKind::Rom,
                bank: BANK_UNKNOWN,
                labels: Basis::Source,
            },
            Area {
                start: 0x4000,
                len: 0x4000,
                name: "RAM bank 5 (screen)",
                domain: MemoryDomain::SystemRam,
                kind: MemoryKind::Ram,
                bank: FIXED,
                labels: Basis::Source,
            },
            Area {
                start: 0x8000,
                len: 0x4000,
                name: "RAM bank 2",
                domain: MemoryDomain::SystemRam,
                kind: MemoryKind::Ram,
                bank: FIXED,
                labels: Basis::Source,
            },
            Area {
                start: 0xC000,
                len: 0x4000,
                name: "RAM bank paged in when the game loaded",
                domain: MemoryDomain::SystemRam,
                kind: MemoryKind::Ram,
                bank: BANK_UNKNOWN,
                labels: Basis::Spike,
            },
        ],
        byte_order: (ByteOrder::Little, Basis::Spike),
        witness: Some(FrameWitness::SPECTRUM_FRAMES),
        // Not observed for the 128K machine: steps are never counted as verified.
        input_polling: InputPolling::Unknown,
        capabilities: CapabilityRow {
            read: Measured::SPIKE,
            pause: Measured::SPIKE,
            frame_advance: Measured::NO,
            paused_stable: Measured::SPIKE,
        },
        notes: &[
            "RetroArch shows three of the eight RAM banks: 5, 2, and at 0xC000 the one that was paged in when the game loaded. They stay the same for the whole session.",
            "The machine is proved by its whole ROM before any value is changed.",
        ],
    },
    Profile {
        id: "game-boy-gambatte",
        title: "Game Boy (gambatte core, partial map)",
        core_file: "gambatte_libretro",
        // W7: pinned to original Game Boy hardware (measured to take effect);
        // the session leaves the pin out for a Game Boy Color game.
        core_options: &[("gambatte_gb_hwmode", "GB")],
        support: Support::PartlyUsable,
        find_refusal: None,
        not_working_yet: false,
        discovery: DiscoveryPlan::SIXTY_FOUR_K,
        required_map: &[(0x0000, 0xA000), (0xC000, 0x2000)],
        optional_map: &[GAME_BOY_CART_RAM],
        window: &[],
        snapshot_limit: 0,
        checks: &[GAME_BOY_LOGO],
        areas: &[
            GAME_BOY_COMMON_AREAS[0],
            GAME_BOY_COMMON_AREAS[1],
            GAME_BOY_COMMON_AREAS[2],
            GAME_BOY_CART_RAM_AREA,
            GAME_BOY_COMMON_AREAS[3],
            GAME_BOY_COMMON_AREAS[4],
        ],
        byte_order: (ByteOrder::Unknown, Basis::NotMeasured),
        witness: None,
        input_polling: InputPolling::Unknown,
        capabilities: CapabilityRow {
            read: Measured::SPIKE,
            pause: Measured::SPIKE,
            frame_advance: Measured::SPIKE,
            paused_stable: Measured::SPIKE,
        },
        notes: &[
            "0xFE00-0xFFFF, including high RAM, is not exposed.",
            "Cartridge RAM (0xA000) is accepted when present, labelled bank unknown.",
            "Byte order not measured: 16-bit searches ask which order to use.",
        ],
    },
    Profile {
        id: "game-boy-mgba",
        title: "Game Boy (mgba core, fuller map)",
        core_file: "mgba_libretro",
        core_options: &[],
        // Probe stays allowed so F-mgba-stdin can still be investigated.
        support: Support::ProbeOnly,
        find_refusal: Some(MGBA_NOT_WORKING),
        not_working_yet: true,
        discovery: DiscoveryPlan::SIXTY_FOUR_K,
        required_map: &[
            (0x0000, 0xA000),
            (0xC000, 0x2000),
            (0xFE00, 0xA0),
            (0xFF00, 0x100),
        ],
        optional_map: &[GAME_BOY_CART_RAM],
        window: &[],
        snapshot_limit: 0,
        checks: &[GAME_BOY_LOGO],
        areas: &[
            GAME_BOY_COMMON_AREAS[0],
            GAME_BOY_COMMON_AREAS[1],
            GAME_BOY_COMMON_AREAS[2],
            GAME_BOY_CART_RAM_AREA,
            GAME_BOY_COMMON_AREAS[3],
            GAME_BOY_COMMON_AREAS[4],
            Area {
                start: 0xFE00,
                len: 0xA0,
                name: "sprite table (OAM)",
                domain: MemoryDomain::Oam,
                kind: MemoryKind::Ram,
                bank: FIXED,
                labels: Basis::Source,
            },
            Area {
                start: 0xFF00,
                len: 0x80,
                name: "I/O registers (not searched)",
                domain: MemoryDomain::Io,
                kind: MemoryKind::Mmio,
                bank: FIXED,
                labels: Basis::Source,
            },
            Area {
                start: 0xFF80,
                len: 0x7F,
                name: "high RAM",
                domain: MemoryDomain::HighRam,
                kind: MemoryKind::Ram,
                bank: FIXED,
                labels: Basis::Source,
            },
            Area {
                start: 0xFFFF,
                len: 0x1,
                name: "interrupt enable register (not searched)",
                domain: MemoryDomain::Io,
                kind: MemoryKind::Mmio,
                bank: FIXED,
                labels: Basis::Source,
            },
        ],
        byte_order: (ByteOrder::Unknown, Basis::NotMeasured),
        witness: None,
        input_polling: InputPolling::Unknown,
        capabilities: CapabilityRow {
            read: Measured::SPIKE,
            pause: Measured::SPIKE,
            frame_advance: Measured::NO,
            paused_stable: Measured::SPIKE,
        },
        notes: &[
            "RetroArch reports this core's Game Boy games as game_boy_advance; the profile ignores that.",
            "Byte order not measured: 16-bit searches ask which order to use.",
        ],
    },
    Profile {
        id: "amiga-puae",
        title: "Amiga (PUAE core)",
        core_file: "puae_libretro",
        core_options: &[],
        support: Support::ProbeOnly,
        find_refusal: Some(
            "Searching Amiga games is not available yet: no game has been seen to boot \
             under the finder (the test game's screen stayed black), so results could not \
             be trusted. You can still use \"probe\" to see what memory the core exposes.",
        ),
        not_working_yet: false,
        discovery: DiscoveryPlan {
            end: 0x100_0000,
            step: 0x1000,
            probe_high: false,
        },
        required_map: &[(0x00_0000, 0x80_0000)],
        optional_map: &[],
        window: &[],
        snapshot_limit: 0,
        checks: &[],
        areas: &[Area {
            start: 0x00_0000,
            len: 0x80_0000,
            name: "RAM (layout not confirmed; 2 MiB of fast RAM unaccounted for)",
            domain: MemoryDomain::Unknown,
            kind: MemoryKind::Unknown,
            bank: BankIdentity::Unknown,
            labels: Basis::NotMeasured,
        }],
        byte_order: (ByteOrder::Big, Basis::Spike),
        witness: None,
        input_polling: InputPolling::Unknown,
        capabilities: CapabilityRow {
            read: Measured::SPIKE,
            pause: Measured::SPIKE,
            frame_advance: Measured::SPIKE,
            paused_stable: Measured::SPIKE,
        },
        notes: &[
            "Big-endian, measured by counters carrying into the previous byte.",
            "The Kickstart ROM is not exposed.",
        ],
    },
    Profile {
        id: "atari-st-hatari",
        title: "Atari ST (Hatari core)",
        core_file: "hatari_libretro",
        core_options: &[],
        support: Support::NotSupported,
        find_refusal: Some(
            "Atari ST games are not supported: the Hatari core gives RetroArch no memory \
             map, so there is nothing the finder can read.",
        ),
        not_working_yet: false,
        discovery: DiscoveryPlan::SIXTY_FOUR_K,
        required_map: &[],
        optional_map: &[],
        window: &[],
        snapshot_limit: 0,
        checks: &[],
        areas: &[],
        byte_order: (ByteOrder::Big, Basis::Source),
        witness: None,
        input_polling: InputPolling::Unknown,
        capabilities: CapabilityRow {
            read: Measured::NO,
            pause: Measured::SPIKE,
            frame_advance: Measured::NO,
            paused_stable: Measured::NO,
        },
        notes: &["Every memory read was refused: \"no memory map defined\"."],
    },
    ram_profile(
        "mega-drive-genesis-plus-gx",
        "Mega Drive (Genesis Plus GX core)",
        "genesis_plus_gx_libretro",
        MEGA_DRIVE_RANGE,
        MEGA_DRIVE_AREAS,
        ByteOrder::Big,
    ),
    ram_profile(
        "mega-drive-picodrive",
        "Mega Drive (PicoDrive core)",
        "picodrive_libretro",
        MEGA_DRIVE_RANGE,
        MEGA_DRIVE_AREAS,
        ByteOrder::Big,
    ),
    ram_profile(
        "snes-snes9x",
        "Super Nintendo (Snes9x core)",
        "snes9x_libretro",
        SNES_RANGE,
        SNES_AREAS,
        ByteOrder::Little,
    ),
    ram_profile(
        "pc-engine-mednafen-pce",
        "PC Engine (Beetle PCE core)",
        "mednafen_pce_libretro",
        PC_ENGINE_RANGE,
        PC_ENGINE_AREAS,
        ByteOrder::Little,
    ),
    ram_profile(
        "pc-engine-mednafen-pce-fast",
        "PC Engine (Beetle PCE Fast core)",
        "mednafen_pce_fast_libretro",
        PC_ENGINE_RANGE,
        PC_ENGINE_AREAS,
        ByteOrder::Little,
    ),
    ram_profile(
        "master-system-genesis-plus-gx",
        "Master System (Genesis Plus GX core)",
        "genesis_plus_gx_libretro",
        SEGA_8BIT_RANGE,
        SEGA_8BIT_AREAS,
        ByteOrder::Little,
    ),
    ram_profile(
        "game-gear-genesis-plus-gx",
        "Game Gear (Genesis Plus GX core)",
        "genesis_plus_gx_libretro",
        SEGA_8BIT_RANGE,
        SEGA_8BIT_AREAS,
        ByteOrder::Little,
    ),
    ram_profile(
        "nintendo-64-parallel-n64",
        "Nintendo 64 (ParaLLEl N64 core)",
        "parallel_n64_libretro",
        N64_RANGE,
        N64_AREAS,
        ByteOrder::Big,
    ),
    ram_profile(
        "nintendo-ds-melonds",
        "Nintendo DS (melonDS core)",
        "melonds_libretro",
        NDS_RANGE,
        NDS_AREAS,
        ByteOrder::Little,
    ),
    ram_profile(
        "nintendo-ds-noods",
        "Nintendo DS (NooDS core)",
        "noods_libretro",
        NDS_RANGE,
        NDS_AREAS,
        ByteOrder::Little,
    ),
    ram_profile(
        "nintendo-ds-desmume2015",
        "Nintendo DS (DeSmuME 2015 core)",
        "desmume2015_libretro",
        NDS_RANGE,
        NDS_AREAS,
        ByteOrder::Little,
    ),
    ram_profile(
        "commodore-64-vice-x64sc",
        "Commodore 64 (VICE x64sc core)",
        "vice_x64sc_libretro",
        RAM_64K_RANGE,
        RAM_64K_AREAS,
        ByteOrder::Little,
    ),
    ram_profile(
        "amstrad-cpc-cap32",
        "Amstrad CPC (Caprice32 core)",
        "cap32_libretro",
        CPC_RANGE,
        CPC_AREAS,
        ByteOrder::Little,
    ),
    ram_profile(
        "msx-fmsx",
        "MSX (fMSX core)",
        "fmsx_libretro",
        MSX_RANGE,
        MSX_AREAS,
        ByteOrder::Little,
    ),
    ram_profile(
        "atari-8bit-atari800",
        "Atari 8-bit (Atari800 core)",
        "atari800_libretro",
        RAM_64K_RANGE,
        RAM_64K_AREAS,
        ByteOrder::Little,
    ),
    Profile {
        notes: &[
            "Main memory (32 MiB) of the running game, through standalone PCSX2's own memory interface (PCSX2 v2.8.2).",
            "PCSX2 cannot be paused from outside: a search takes a memory capture while the game keeps running.",
            "8-, 16- and 32-bit values can be changed and held; each change is read back in the same exchange.",
        ],
        ..ram_profile(
            PCSX2_PROFILE_ID,
            "PlayStation 2 (PCSX2)",
            "",
            PS2_RANGE,
            PS2_AREAS,
            ByteOrder::Little,
        )
    },
    Profile {
        notes: &[
            "The console's 64 MiB of memory, by physical address, through xemu's own machine monitor.",
            "xemu does not report frames and cannot step one frame: a search compares the game between one pause and the next.",
            "8-, 16- and 32-bit values can be changed and held through xemu's debugger; each change is checked against the running game and read back.",
        ],
        ..ram_profile(
            XEMU_PROFILE_ID,
            "Xbox (xemu)",
            "",
            XBOX_RANGE,
            XBOX_AREAS,
            ByteOrder::Little,
        )
    },
    Profile {
        required_map: &[],
        window: PS3_WINDOW,
        snapshot_limit: PS3_SNAPSHOT,
        notes: &[
            "The game's own memory as RPCS3 shows it: the program and its data, the heap and the threads' stacks, whatever exists while the game runs.",
            "RPCS3 does not report frames and cannot step one frame: a search compares the game between one stop and the next.",
            "8-, 16- and 32-bit values in the program's data and in the heap can be changed, each checked against the running game and read back. A value changed this way holds only while the game runs, unless the value is in the program's data and is kept.",
        ],
        ..ram_profile(
            RPCS3_PROFILE_ID,
            "PlayStation 3 (RPCS3)",
            "",
            &[],
            PS3_AREAS,
            ByteOrder::Big,
        )
    },
];

/// System files a machine's core reads from RetroArch's system folder, by
/// exact name; the finder copies those that are there. `needed`: without any
/// of them no game starts.
pub struct SystemFiles {
    pub names: &'static [&'static str],
    pub needed: bool,
}

/// The system files of a profile's machine; `None`: its core needs none.
pub fn system_files(profile_id: &str) -> Option<SystemFiles> {
    match profile_id {
        "msx-fmsx" => Some(SystemFiles {
            names: &[
                "MSX.ROM",
                "MSX2.ROM",
                "MSX2EXT.ROM",
                "MSX2P.ROM",
                "MSX2PEXT.ROM",
                "DISK.ROM",
                "FMPAC.ROM",
                "KANJI.ROM",
                "MSXDOS2.ROM",
            ],
            needed: true,
        }),
        // The core has a replacement system of its own.
        "atari-8bit-atari800" => Some(SystemFiles {
            names: &[
                "ATARIXL.ROM",
                "ATARIOSA.ROM",
                "ATARIOSB.ROM",
                "ATARIBAS.ROM",
            ],
            needed: false,
        }),
        _ => None,
    }
}

/// The profile with this id.
pub fn by_id(id: &str) -> Option<&'static Profile> {
    PROFILES.iter().find(|p| p.id == id)
}

/// The core library's file stem, e.g. `fuse_libretro` for
/// `/usr/lib/x86_64-linux-gnu/libretro/fuse_libretro.so`.
pub fn core_stem(core: &Path) -> Option<&str> {
    core.file_stem()?.to_str()
}

/// The profiles for one launched core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreProfiles {
    /// The finder has no profile for this core.
    NoProfile,
    /// Exactly one profile.
    One(&'static Profile),
    /// Several profiles share this core (the Fuse core has a 48K and a
    /// 128K profile). None is picked here: the caller must let the person
    /// choose, or decide from evidence it states.
    Ambiguous(Vec<&'static Profile>),
}

/// The profiles for the core that will be launched, chosen by the core file
/// only, never by the system or platform name. Never silently picks one
/// when several match.
pub fn for_core(core: &Path) -> CoreProfiles {
    let matches: Vec<&'static Profile> = match core_stem(core) {
        Some(stem) => PROFILES.iter().filter(|p| p.core_file == stem).collect(),
        None => Vec::new(),
    };
    match matches.as_slice() {
        [] => CoreProfiles::NoProfile,
        [one] => CoreProfiles::One(one),
        _ => CoreProfiles::Ambiguous(matches),
    }
}

/// [`for_core`], and where one core runs several machines that its games tell
/// apart (Genesis Plus GX), the one this game is for: by its header, or
/// without one by its file type. `head` is the start of the game file
/// ([`GAME_HEAD`] bytes). A game that fits neither stays ambiguous, and the
/// wrong machine is refused later (RetroArch reports another memory size).
pub fn for_game(core: &Path, content: &Path, head: &[u8]) -> CoreProfiles {
    let CoreProfiles::Ambiguous(list) = for_core(core) else {
        return for_core(core);
    };
    let ext = content
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    // A short or truncated file has no region byte: never read past `head`.
    let region = (head.get(0x7FF0..0x7FF8) == Some(b"TMR SEGA"))
        .then(|| head.get(0x7FFF).map(|b| b >> 4))
        .flatten();
    let id = match (head.get(0x100..0x104), region, ext.as_deref()) {
        (Some(b"SEGA"), _, _) => "mega-drive-genesis-plus-gx",
        (_, Some(3 | 4), _) => "master-system-genesis-plus-gx",
        (_, Some(5..=7), _) => "game-gear-genesis-plus-gx",
        (_, None, Some("sms")) => "master-system-genesis-plus-gx",
        (_, None, Some("gg")) => "game-gear-genesis-plus-gx",
        (_, None, Some("md" | "gen" | "smd")) => "mega-drive-genesis-plus-gx",
        _ => return CoreProfiles::Ambiguous(list),
    };
    match list.iter().find(|p| p.id == id) {
        Some(p) => CoreProfiles::One(p),
        None => CoreProfiles::Ambiguous(list),
    }
}

/// The bytes of a game file [`for_game`] and [`Profile::alternative_for`] need.
pub const GAME_HEAD: u64 = 0x8000;

impl Support {
    /// The status itself, in plain words.
    pub fn word(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::PartlyUsable => "partly usable",
            Self::ProbeOnly => "probe only",
            Self::NotSupported => "not supported",
        }
    }
}

impl Profile {
    /// The support status in plain words, as people should see it:
    /// "not working yet" when [`Profile::not_working_yet`] is set,
    /// otherwise [`Support::word`].
    pub fn status_label(&self) -> &'static str {
        if self.not_working_yet {
            "not working yet"
        } else {
            self.support.word()
        }
    }

    /// Another profile to offer when this one is not working yet, only for
    /// a game it suits: gambatte for an mgba original Game Boy cartridge,
    /// judged by the file's own header (`head`, at least 0x150 bytes), never
    /// by its name or system. Not for a Game Boy Color game, which the
    /// gambatte profile refuses. Whether the gambatte core is installed is for the
    /// caller to check.
    pub fn alternative_for(&self, head: &[u8]) -> Option<&'static Profile> {
        if self.not_working_yet
            && self.id == "game-boy-mgba"
            && super::write::content_is_original_game_boy(head)
        {
            by_id("game-boy-gambatte")
        } else {
            None
        }
    }

    /// The area holding `address`, if any.
    pub fn area_at(&self, address: u64) -> Option<&Area> {
        self.areas
            .iter()
            .find(|a| address >= a.start && address - a.start < a.len)
    }

    /// Refusal before anything starts (`NotSupported` only).
    pub fn start_refusal(&self) -> Option<&'static str> {
        match self.support {
            Support::NotSupported => self.find_refusal,
            _ => None,
        }
    }

    /// Refusal for `find` (`ProbeOnly` and `NotSupported`).
    pub fn search_refusal(&self) -> Option<&'static str> {
        match self.support {
            Support::ProbeOnly | Support::NotSupported => self.find_refusal,
            _ => None,
        }
    }

    /// The most bytes one snapshot may hold in a session of this profile.
    pub fn snapshot_bytes(&self) -> u64 {
        if self.snapshot_limit == 0 {
            archivefs_memscan::DEFAULT_SNAPSHOT_LIMIT
        } else {
            self.snapshot_limit
        }
    }

    /// Largest number of optional ranges (each subset is tried).
    pub const MAX_OPTIONAL: usize = 4;

    /// True when `found` (the runs the adapter discovered) is exactly the
    /// required ranges plus some whole optional ranges. The adapter joins
    /// touching runs (cart RAM at 0xA000 joins 0x0000-0x9FFF and
    /// 0xC000-0xDFFF into one run), so both sides are compared joined.
    pub fn map_matches(&self, found: &[(u64, u64)]) -> bool {
        let Some(found) = joined(found.iter().copied()) else {
            return false;
        };
        if !self.window.is_empty() {
            return found.iter().all(|(start, len)| {
                self.window.iter().any(|(from, span)| {
                    *start >= *from && start.checked_add(*len).is_some_and(|e| e <= from + span)
                })
            });
        }
        let n = self.optional_map.len().min(Self::MAX_OPTIONAL);
        (0u32..1 << n).any(|subset| {
            let ranges = self.required_map.iter().copied().chain(
                (0..n)
                    .filter(|i| subset & (1 << i) != 0)
                    .map(|i| self.optional_map[i]),
            );
            joined(ranges).is_some_and(|want| want == found)
        })
    }

    /// True when the areas do not overlap and together cover the required
    /// and optional ranges exactly.
    pub fn areas_cover_map(&self) -> bool {
        if !self.window.is_empty() {
            return match (
                joined(self.areas.iter().map(|a| (a.start, a.len))),
                joined(self.window.iter().copied()),
            ) {
                (Some(areas), Some(window)) => areas == window,
                _ => false,
            };
        }
        let all = self.required_map.iter().chain(self.optional_map).copied();
        match (
            joined(self.areas.iter().map(|a| (a.start, a.len))),
            joined(all),
        ) {
            (Some(areas), Some(map)) => areas == map,
            _ => false,
        }
    }
}

/// Sorts and joins touching ranges; `None` if any overlap or are empty.
fn joined(ranges: impl Iterator<Item = (u64, u64)>) -> Option<Vec<(u64, u64)>> {
    let mut ranges: Vec<(u64, u64)> = ranges.collect();
    ranges.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (start, len) in ranges {
        if len == 0 {
            return None;
        }
        match out.last_mut() {
            Some((s, l)) if *s + *l == start => *l += len,
            Some((s, l)) if *s + *l > start => return None,
            _ => out.push((start, len)),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_found() {
        for (i, p) in PROFILES.iter().enumerate() {
            assert!(PROFILES[i + 1..].iter().all(|q| q.id != p.id), "{}", p.id);
            assert_eq!(by_id(p.id).map(|q| q.id), Some(p.id));
        }
        assert!(by_id("game_boy_advance").is_none());
    }

    #[test]
    fn areas_cover_each_map_exactly() {
        for p in PROFILES {
            assert!(p.areas_cover_map(), "{}", p.id);
        }
    }

    #[test]
    fn checks_lie_inside_the_map() {
        for p in PROFILES {
            for c in p.checks {
                let end = c.address + c.bytes.len() as u64;
                assert!(
                    p.required_map
                        .iter()
                        .any(|(s, l)| c.address >= *s && end <= s + l),
                    "{} {}",
                    p.id,
                    c.what
                );
            }
        }
    }

    #[test]
    fn only_spectrum_48k_counts_steps_as_verified() {
        for p in PROFILES {
            let verified = p.input_polling == InputPolling::OncePerFrameObserved;
            assert_eq!(verified, p.id == "spectrum-48k-fuse", "{}", p.id);
            if verified {
                assert!(p.capabilities.frame_advance.adapter, "{}", p.id);
            }
        }
    }

    #[test]
    fn refusals_match_support() {
        for p in PROFILES {
            match p.support {
                Support::Supported | Support::PartlyUsable => {
                    assert!(
                        p.search_refusal().is_none() && p.start_refusal().is_none(),
                        "{}",
                        p.id
                    )
                }
                Support::ProbeOnly => {
                    assert!(
                        p.search_refusal().is_some() && p.start_refusal().is_none(),
                        "{}",
                        p.id
                    )
                }
                Support::NotSupported => {
                    assert!(
                        p.search_refusal().is_some() && p.start_refusal().is_some(),
                        "{}",
                        p.id
                    )
                }
            }
        }
        assert_eq!(by_id("amiga-puae").unwrap().support, Support::ProbeOnly);
        assert_eq!(
            by_id("atari-st-hatari").unwrap().support,
            Support::NotSupported
        );
        assert_eq!(by_id("game-boy-mgba").unwrap().support, Support::ProbeOnly);
    }

    #[test]
    fn not_working_yet_is_only_said_of_a_refused_profile() {
        for p in PROFILES {
            if p.not_working_yet {
                assert!(
                    matches!(p.support, Support::ProbeOnly | Support::NotSupported),
                    "{}",
                    p.id
                );
                assert!(p.search_refusal().is_some(), "{}", p.id);
                assert_eq!(p.status_label(), "not working yet", "{}", p.id);
            }
        }
        let labels: Vec<_> = PROFILES.iter().map(|p| (p.id, p.status_label())).collect();
        assert_eq!(
            labels,
            [
                ("spectrum-48k-fuse", "supported"),
                ("spectrum-128k-fuse", "partly usable"),
                ("game-boy-gambatte", "partly usable"),
                ("game-boy-mgba", "not working yet"),
                ("amiga-puae", "probe only"),
                ("atari-st-hatari", "not supported"),
                ("mega-drive-genesis-plus-gx", "partly usable"),
                ("mega-drive-picodrive", "partly usable"),
                ("snes-snes9x", "partly usable"),
                ("pc-engine-mednafen-pce", "partly usable"),
                ("pc-engine-mednafen-pce-fast", "partly usable"),
                ("master-system-genesis-plus-gx", "partly usable"),
                ("game-gear-genesis-plus-gx", "partly usable"),
                ("nintendo-64-parallel-n64", "partly usable"),
                ("nintendo-ds-melonds", "partly usable"),
                ("nintendo-ds-noods", "partly usable"),
                ("nintendo-ds-desmume2015", "partly usable"),
                ("commodore-64-vice-x64sc", "partly usable"),
                ("amstrad-cpc-cap32", "partly usable"),
                ("msx-fmsx", "partly usable"),
                ("atari-8bit-atari800", "partly usable"),
                ("playstation-2-pcsx2", "partly usable"),
                ("xbox-xemu", "partly usable"),
                ("playstation-3-rpcs3", "partly usable"),
            ]
        );
    }

    #[test]
    fn one_core_for_several_machines_is_chosen_by_the_game() {
        let core = Path::new("/x/genesis_plus_gx_libretro.so");
        let id = |name: &str, head: &[u8]| match for_game(core, Path::new(name), head) {
            CoreProfiles::One(p) => p.id,
            CoreProfiles::Ambiguous(_) => "ambiguous",
            CoreProfiles::NoProfile => "none",
        };
        let mut md = vec![0u8; 0x8000];
        md[0x100..0x104].copy_from_slice(b"SEGA");
        let sms = |region: u8| {
            let mut b = vec![0u8; 0x8000];
            b[0x7FF0..0x7FF8].copy_from_slice(b"TMR SEGA");
            b[0x7FFF] = region << 4;
            b
        };
        // The header decides, whatever the file is called.
        assert_eq!(id("a.gg", &md), "mega-drive-genesis-plus-gx");
        assert_eq!(id("a.bin", &sms(4)), "master-system-genesis-plus-gx");
        assert_eq!(id("a.sms", &sms(6)), "game-gear-genesis-plus-gx");
        // Without one, the file type; without both, nothing is chosen.
        assert_eq!(id("a.SMS", &[]), "master-system-genesis-plus-gx");
        assert_eq!(id("a.gg", &[]), "game-gear-genesis-plus-gx");
        assert_eq!(id("a.md", &[0; 0x200]), "mega-drive-genesis-plus-gx");
        assert_eq!(id("a.bin", &[]), "ambiguous");
        assert_eq!(id("a.sms", &sms(0)), "ambiguous");
        // Other cores are as before: Fuse stays ambiguous, one is one.
        assert!(matches!(
            for_game(Path::new("fuse_libretro.so"), Path::new("a.sms"), &md),
            CoreProfiles::Ambiguous(_)
        ));
        assert_eq!(
            for_game(Path::new("snes9x_libretro.so"), Path::new("a.sfc"), &[]),
            CoreProfiles::One(by_id("snes-snes9x").unwrap())
        );
    }

    #[test]
    fn a_truncated_file_with_the_sega_signature_never_panics() {
        // Codex P2 on #598: "TMR SEGA" fits at 0x7FF0 but the file ends before
        // the region byte at 0x7FFF. Opening Cheat Finder for it crashed.
        let core = Path::new("/x/genesis_plus_gx_libretro.so");
        for len in 0x7FF8..0x8000 {
            let mut head = vec![0u8; len];
            head[0x7FF0..0x7FF8].copy_from_slice(b"TMR SEGA");
            // No region byte: decided by the file type, or not at all.
            assert!(matches!(
                for_game(core, Path::new("a.bin"), &head),
                CoreProfiles::Ambiguous(_)
            ));
            assert_eq!(
                for_game(core, Path::new("a.gg"), &head),
                CoreProfiles::One(by_id("game-gear-genesis-plus-gx").unwrap())
            );
        }
    }

    #[test]
    fn profiles_are_found_by_the_launched_core_file_only() {
        let find = |core: &str| for_core(Path::new(core));
        let one = |core: &str| match find(core) {
            CoreProfiles::One(p) => p.id,
            other => panic!("{core}: {other:?}"),
        };
        assert_eq!(one("/elsewhere/gambatte_libretro.so"), "game-boy-gambatte");
        assert_eq!(one("mgba_libretro.so"), "game-boy-mgba");
        assert_eq!(one("/x/puae_libretro.so"), "amiga-puae");
        // A system or platform name is not a core.
        for name in [
            "ZX Spectrum",
            "Game Boy",
            "game_boy_advance",
            "spectrum-48k-fuse",
            "/usr/lib/x86_64-linux-gnu/libretro/nestopia_libretro.so",
            "",
        ] {
            assert_eq!(find(name), CoreProfiles::NoProfile, "{name}");
        }
    }

    #[test]
    fn a_core_with_two_profiles_is_ambiguous_and_none_is_picked() {
        match for_core(Path::new(
            "/usr/lib/x86_64-linux-gnu/libretro/fuse_libretro.so",
        )) {
            CoreProfiles::Ambiguous(all) => {
                let ids: Vec<_> = all.iter().map(|p| p.id).collect();
                assert_eq!(ids, ["spectrum-48k-fuse", "spectrum-128k-fuse"]);
            }
            other => panic!("expected ambiguous, got {other:?}"),
        }
        // Every core with more than one profile is reported as ambiguous.
        // Standalone emulators (PCSX2, xemu) have no core file: they are
        // chosen by starting their own session, never by a core.
        for p in PROFILES.iter().filter(|p| !p.core_file.is_empty()) {
            let n = PROFILES
                .iter()
                .filter(|q| q.core_file == p.core_file)
                .count();
            let path = format!("/x/{}.so", p.core_file);
            assert_eq!(
                matches!(for_core(Path::new(&path)), CoreProfiles::Ambiguous(_)),
                n > 1,
                "{}",
                p.id
            );
        }
        // ...and no core, however named, picks one of them.
        for core in ["/x/.so", "/x/pcsx2.so", "/x/xemu.so"] {
            assert_eq!(for_core(Path::new(core)), CoreProfiles::NoProfile, "{core}");
        }
    }

    fn cartridge_head(logo: &[u8]) -> Vec<u8> {
        let mut head = vec![0u8; 0x150];
        head[0x104..0x104 + logo.len()].copy_from_slice(logo);
        head
    }

    #[test]
    fn gambatte_is_offered_only_for_an_original_game_boy_cartridge_on_mgba() {
        let mgba = by_id("game-boy-mgba").unwrap();
        let gb = cartridge_head(&GAME_BOY_HEADER_LOGO);
        assert_eq!(mgba.alternative_for(&gb).unwrap().id, "game-boy-gambatte");
        // A 16-character title ends at 0x143; still an original Game Boy game.
        let mut long_title = gb.clone();
        long_title[0x143] = 0x45;
        assert_eq!(
            mgba.alternative_for(&long_title).unwrap().id,
            "game-boy-gambatte"
        );
        // A Game Boy Color game has the same logo (its colour flag is at
        // 0x143); gambatte's profile refuses it, so it is not offered.
        for flag in [0x80, 0xC0] {
            let mut gbc = gb.clone();
            gbc[0x143] = flag;
            assert!(mgba.alternative_for(&gbc).is_none(), "{flag:#x}");
        }
        // Too short to tell.
        assert!(mgba.alternative_for(&gb[..0x14F]).is_none());
        // Game Boy Advance (logo elsewhere), a ZIP, a short or damaged file.
        let mut gba = vec![0u8; 0x150];
        gba[0x04..0x08].copy_from_slice(&[0x24, 0xFF, 0xAE, 0x51]);
        let mut zip = vec![0u8; 0x150];
        zip[..4].copy_from_slice(b"PK\x03\x04");
        let mut damaged = gb.clone();
        damaged[0x133] ^= 0xFF;
        for head in [gba, zip, gb[..0x133].to_vec(), damaged, Vec::new()] {
            assert!(mgba.alternative_for(&head).is_none());
        }
        // Only a profile that is not working yet offers another one.
        for p in PROFILES.iter().filter(|p| !p.not_working_yet) {
            assert!(p.alternative_for(&gb).is_none(), "{}", p.id);
        }
    }

    #[test]
    fn unmeasured_byte_order_stays_unknown() {
        for p in PROFILES {
            if p.byte_order.1 == Basis::NotMeasured {
                assert_eq!(p.byte_order.0, ByteOrder::Unknown, "{}", p.id);
            }
        }
    }

    #[test]
    fn game_boy_profiles_differ_only_where_measured() {
        let g = by_id("game-boy-gambatte").unwrap();
        let m = by_id("game-boy-mgba").unwrap();
        assert_eq!(&m.required_map[..2], g.required_map);
        assert_eq!(m.optional_map, g.optional_map);
        assert!(g.area_at(0xFF80).is_none(), "gambatte exposes no high RAM");
        assert_eq!(m.area_at(0xFF80).unwrap().domain, MemoryDomain::HighRam);
        assert_eq!(m.area_at(0xFF10).unwrap().kind, MemoryKind::Mmio);
    }

    /// The Super Mario Land map as the adapter reported it (spike, gambatte).
    const SML_GAMBATTE: [(u64, u64); 2] = [(0x0000, 0xA000), (0xC000, 0x2000)];

    #[test]
    fn game_boy_accepts_the_super_mario_land_map() {
        let g = by_id("game-boy-gambatte").unwrap();
        assert!(g.map_matches(&SML_GAMBATTE));
        let m = by_id("game-boy-mgba").unwrap();
        assert!(m.map_matches(&[
            (0x0000, 0xA000),
            (0xC000, 0x2000),
            (0xFE00, 0xA0),
            (0xFF00, 0x100)
        ]));
    }

    #[test]
    fn game_boy_accepts_the_map_with_cart_ram() {
        let g = by_id("game-boy-gambatte").unwrap();
        // Joined into one run by the adapter, or reported as three pieces.
        assert!(g.map_matches(&[(0x0000, 0xE000)]));
        assert!(g.map_matches(&[(0x0000, 0xA000), (0xA000, 0x2000), (0xC000, 0x2000)]));
        let m = by_id("game-boy-mgba").unwrap();
        assert!(m.map_matches(&[(0x0000, 0xE000), (0xFE00, 0xA0), (0xFF00, 0x100)]));
        let ram = g.area_at(0xA123).unwrap();
        assert_eq!(ram.name, "cart RAM, bank unknown");
        assert_eq!(ram.domain, MemoryDomain::CartRam);
        assert_eq!(ram.bank, BankIdentity::Unknown, "so never exportable");
    }

    #[test]
    fn game_boy_refuses_an_unexpected_range() {
        let g = by_id("game-boy-gambatte").unwrap();
        for found in [
            // Something extra beyond the known ranges.
            vec![(0x0000, 0xA000), (0xC000, 0x2000), (0xFF80, 0x7F)],
            // Only part of the cart RAM range.
            vec![(0x0000, 0xB000), (0xC000, 0x2000)],
            // A required range missing or cut short.
            vec![(0x0000, 0xA000)],
            vec![(0x0000, 0x8000), (0xC000, 0x2000)],
            // Overlapping or empty reports.
            vec![(0x0000, 0xA000), (0x9000, 0x2000), (0xC000, 0x2000)],
            vec![(0x0000, 0xA000), (0xC000, 0x2000), (0xF000, 0)],
            vec![],
        ] {
            assert!(!g.map_matches(&found), "{found:x?}");
        }
        let s = by_id("spectrum-48k-fuse").unwrap();
        assert!(s.map_matches(&[(0, 0x1_0000)]));
        assert!(!s.map_matches(&[(0, 0x1_0000), (0x1_0000, 0x1000)]));
    }

    #[test]
    fn optional_ranges_stay_within_the_subset_limit() {
        for p in PROFILES {
            assert!(p.optional_map.len() <= Profile::MAX_OPTIONAL, "{}", p.id);
        }
    }
}

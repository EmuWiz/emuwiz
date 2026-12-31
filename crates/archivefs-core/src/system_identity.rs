//! Who made each system, when, and what kind of machine it is.
//!
//! A cheap, read-only fact table keyed by the platform registry's stable id
//! (see [`crate::platform::PLATFORMS`]); a test keeps the two in step so no
//! system, however obscure, is left without a line. The Library switcher and
//! Home highlights read [`one_line`]; the Emulators coverage state, BIOS
//! readiness and game counts stay in their own modules and are joined by the
//! caller, so nothing here is duplicated.

/// What kind of machine a system is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemKind {
    HomeConsole,
    Handheld,
    HomeComputer,
    Arcade,
    Other,
}

impl SystemKind {
    /// Plain words for a card.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::HomeConsole => "home console",
            Self::Handheld => "handheld",
            Self::HomeComputer => "home computer",
            Self::Arcade => "arcade",
            Self::Other => "software platform",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemIdentity {
    pub id: &'static str,
    pub maker: &'static str,
    /// Year of first release (0 when it is not one machine).
    pub year: u16,
    pub kind: SystemKind,
}

use SystemKind::{
    Arcade as Ar, Handheld as Hh, HomeComputer as Pc, HomeConsole as Co, Other as Ot,
};

const fn s(id: &'static str, maker: &'static str, year: u16, kind: SystemKind) -> SystemIdentity {
    SystemIdentity {
        id,
        maker,
        year,
        kind,
    }
}

pub const SYSTEM_IDENTITIES: &[SystemIdentity] = &[
    s("3DO", "Panasonic / The 3DO Company", 1993, Co),
    s("Acorn Archimedes", "Acorn Computers", 1987, Pc),
    s("Acorn Atom", "Acorn Computers", 1980, Pc),
    s("Acorn Electron", "Acorn Computers", 1983, Pc),
    s("Acorn Risc PC", "Acorn Computers", 1994, Pc),
    s("AmigaCD32", "Commodore", 1993, Co),
    s("Amstrad CPC", "Amstrad", 1984, Pc),
    s("AmstradGX4000", "Amstrad", 1990, Co),
    s("Apple II", "Apple", 1977, Pc),
    s("Apple IIGS", "Apple", 1986, Pc),
    s("Macintosh", "Apple", 1984, Pc),
    s("Arcade", "Various", 0, Ar),
    s("Atari2600", "Atari", 1977, Co),
    s("Atari5200", "Atari", 1982, Co),
    s("Atari7800", "Atari", 1986, Co),
    s("Atari 8-bit", "Atari", 1979, Pc),
    s("Atari Jaguar", "Atari", 1993, Co),
    s("Atari Lynx", "Atari", 1989, Hh),
    s("AtariST", "Atari", 1985, Pc),
    s("WonderSwan", "Bandai", 1999, Hh),
    s("WonderSwan Color", "Bandai", 2000, Hh),
    s("BBC Micro", "Acorn Computers", 1981, Pc),
    s("CasioLoopy", "Casio", 1995, Co),
    s("ColecoVision", "Coleco", 1982, Co),
    s("Commodore 128", "Commodore", 1985, Pc),
    s("Commodore 16", "Commodore", 1984, Pc),
    s("Commodore 64", "Commodore", 1982, Pc),
    s("Amiga", "Commodore", 1985, Pc),
    s("Commodore CDTV", "Commodore", 1991, Co),
    s("Commodore Plus-4", "Commodore", 1984, Pc),
    s("VIC-20", "Commodore", 1980, Pc),
    s("Dragon / Tandy CoCo", "Dragon Data / Tandy", 1980, Pc),
    s("Enterprise", "Enterprise Computers", 1985, Pc),
    s("FM Towns", "Fujitsu", 1989, Pc),
    s("Vectrex", "General Consumer Electronics", 1982, Co),
    s("J2ME", "Sun Microsystems", 0, Ot),
    s("Intellivision", "Mattel", 1979, Co),
    s("Xbox", "Microsoft", 2001, Co),
    s("Xbox360", "Microsoft", 2005, Co),
    s("DOS", "Microsoft / IBM PC compatibles", 1981, Pc),
    s("MSX", "Microsoft / ASCII", 1983, Pc),
    s("MSX2", "Microsoft / ASCII", 1985, Pc),
    s("MSX turboR", "Panasonic / ASCII", 1990, Pc),
    s("NEC PC-8801", "NEC", 1981, Pc),
    s("PC-98", "NEC", 1982, Pc),
    s("NEC PC-9801", "NEC", 1982, Pc),
    s("NeoGeo", "SNK", 1990, Co),
    s("NeoGeo64", "SNK", 1996, Ar),
    s("Neo Geo CD", "SNK", 1994, Co),
    s("Neo Geo Pocket", "SNK", 1998, Hh),
    s("Neo Geo Pocket Color", "SNK", 1999, Hh),
    s("Nintendo 3DS", "Nintendo", 2011, Hh),
    s("N64", "Nintendo", 1996, Co),
    s("Nintendo DS", "Nintendo", 2004, Hh),
    s("NES", "Nintendo", 1983, Co),
    s("Game Boy", "Nintendo", 1989, Hh),
    s("Game Boy Advance", "Nintendo", 2001, Hh),
    s("Game Boy Color", "Nintendo", 1998, Hh),
    s("GameCube", "Nintendo", 2001, Co),
    s("Pokemon Mini", "Nintendo", 2001, Hh),
    s("Switch", "Nintendo", 2017, Co),
    s("Virtual Boy", "Nintendo", 1995, Co),
    s("Wii", "Nintendo", 2006, Co),
    s("WiiU", "Nintendo", 2012, Co),
    s("NGage", "Nokia", 2003, Hh),
    s("Oric", "Tangerine / Oric Products", 1983, Pc),
    s("Palm OS", "Palm", 1996, Hh),
    s("PC", "IBM PC compatibles", 1981, Pc),
    s("PC Engine", "NEC / Hudson Soft", 1987, Co),
    s("PC Engine CD", "NEC / Hudson Soft", 1988, Co),
    s("PC-FX", "NEC", 1994, Co),
    s("Philips CD-i", "Philips", 1991, Co),
    s("Videopac", "Philips", 1978, Co),
    s("VC 4000", "Interton", 1978, Co),
    s("Daphne", "Various", 1983, Ar),
    s("Sega Beena", "Sega Toys", 2005, Co),
    s("ScummVM", "ScummVM team", 2001, Ot),
    s("Sega 32X", "Sega", 1994, Co),
    s("Dreamcast", "Sega", 1998, Co),
    s("GameGear", "Sega", 1990, Hh),
    s("MasterSystem", "Sega", 1985, Co),
    s("MegaDrive", "Sega", 1988, Co),
    s("Sega CD", "Sega", 1991, Co),
    s("Sega Pico", "Sega", 1993, Co),
    s("Saturn", "Sega", 1994, Co),
    s("Sharp X68000", "Sharp", 1987, Pc),
    s("PSX", "Sony", 1994, Co),
    s("PS2", "Sony", 2000, Co),
    s("PS3", "Sony", 2006, Co),
    s("PS4", "Sony", 2013, Co),
    s("PSP", "Sony", 2004, Hh),
    s("PlayStation Vita", "Sony", 2011, Hh),
    s("SNES", "Nintendo", 1990, Co),
    s("Thomson MO", "Thomson", 1984, Pc),
    s("Thomson TO", "Thomson", 1982, Pc),
    s("TurboGrafx-16", "NEC / Hudson Soft", 1989, Co),
    s("Watara Supervision", "Watara", 1992, Hh),
    s("ZX Spectrum", "Sinclair Research", 1982, Pc),
    s("Sufami Turbo", "Bandai", 1996, Co),
    s("Channel F", "Fairchild", 1976, Co),
    s("Famicom Disk System", "Nintendo", 1986, Co),
    s("Mega Duck", "Welback", 1993, Hh),
    s("My Vision", "Nichibutsu", 1983, Co),
    s("Nintendo DSi", "Nintendo", 2008, Hh),
    s("Nintendo DSiWare", "Nintendo", 2008, Hh),
    s("Videopac G7400", "Philips", 1983, Co),
    s("SC-3000", "Sega", 1983, Pc),
    s("SG-1000", "Sega", 1983, Co),
    s("Yamaha Copera", "Yamaha", 1993, Co),
    s("Game Pocket Computer", "Epoch", 1984, Hh),
    s("RCA Studio II", "RCA", 1977, Co),
    s("Aleck 64", "Seta / Nintendo", 1998, Ar),
    s("Sharp MZ", "Sharp", 1978, Pc),
    s("Sharp MZ-2200", "Sharp", 1983, Pc),
    s("Sharp X1", "Sharp", 1982, Pc),
    s("TI-99/4A", "Texas Instruments", 1981, Pc),
    s("Game.com", "Tiger Electronics", 1997, Hh),
    s("Visicom", "Toshiba", 1978, Co),
    s("CreatiVision", "VTech", 1981, Co),
    s("V.Smile", "VTech", 2004, Co),
    s("Sanyo MBC-550", "Sanyo", 1982, Pc),
    s("Telenova Compis", "Telenova", 1985, Pc),
    s("NUON", "VM Labs", 2000, Co),
    s("Leapster", "LeapFrog", 2003, Hh),
    s("Project EGG", "D4 Enterprise", 2001, Ot),
    s("Gizmondo", "Tiger Telematics", 2005, Hh),
    s("Pasopia", "Toshiba", 1981, Pc),
    s("Zeebo", "Zeebo (Tectoy / Qualcomm)", 2009, Co),
];

/// The facts for one system (by registry id, case-insensitive).
#[must_use]
pub fn lookup(id: &str) -> Option<&'static SystemIdentity> {
    SYSTEM_IDENTITIES
        .iter()
        .find(|row| row.id.eq_ignore_ascii_case(id))
}

/// A short line for a card: "Acorn Computers, 1987, home computer".
#[must_use]
pub fn one_line(id: &str) -> Option<String> {
    let row = lookup(id)?;
    Some(if row.year == 0 {
        format!("{}, {}", row.maker, row.kind.label())
    } else {
        format!("{}, {}, {}", row.maker, row.year, row.kind.label())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::PLATFORMS;

    #[test]
    fn every_registry_system_has_a_line_and_nothing_extra() {
        for platform in PLATFORMS {
            assert!(
                lookup(platform.id).is_some(),
                "{} has no identity",
                platform.id
            );
        }
        for row in SYSTEM_IDENTITIES {
            assert!(
                PLATFORMS.iter().any(|p| p.id == row.id),
                "{} is not a registry system",
                row.id
            );
        }
        assert_eq!(SYSTEM_IDENTITIES.len(), PLATFORMS.len());
    }

    #[test]
    fn the_line_reads_in_plain_words() {
        assert_eq!(
            one_line("acorn archimedes").as_deref(),
            Some("Acorn Computers, 1987, home computer")
        );
        assert_eq!(one_line("Arcade").as_deref(), Some("Various, arcade"));
        assert!(one_line("Not A System").is_none());
    }
}

//! Which system a DAT catalogue describes, read from the catalogue's own
//! header name.
//!
//! This answers "is this file an ordinary game list for one system, and
//! which one?" so a person does not have to assign every catalogue by hand.
//! It is deliberately narrow:
//!
//! - Only the header `<name>` (and the parser's ecosystem) are used. A file
//!   name is never evidence here: a renamed or misleadingly named file is
//!   recognised from what it says inside, or not at all.
//! - Systems are matched exactly against the reviewed platform alias registry
//!   ([`crate::canonical_platform_for_alias`]), the reviewed TOSEC system table
//!   and the short reviewed table below. Nothing is trimmed word by word or
//!   matched by similarity.
//! - Anything that is not an ordinary game list (downloadable content, source
//!   code, scans, development material, encrypted variants, an unfamiliar
//!   label) is reported as such and is never treated as the ordinary list.
//! - Recognition is a suggestion. Nothing here writes settings, reads game
//!   files, or makes any game Verified: verification still needs an exact
//!   content match against the catalogue.

use crate::dat::model::DatEcosystem;
use crate::dat::tosec_release_pack::{TosecFriendlyCategory, classify_tosec_catalogue_name};
use crate::dat::tosec_system_projection::{PlatformForTosecSystem, platform_for_tosec_system};
use crate::platform::{display_name_for, equivalent_platform_ids};

/// What a catalogue's header says it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogueRecognition {
    /// The ordinary game list for one system. The only kind that may be
    /// offered as a safe match.
    Games { platform: &'static str },
    /// The right system, but not its ordinary game list (for example
    /// downloadable content or e-Reader cards). Only used if a person
    /// chooses it.
    Extras {
        platform: &'static str,
        what: String,
    },
    /// A system's discs collected outside Redump's reviewed disc database
    /// ("Non-Redump"). It may be a genuine game list, but its contents are
    /// not vouched for the way an ordinary list is, so it is never a safe
    /// match: a person must review it and choose its system themselves.
    NeedsReview {
        platform: &'static str,
        /// Why, in plain English (for example "collected outside Redump").
        why: String,
    },
    /// The header names more than one different system.
    Ambiguous { platforms: Vec<&'static str> },
    /// One catalogue for many systems (MAME, FinalBurn Neo, software lists,
    /// PC-based arcade boards).
    SeveralSystems,
    /// Not a list of games at all (source code, scans, soundtracks).
    NotGames { what: &'static str },
    /// The header names a system EmuWiz does not know.
    NotRecognised { name: String },
    /// The header has no name.
    NoName,
}

impl CatalogueRecognition {
    /// The system of an ordinary game list; `None` for everything else.
    pub fn safe_platform(&self) -> Option<&'static str> {
        match self {
            Self::Games { platform } => Some(platform),
            _ => None,
        }
    }

    /// The system the catalogue belongs to, ordinary list or extras.
    pub fn platform(&self) -> Option<&'static str> {
        match self {
            Self::Games { platform }
            | Self::Extras { platform, .. }
            | Self::NeedsReview { platform, .. } => Some(platform),
            _ => None,
        }
    }

    /// Whether this recognition belongs to `platform` (equivalent ids, such
    /// as `PC Engine` and `TurboGrafx-16`, count as the same system).
    pub fn is_for(&self, platform: &str) -> bool {
        self.platform()
            .is_some_and(|own| same_platform(own, platform))
    }

    /// Whether a catalogue recognised like this may be used for `platform`
    /// when the person chose that system for it themselves.
    ///
    /// Their choice counts wherever the header leaves the system open: it
    /// names a part of the system's games, one of several systems, a system
    /// EmuWiz does not know, or nothing. It never turns a list whose header
    /// names a different system, several systems at once, or no games at all
    /// into one for `platform`: no result from it could be saved.
    pub fn allows_choice(&self, platform: &str) -> bool {
        match self {
            Self::Games { .. } | Self::Extras { .. } | Self::NeedsReview { .. } => {
                self.is_for(platform)
            }
            Self::Ambiguous { platforms } => platforms
                .iter()
                .any(|candidate| same_platform(candidate, platform)),
            Self::NotRecognised { .. } | Self::NoName => true,
            Self::SeveralSystems | Self::NotGames { .. } => false,
        }
    }

    /// One plain-English sentence for a person.
    pub fn describe(&self) -> String {
        match self {
            Self::Games { platform } => format!("{} games", display_name_for(platform)),
            Self::Extras { platform, what } => {
                format!("{} extras: {what}", display_name_for(platform))
            }
            Self::NeedsReview { platform, why } => {
                format!("{} discs {why}", display_name_for(platform))
            }
            Self::Ambiguous { platforms } => format!(
                "Could be {}",
                platforms
                    .iter()
                    .map(|p| display_name_for(p))
                    .collect::<Vec<_>>()
                    .join(" or ")
            ),
            Self::SeveralSystems => "Covers several systems".to_string(),
            Self::NotGames { what } => format!("Not a game list ({what})"),
            Self::NotRecognised { name } => {
                format!("EmuWiz does not support this system yet ({name})")
            }
            Self::NoName => "The catalogue does not say which system it is for".to_string(),
        }
    }
}

/// Whether two canonical ids name the same system.
pub fn same_platform(left: &str, right: &str) -> bool {
    left == right || equivalent_platform_ids(left).contains(&right)
}

/// Names that are not game lists. Matched exactly, at the start of the name.
const NOT_GAMES: &[(&str, &str)] = &[
    ("Source Code - ", "source code"),
    ("Unofficial - Video Game OSTs", "soundtracks"),
    ("Unofficial - Video Game Magazine Scans", "magazine scans"),
    ("Unofficial - Video Game Manual Scans", "manual scans"),
    ("Unofficial - Video Game Scans", "scans"),
    ("Unofficial - Video Game Documents", "documents"),
    ("Unofficial - Super Mario Maker Courses", "level files"),
    ("Nintendo - Wallpapers", "wallpapers"),
    ("Nintendo - amiibo", "figure data"),
    ("Non-Redump - Audio CD", "audio discs"),
    ("Non-Redump - BD-Video", "video discs"),
    ("Non-Redump - DVD-Video", "video discs"),
    ("CD-ROM", "general discs"),
    ("DVD-ROM", "general discs"),
    ("MP3 CD", "audio discs"),
    ("Audio CD", "audio discs"),
    ("Enhanced CD", "audio discs"),
    ("MP3 Audio Disc", "audio discs"),
    ("BD-Video", "video discs"),
    ("DVD-Video", "video discs"),
    ("HD DVD-Video", "video discs"),
    ("Video CD", "video discs"),
    ("Photo CD", "picture discs"),
    (
        "Datel - PlayStation Cheat Device Updates",
        "cheat device updates",
    ),
];

/// Catalogues for many systems, by exact name.
const SEVERAL_SYSTEMS: &[&str] = &[
    "Arcade - PC-based",
    "Project EGG",
    "Nintendo - Misc",
    "Unofficial - Obscure Gamers",
];

/// Reviewed No-Intro/Redump system names the alias registry does not spell.
/// Exact matches only. An entry with several platforms is a genuine
/// ambiguity (for example, a PC catalogue can hold DOS or Windows games).
const REVIEWED_SYSTEM_NAMES: &[(&str, &[&str])] = &[
    ("Apple - II", &["Apple II"]),
    ("Apple - IIe", &["Apple II"]),
    ("Apple - II Plus", &["Apple II"]),
    ("Apple - IIGS", &["Apple IIGS"]),
    ("Atari - 8-bit Family", &["Atari 8-bit"]),
    ("Nintendo - New Nintendo 3DS", &["Nintendo 3DS"]),
    ("Sinclair - ZX Spectrum +3", &["ZX Spectrum"]),
    ("NEC - PC-88 series", &["NEC PC-8801"]),
    ("IBM - PC and Compatibles", &["PC", "DOS"]),
    ("IBM - PC Compatible", &["PC", "DOS"]),
    ("IBM - PC compatible", &["PC", "DOS"]),
    (
        "Acorn - Archimedes & Risc PC",
        &["Acorn Archimedes", "Acorn Risc PC"],
    ),
    ("Atari - ST series", &["AtariST"]),
    ("Fujitsu - FM Towns series", &["FM Towns"]),
    ("NEC - PC-98 series", &["PC-98"]),
    ("NEC - PC Engine CD & TurboGrafx CD", &["PC Engine CD"]),
    ("NEC - PC-FX & PC-FXGA", &["PC-FX"]),
    ("Sega - Mega CD & Sega CD", &["Sega CD"]),
];

/// Add-on systems the platform registry deliberately folds into a parent
/// platform. Their catalogues belong to the parent but are never its
/// ordinary game list.
const ADD_ON_SYSTEMS: &[(&str, &str, &str)] = &[
    (
        "Nintendo - Family Computer Disk System",
        "NES",
        "Famicom Disk System disks",
    ),
    ("Nintendo - Nintendo DSi", "Nintendo DS", "DSi software"),
    (
        "NEC - PC Engine SuperGrafx",
        "PC Engine",
        "SuperGrafx games",
    ),
];

/// Parenthesised labels that only say how the same games were dumped or
/// stored. A catalogue whose labels are all in this list is still the
/// ordinary game list. Every other label makes it extras.
const FORMAT_LABELS: &[&str] = &[
    "Headered",
    "Headerless",
    "BigEndian",
    "ByteSwapped",
    "A78",
    "BIN",
    "ROM",
    "JAG",
    "J64",
    "ABS",
    "COF",
    "LNX",
    "LYX",
    "BLL",
    "Flux",
    "KryoFlux",
    "Kryoflux",
    "Bitstream",
    "Bitstreams",
    "FluxDumps",
    "A2R",
    "WOZ",
    "DC42",
    "HDM",
    "Greaseweazle",
    "IPF",
    "SCP",
    "Tapes",
    "PP",
    "QD",
    "FDS",
    "HardDisk",
    "Waveform",
    "Discs",
];

/// Plain-English names for labels that mark extras.
const EXTRA_LABELS: &[(&[&str], &str)] = &[
    (
        &["DLC", "Updates and DLC", "Split DLC"],
        "downloadable content",
    ),
    (&["Updates", "Title Updates"], "updates"),
    (&["Themes"], "themes"),
    (&["Avatars"], "avatars"),
    (&["Video", "UMD Video", "BD-Video Extras"], "video"),
    (&["UMD Music"], "music"),
    (&["Memory Card", "Visual Memory Unit"], "memory card data"),
    (
        &["Development Kit Hard Drives", "Dev", "Dev ROMs", "Lotcheck"],
        "development material",
    ),
    (&["e-Reader"], "e-Reader cards"),
    (&["Multiboot"], "multiboot programs"),
    (&["Play-Yan"], "Play-Yan media"),
    (&["Download Play"], "Download Play programs"),
    (
        &[
            "Digital",
            "CDN",
            "PSN",
            "Pre-Install",
            "SpotPass",
            "Content",
        ],
        "digital downloads",
    ),
    (&["Encrypted"], "encrypted copies"),
    (&["Decrypted"], "decrypted copies"),
    (&["Private"], "private dumps"),
    (&["Deprecated"], "older dumps"),
    (&["Misc", "Uncategorized"], "mixed content"),
];

/// Trailing ` - ` segments of a No-Intro/Redump name that mark extras.
const EXTRA_SEGMENTS: &[(&str, &str)] = &[("BIOS Images", "BIOS files"), ("BIOS", "BIOS files")];

/// Recognises a catalogue from its header name and parsed ecosystem.
pub fn recognise_catalogue(
    header_name: Option<&str>,
    ecosystem: Option<DatEcosystem>,
) -> CatalogueRecognition {
    // A MAME arcade list is the ordinary game list for the Arcade system, so
    // it can be assigned like any other. Its software lists and FBNeo are
    // not: they span several systems and are never assigned automatically.
    if ecosystem == Some(DatEcosystem::MAMEArcade) {
        return CatalogueRecognition::Games { platform: "Arcade" };
    }
    // A MAME software list is one system's list: its root element names it
    // (`<softwarelist name="gx4000">`) and a managed one is checked against
    // that name when it is downloaded. Only the lists EmuWiz has checked
    // against real files ([`super::managed_sources::MAME_LISTS_BY_SYSTEM`])
    // are taken for their system; any other stays unassigned.
    if ecosystem == Some(DatEcosystem::MAMESoftwareList)
        && let Some(system) = header_name
            .map(str::trim)
            .and_then(super::managed_sources::mame_list_system)
    {
        return CatalogueRecognition::Games { platform: system };
    }
    if matches!(
        ecosystem,
        Some(DatEcosystem::MAMESoftwareList | DatEcosystem::FBNeo)
    ) {
        return CatalogueRecognition::SeveralSystems;
    }
    let Some(name) = header_name.map(str::trim).filter(|name| !name.is_empty()) else {
        return CatalogueRecognition::NoName;
    };
    if let Some((_, what)) = NOT_GAMES
        .iter()
        .find(|(prefix, _)| starts_with_name(name, prefix))
    {
        return CatalogueRecognition::NotGames { what };
    }
    if SEVERAL_SYSTEMS
        .iter()
        .any(|exact| starts_with_name(name, exact))
    {
        return CatalogueRecognition::SeveralSystems;
    }
    // Redump's "Arcade - Sega - Naomi" and the like: the discs of one arcade
    // board each. MAME's list is the one that names Arcade's games.
    if name.starts_with("Arcade - ") {
        return CatalogueRecognition::NotRecognised {
            name: name.to_string(),
        };
    }
    if let Some(tosec) = recognise_tosec(name) {
        return tosec;
    }
    recognise_no_intro_style(name)
}

/// Whether the list is known to hold only a side of its system: updates, demos,
/// discs outside Redump and the like. Nothing is set by this. It is less strict
/// than [`recognise_catalogue`], which asks before it uses a list whose name
/// has one word it does not know: how the dumps are stored and which region
/// they are from leave a list the normal one, and so does PSN for the systems
/// whose games are sold there as packages.
pub fn is_special_list(header_name: Option<&str>, ecosystem: Option<DatEcosystem>) -> bool {
    use CatalogueRecognition as Is;
    let special = |name: Option<&str>| {
        matches!(
            recognise_catalogue(name, ecosystem),
            Is::Extras { .. } | Is::NeedsReview { .. }
        )
    };
    if !special(header_name) {
        return false;
    }
    let name = header_name.unwrap_or_default().trim();
    if PSN_GAME_LISTS.contains(&name) {
        return false;
    }
    let (system, labels) = split_labels(name);
    let mut plain = system
        .split(" - ")
        .filter(|segment| !TOSEC_REGIONS.contains(&segment.trim()))
        .collect::<Vec<_>>()
        .join(" - ");
    for label in labels {
        if !matches!(label, "Decrypted" | "Encrypted") {
            plain.push_str(&format!(" ({label})"));
        }
    }
    special(Some(&plain))
}

/// Games as Sony sells them: the only list of Vita games there is, and of the
/// PlayStation 3 games that never were on a disc.
const PSN_GAME_LISTS: &[&str] = &[
    "Sony - PlayStation 3 (PSN) (Content)",
    "Sony - PlayStation Vita (PSN) (Content)",
];

/// The lists of games Sony sold as packages (`.pkg`), by the exact name of
/// their header, and the system each game was made for.
const PLAYSTATION_PACKAGE_LISTS: &[(&str, &str)] = &[
    ("Sony - PlayStation 3 (PSN) (Content)", "PS3"),
    (
        "Sony - PlayStation Vita (PSN) (Content)",
        "PlayStation Vita",
    ),
    ("Sony - PlayStation Portable (PSN) (Encrypted)", "PSP"),
    (
        "Sony - PlayStation Portable (PSN) (Minis) (Encrypted)",
        "PSP",
    ),
    ("Sony - PlayStation (PS one Classics) (PSN)", "PSX"),
    ("Unofficial - Sony - PlayStation 4 (PSN)", "PS4"),
];

/// The system the games of a list of PlayStation packages were made for;
/// `None` for any other list. A package is often kept under another
/// PlayStation than that (a Classic in a PlayStation 3 folder), so this says
/// nothing about the system it is played on. `name` is the list's own, or the
/// name an installed pack shows for it.
pub fn playstation_package_list(name: &str) -> Option<&'static str> {
    let name = name.trim();
    let name = name.strip_prefix("No-Intro: ").unwrap_or(name);
    PLAYSTATION_PACKAGE_LISTS
        .iter()
        .find(|(list, _)| *list == name)
        .map(|(_, made_for)| *made_for)
}

/// The system a game kept under `platform` was made for, when the lists that
/// name it are lists of packages made for one other PlayStation. `None`: made
/// for `platform` itself, or not known.
pub fn package_made_for<'a>(
    platform: Option<&str>,
    lists: impl IntoIterator<Item = &'a str>,
) -> Option<&'static str> {
    let platform = platform.filter(|platform| is_playstation(platform))?;
    let made_for = lists.into_iter().find_map(playstation_package_list)?;
    (!same_platform(made_for, platform)).then_some(made_for)
}

/// Whether a package kept under `platform` may be one of any PlayStation.
pub fn is_playstation(platform: &str) -> bool {
    ["PSX", "PS2", "PS3", "PS4", "PSP", "PlayStation Vita"]
        .iter()
        .any(|system| same_platform(system, platform))
}

/// Whether `path` is named as a PlayStation package.
pub fn is_package(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("pkg"))
}

/// How TOSEC splits the games of one system by region.
const TOSEC_REGIONS: &[&str] = &["US", "PAL", "JP", "EU", "NTSC"];

/// `name` is `prefix`, or `prefix` followed by a label or another segment.
/// A prefix ending in a separator matches anything after it.
fn starts_with_name(name: &str, prefix: &str) -> bool {
    if prefix.ends_with(' ') {
        return name.starts_with(prefix);
    }
    name == prefix
        || name
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with(" (") || rest.starts_with(" - "))
}

/// `System - Category[ - [Media]...]`, the TOSEC convention. Only used when a
/// TOSEC category word is present, so No-Intro names never take this path.
fn recognise_tosec(name: &str) -> Option<CatalogueRecognition> {
    if let Some(not_games) = tosec_not_games(name) {
        return Some(not_games);
    }
    match recognise_tosec_category(name) {
        None | Some(CatalogueRecognition::NotRecognised { .. }) => {}
        found => return found,
    }
    tosec_part(name).or_else(|| recognise_tosec_category(name))
}

fn recognise_tosec_category(name: &str) -> Option<CatalogueRecognition> {
    let classification = classify_tosec_catalogue_name(name);
    if classification.category == TosecFriendlyCategory::EverythingElse || !classification.confident
    {
        return None;
    }
    // "Nintendo Game Boy - Homebrew - Games": the system is named, and the
    // list holds only a part of its games.
    let (system, homebrew) = match classification.system.strip_suffix(" - Homebrew") {
        Some(system) => (system, true),
        None => (classification.system.as_str(), false),
    };
    let platform = match tosec_system_platform(system) {
        Ok(platform) => platform,
        Err(other) => return Some(other),
    };
    let what: Option<String> = match classification.category {
        TosecFriendlyCategory::Games => {
            // Anything after "Games" other than media tags in brackets
            // ("Games - [ADF]"), how the release is split into files, or one
            // reviewed genre heading is a different collection.
            let segments: Vec<&str> = name.split(" - ").map(str::trim).collect();
            let after: &[&str] = segments
                .iter()
                .rposition(|segment| matches!(*segment, "Games" | "Game"))
                .map_or(&[], |index| &segments[index + 1..]);
            let mut extras = after.iter().filter(|segment| {
                !(segment.starts_with('[') && segment.ends_with(']'))
                    && !TOSEC_FILE_SPLITS.contains(segment)
            });
            let extra = match (extras.next(), extras.next()) {
                (Some(heading), None)
                    if TOSEC_GAME_GENRES.contains(heading)
                        || TOSEC_GAME_REGIONS.contains(heading) =>
                {
                    None
                }
                (first, _) => first,
            };
            match (classification.qualifier.as_deref(), extra) {
                (Some(_), _) => Some("compilations".to_string()),
                (None, Some(extra)) => Some(format!("\u{201c}{extra}\u{201d}")),
                (None, None) if homebrew => Some("homebrew games".to_string()),
                (None, None) => None,
            }
        }
        TosecFriendlyCategory::ManualsCoversPrintedMedia => {
            return Some(CatalogueRecognition::NotGames {
                what: "manuals and printed media",
            });
        }
        TosecFriendlyCategory::MusicAudio => {
            return Some(CatalogueRecognition::NotGames { what: "music" });
        }
        TosecFriendlyCategory::DemosScene => Some("demos".to_string()),
        TosecFriendlyCategory::EducationalProductivity => {
            Some("applications and educational software".to_string())
        }
        TosecFriendlyCategory::FirmwareSystemSoftware => {
            Some("firmware and system software".to_string())
        }
        TosecFriendlyCategory::PreservationVerificationData => {
            Some("preservation data".to_string())
        }
        TosecFriendlyCategory::EverythingElse => return None,
    };
    Some(match what {
        None => CatalogueRecognition::Games { platform },
        Some(what) => CatalogueRecognition::Extras { platform, what },
    })
}

/// The system a TOSEC name leads with, when it is known for certain, and the
/// words after it that say what the list holds (not the media in brackets).
fn tosec_system_and_kinds(name: &str) -> Option<(&'static str, Vec<&str>)> {
    let name = name.split(" (TOSEC").next().unwrap_or(name);
    let mut segments = name.split(" - ").map(str::trim);
    let platform = tosec_system_platform(segments.next()?).ok()?;
    Some((
        platform,
        segments
            .filter(|segment| !segment.starts_with('['))
            .collect(),
    ))
}

/// A list without programs to play, whatever its other words: "CD - Manuals"
/// and "Manuals - Games" are both paper.
fn tosec_not_games(name: &str) -> Option<CatalogueRecognition> {
    let (_, kinds) = tosec_system_and_kinds(name)?;
    let (_, what) = TOSEC_NOT_GAMES
        .iter()
        .find(|(words, _)| kinds.iter().any(|kind| words.contains(kind)))?;
    Some(CatalogueRecognition::NotGames { what })
}

/// The kinds of list the category words do not cover ("Commodore Amiga -
/// Coverdisks - [ADF]", "IBM PC Compatibles - CD - Games").
fn tosec_part(name: &str) -> Option<CatalogueRecognition> {
    let (platform, kinds) = tosec_system_and_kinds(name)?;
    let kind = kinds.iter().find(|kind| TOSEC_PARTS.contains(*kind))?;
    Some(CatalogueRecognition::Extras {
        platform,
        what: format!("\u{201c}{kind}\u{201d}"),
    })
}

/// The words TOSEC uses for lists that hold programs of a system, games among
/// them, but not its ordinary game list. Reviewed by hand against the names
/// of the 2025-03-13 and 2025-12 releases; exact words only. "CD" and "DVD"
/// stand here because TOSEC puts a computer's discs beside its game lists.
/// "Various Unverified Dumps" is left out on purpose.
const TOSEC_PARTS: &[&str] = &[
    "Bonus Discs",
    "CD",
    "Collections",
    "Command Modules",
    "Compilations",
    "Coverdiscs",
    "Coverdisks",
    "Covertapes",
    "DVD",
    "Diskmags",
    "Entertainment",
    "Expansion Carts",
    "Kickstart-Disks",
    "Miscellaneous",
    "Multimedia",
    "Operating Systems",
    "Packmags",
    "Public Domain",
    "Samplers",
    "Unknown",
    "Various",
];

/// The words TOSEC uses for lists without programs to play.
const TOSEC_NOT_GAMES: &[(&[&str], &str)] = &[
    (
        &[
            "Artwork",
            "Books",
            "Catalogs",
            "Commercials",
            "Docs",
            "Documentation",
            "Magazines",
            "Manuals",
            "Newsletters",
            "Online Magazines",
            "Overlays",
        ],
        "manuals and printed media",
    ),
    (&["Music"], "music"),
    (&["TV Series", "Video", "Videos"], "video"),
    (
        &["Animations", "Cracktros", "Graphics"],
        "pictures and intros",
    ),
    (&["Drivers", "Patches", "Pokes", "Sources"], "program parts"),
];

/// Whether a list, by its own name, holds a part of its system's programs as
/// TOSEC divides them (cover disks, collections, demos, applications ...) and
/// not its ordinary games. Such a list names a game only where no game list
/// of the system does ([`super::release_names::naming_rank`]).
pub fn lists_part_of_a_system(list: &str) -> bool {
    let plain = list.split(" (TOSEC").next().unwrap_or(list);
    plain.split(" - ").skip(1).any(|segment| {
        let segment = segment.trim();
        TOSEC_PARTS.contains(&segment) || TOSEC_PART_CATEGORIES.contains(&segment)
    })
}

/// The category words of [`recognise_tosec_category`] that make a part.
const TOSEC_PART_CATEGORIES: &[&str] = &["Applications", "Demos", "Educational", "Firmware"];

/// Genre headings TOSEC uses to split one system's ordinary game list
/// ("Commodore C64 - Games - Sports - [D64]"). Reviewed by hand against the
/// 2025-03-13 release: each still holds ordinary, released games for exactly
/// the system the name leads with, so the list is as safe as an unsplit one.
/// Exact text only. Headings for other kinds of collection (compilations,
/// save disks, public domain, fan-made level series such as "Boulder Dash",
/// add-ons and patches, CP/M software) are deliberately absent and stay
/// extras that only a person may choose.
const TOSEC_GAME_GENRES: &[&str] = &[
    "Adventure",
    "Arcade",
    "Board",
    "Cards",
    "Gambling",
    "Misc",
    "Racing",
    "Shoot'em Up",
    "Simulation",
    "Sports",
    "Strategy",
];

/// Region headings TOSEC uses to split one disc system's ordinary game list
/// ("Sony PlayStation 2 - Games - PAL - [ISO]"). Each still holds ordinary,
/// released games for exactly the system the name leads with.
const TOSEC_GAME_REGIONS: &[&str] = &["JP", "PAL", "US", "NTSC"];

/// How TOSEC splits one release into files ("Games - [PRG] - Singlepart").
/// Says nothing about what the list holds.
const TOSEC_FILE_SPLITS: &[&str] = &["Singlepart", "Multipart"];

/// The platform of a TOSEC system name such as `Sega Mark III & Master System`.
pub(super) fn tosec_system_platform(system: &str) -> Result<&'static str, CatalogueRecognition> {
    if let PlatformForTosecSystem::Platform(platform) = platform_for_tosec_system(system) {
        return Ok(platform);
    }
    if let Some((_, platform)) = REVIEWED_TOSEC_SYSTEMS
        .iter()
        .find(|(exact, _)| *exact == system)
    {
        return Ok(platform);
    }
    let mut candidates = Vec::new();
    if collect(&mut candidates, system) {
        return decide(candidates, system);
    }
    let mut unknown = false;
    for part in split_names(system) {
        let known = collect(&mut candidates, part)
            | strip_maker(part).is_some_and(|rest| collect(&mut candidates, rest));
        unknown |= !known;
    }
    match decide(candidates, system) {
        // A part naming no system could narrow what the catalogue holds, so
        // it is never dropped to leave an ordinary list.
        Ok(platform) if unknown => Err(CatalogueRecognition::Extras {
            platform,
            what: format!("\u{201c}{system}\u{201d}"),
        }),
        other => other,
    }
}

/// TOSEC names lead with the maker ("Nintendo Game Boy"). Only these exact
/// maker words are removed, once, and only to retry an exact alias match.
const TOSEC_MAKERS: &[&str] = &[
    "Nintendo ",
    "Sega ",
    "Atari ",
    "Bandai ",
    "SNK ",
    "Sinclair ",
    "Commodore ",
    "Acorn ",
    "Amstrad ",
    "NEC ",
    "Sony ",
    "Coleco ",
    "Mattel ",
    "Philips ",
];

fn strip_maker(part: &str) -> Option<&str> {
    TOSEC_MAKERS
        .iter()
        .find_map(|maker| part.strip_prefix(maker))
        .filter(|rest| !rest.is_empty())
}

/// `[Non-Redump - |Unofficial - ]Maker - System[ - Other name][ (label)...]`.
fn recognise_no_intro_style(name: &str) -> CatalogueRecognition {
    let Some(rest) = name.strip_prefix("Non-Redump - ") else {
        return recognise_listed(name);
    };
    // Non-Redump discs are recognised by the same exact rules, but are never
    // an ordinary game list: only a person may choose such a catalogue.
    match recognise_listed(rest) {
        CatalogueRecognition::Games { platform } => CatalogueRecognition::NeedsReview {
            platform,
            why: NON_REDUMP.to_string(),
        },
        CatalogueRecognition::Extras { platform, what } => CatalogueRecognition::NeedsReview {
            platform,
            why: format!("{NON_REDUMP} ({what})"),
        },
        other => other,
    }
}

const NON_REDUMP: &str = "collected outside Redump";

/// `[Unofficial - ]Maker - System[ - Other name][ (label)...]`.
fn recognise_listed(name: &str) -> CatalogueRecognition {
    let mut extras: Vec<String> = Vec::new();
    let mut rest = name;
    if let Some(stripped) = rest.strip_prefix("Unofficial - ") {
        rest = stripped;
        extras.push("unofficial dumps".to_string());
    }
    let (system, labels) = split_labels(rest);
    // No-Intro publishes the ordinary Nintendo DS game list as two sets that
    // differ only in how the cartridge image is stored: "(Decrypted)" and
    // "(Encrypted)". For this one system they name the ordinary list. DSi,
    // Download Play and every other system keep these labels as extras.
    let ds_dump_form = system == "Nintendo - Nintendo DS";
    for label in &labels {
        if FORMAT_LABELS.contains(label)
            || (ds_dump_form && matches!(*label, "Decrypted" | "Encrypted"))
        {
            continue;
        }
        let plain = EXTRA_LABELS
            .iter()
            .find(|(names, _)| names.contains(label))
            .map(|(_, plain)| (*plain).to_string())
            .unwrap_or_else(|| format!("\u{201c}{label}\u{201d}"));
        if !extras.contains(&plain) {
            extras.push(plain);
        }
    }
    let mut segments: Vec<&str> = system.split(" - ").map(str::trim).collect();
    if let Some(last) = segments.last()
        && let Some((_, plain)) = EXTRA_SEGMENTS.iter().find(|(segment, _)| segment == last)
        && segments.len() > 1
    {
        segments.pop();
        extras.push((*plain).to_string());
    }
    let system = segments.join(" - ");
    if let Some((_, platform, what)) = ADD_ON_SYSTEMS.iter().find(|(name, ..)| *name == system) {
        extras.insert(0, (*what).to_string());
        return CatalogueRecognition::Extras {
            platform,
            what: extras.join(", "),
        };
    }
    let platform = match no_intro_system_platform(&system) {
        Ok((platform, unknown)) => {
            // A part of the name that names no system is never ignored: the
            // catalogue may be a subset (for example "- Digital"), so it is
            // treated as extras rather than as the ordinary game list.
            for segment in unknown {
                let plain = format!("\u{201c}{segment}\u{201d}");
                if !extras.contains(&plain) {
                    extras.push(plain);
                }
            }
            platform
        }
        Err(other) => return other,
    };
    if extras.is_empty() {
        CatalogueRecognition::Games { platform }
    } else {
        CatalogueRecognition::Extras {
            platform,
            what: extras.join(", "),
        }
    }
}

/// Splits trailing `(label)` groups off a name, keeping their order.
fn split_labels(name: &str) -> (&str, Vec<&str>) {
    let mut labels = Vec::new();
    let mut rest = name.trim_end();
    while rest.ends_with(')') {
        let Some(open) = rest.rfind(" (") else { break };
        labels.push(&rest[open + 2..rest.len() - 1]);
        rest = rest[..open].trim_end();
    }
    labels.reverse();
    (rest, labels)
}

fn no_intro_system_platform(
    system: &str,
) -> Result<(&'static str, Vec<String>), CatalogueRecognition> {
    if let Some((_, platforms)) = REVIEWED_SYSTEM_NAMES
        .iter()
        .find(|(exact, _)| *exact == system)
    {
        return decide(platforms.to_vec(), system).map(|platform| (platform, Vec::new()));
    }
    let mut candidates = Vec::new();
    let mut segments = system.split(" - ");
    let maker = segments.next().unwrap_or_default();
    let names: Vec<&str> = segments.collect();
    // The whole name spelled as one alias needs nothing else checked.
    let mut whole = collect(&mut candidates, system);
    let mut unknown = Vec::new();
    if !names.is_empty() {
        // A leading word that is not a reviewed maker (for example "Hacks"
        // or "Homebrew") may describe a subset, so it is never ignored.
        let maker_known = is_known_maker(maker);
        if !maker_known && !whole {
            unknown.push(maker.to_string());
        }
        // Everything after the maker spelled as one alias (for example
        // "Sega - Master System - Mark III").
        let rest = collect(&mut candidates, &names.join(" - "));
        whole |= rest && maker_known;
    }
    for segment in names {
        for part in split_names(segment) {
            let known = collect(&mut candidates, part)
                | collect(&mut candidates, &format!("{maker} {part}"))
                | is_known_maker(part);
            if !known && !whole {
                unknown.push(part.to_string());
            }
        }
    }
    decide(candidates, system).map(|platform| (platform, unknown))
}

/// The machine a hand-reviewed TOSEC system name names, if it is one of
/// [`REVIEWED_TOSEC_SYSTEMS`]. The save guard reads headers with this table
/// too, so admission and save never disagree about these names.
pub(crate) fn reviewed_tosec_system(system: &str) -> Option<&'static str> {
    REVIEWED_TOSEC_SYSTEMS
        .iter()
        .find(|(exact, _)| *exact == system)
        .map(|(_, platform)| *platform)
}

/// The TOSEC system that extends the MSX2. Dropping its last word would read
/// it as the plain MSX, and a person's choice of MSX2 would be refused as a
/// contradiction. The person says which system such a catalogue is for.
pub(crate) fn is_extended_msx(system: &str) -> bool {
    system == "MSX MSX2+"
}

/// TOSEC system names the alias registry does not spell, reviewed by hand:
/// each names one machine, or one family EmuWiz keeps as one system. Left out
/// on purpose, because they name a different or an extended machine: MSX2+,
/// Oric Telestrat, Dragon Alpha and Beta, Famicom Disk System, DSi,
/// Falcon030, C64DTV and C65.
const REVIEWED_TOSEC_SYSTEMS: &[(&str, &str)] = &[
    ("Nintendo Famicom & Entertainment System", "NES"),
    ("Atari 2600 & VCS", "Atari2600"),
    ("MSX MSX", "MSX"),
    ("MSX MSX2", "MSX2"),
    ("MSX TurboR", "MSX turboR"),
    (
        "Nintendo Super Famicom & Super Entertainment System",
        "SNES",
    ),
    ("Tangerine Oric-1 & Oric Atmos", "Oric"),
    ("Enterprise 64 & 128", "Enterprise"),
    ("Thomson MO5", "Thomson MO"),
    ("Thomson MO6", "Thomson MO"),
    ("Thomson TO7", "Thomson TO"),
    ("Thomson TO8, TO8D, TO9, TO9+", "Thomson TO"),
    (
        "Tandy Radio Shack TRS-80 Color Computer",
        "Dragon / Tandy CoCo",
    ),
    ("3DO 3DO Interactive Multiplayer", "3DO"),
    ("Fairchild VES & Channel F", "Channel F"),
    ("NEC PC-Engine CD & TurboGrafx-16 CD", "PC Engine CD"),
    ("Sanyo MBC-550 & 555", "Sanyo MBC-550"),
    // The names SG-1000 and SC-3000 stand for.
    ("Sega Game 1000", "SG-1000"),
    ("Sega Computer 3000", "SC-3000"),
    ("Apple II - Hard Disks", "Apple II"),
    ("Apple IIGS - Hard Disks", "Apple IIGS"),
];

/// Reviewed makers that lead a No-Intro / Redump style name. Any other
/// leading word is treated as a qualifier, not skipped.
const NO_INTRO_MAKERS: &[&str] = &[
    "Acorn",
    "Amstrad",
    "APF",
    "Apple",
    "Atari",
    "Bally",
    "Bandai",
    "Benesse",
    "Bit Corporation",
    "Casio",
    "Coleco",
    "Commodore",
    "Emerson",
    "Entex",
    "Epoch",
    "Fairchild",
    "Fujitsu",
    "Funtech",
    "GamePark",
    "GCE",
    "Hartung",
    "IBM",
    "Interton",
    "iQue",
    "Konami",
    "LeapFrog",
    "Magnavox",
    "Mattel",
    "Microsoft",
    "Mobile",
    "NEC",
    "Nichibutsu",
    "Nintendo",
    "Nokia",
    "Ouya",
    "Panasonic",
    "Philips",
    "Pioneer",
    "RCA",
    "Sanyo",
    "Sega",
    "Seta",
    "Sharp",
    "Sinclair",
    "SNK",
    "Sony",
    "Tandy",
    "Tangerine",
    "TeleNova",
    "Texas Instruments",
    "Thomson",
    "Tiger",
    "Tomy",
    "Toshiba",
    "VM Labs",
    "VTech",
    "Watara",
    "Welback",
    "Yamaha",
    "ZAPiT Games",
    "Zeebo",
];

fn is_known_maker(word: &str) -> bool {
    NO_INTRO_MAKERS.contains(&word.trim())
}

/// Splits `A + B`, `A & B` and `A / B` into separate names.
fn split_names(text: &str) -> Vec<&str> {
    let mut parts = vec![text];
    for separator in [" + ", " & ", " / "] {
        parts = parts
            .into_iter()
            .flat_map(|part| part.split(separator))
            .collect();
    }
    parts
        .into_iter()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect()
}

/// Adds the system `text` names exactly, if any; true when it names one.
fn collect(candidates: &mut Vec<&'static str>, text: &str) -> bool {
    let Some(platform) = crate::canonical_platform_for_alias(text.trim()) else {
        return false;
    };
    if !candidates.contains(&platform) {
        candidates.push(platform);
    }
    true
}

/// One system (after folding equivalents), several, or none.
fn decide(candidates: Vec<&'static str>, name: &str) -> Result<&'static str, CatalogueRecognition> {
    let mut distinct: Vec<&'static str> = Vec::new();
    for candidate in candidates {
        if !distinct.iter().any(|seen| same_platform(seen, candidate)) {
            distinct.push(candidate);
        }
    }
    match distinct.as_slice() {
        [] => Err(CatalogueRecognition::NotRecognised {
            name: name.to_string(),
        }),
        [one] => Ok(one),
        _ => {
            distinct.sort_unstable();
            Err(CatalogueRecognition::Ambiguous {
                platforms: distinct,
            })
        }
    }
}

#[cfg(test)]
#[path = "catalogue_recognition/tests.rs"]
mod tests;

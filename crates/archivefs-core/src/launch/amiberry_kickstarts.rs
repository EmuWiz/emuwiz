//! The Kickstart files Amiberry starts WHDLoad games with.
//!
//! Its WHDLoad start needs a Kickstart for the Amiga 1200; a game may name one
//! more. Amiberry knows a Kickstart by its content, whatever it is called, and
//! no setting names one. It keeps a list of those it has found, in
//! `amiberry.ini`, and looks through its ROM folder again only when it has no
//! list or the player presses "Rescan ROMs". (Read from Amiberry 8.5.0's own
//! source: `read_rom_list`, `configure_rom`, `symlink_roms`, `bip_a1200`.)
//!
//! From 8.3.0 on, `-s kickstart_rom_file=<file>` before `--autoload` adds a
//! file to that list for the one start, without writing it down anywhere (read
//! in `main.cpp` of 8.3.0, 8.4.0, 8.4.1, 8.4.2, 8.5.0 and 8.6.0). So a
//! Kickstart the player already has in the BIOS folder is handed over that
//! way. Files are read only, and count by checksum, never by name. Their paths
//! are given to Amiberry and to nothing else: no sentence, preview or log.
//! Amiberry itself then makes a link to each Kickstart in its WHDBoot folder,
//! as it does at every WHDLoad start.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use crate::dat::archive::lha_header::Crc16;
use crate::identity_source::whdload::ParsedWHDLoadSlave;

/// The first version that takes a Kickstart for one start.
const HANDED_OVER_SINCE: (u32, u32, u32) = (8, 3, 0);
/// The argument's value begins this way; `process_log` leaves it out.
pub(super) const ROM_ARGUMENT: &str = "kickstart_rom_file=";

/// A Kickstart Amiberry links for WHDLoad under this name, with the number in
/// its list and its CRC32.
struct Known {
    name: &'static str,
    id: u16,
    crc32: u32,
    role: &'static str,
}

const KNOWN: [Known; 7] = [
    known("kick33180.A500", 5, 0xa6ce_1636, "Kickstart 1.2 (A500)"),
    known("kick34005.A500", 6, 0xc4f0_f55f, "Kickstart 1.3 (A500)"),
    known("kick37175.A500", 7, 0xc3bd_b240, "Kickstart 2.04 (A500)"),
    known("kick39106.A1200", 11, 0x6c9b_07d2, "Kickstart 3.0 (A1200)"),
    known("kick40063.A600", 14, 0xfc24_ae0d, "Kickstart 3.1 (A600)"),
    known("kick40068.A1200", 15, 0x1483_a091, "Kickstart 3.1 (A1200)"),
    known("kick40068.A4000", 16, 0xd6ba_e334, "Kickstart 3.1 (A4000)"),
];
const fn known(name: &'static str, id: u16, crc32: u32, role: &'static str) -> Known {
    Known {
        name,
        id,
        crc32,
        role,
    }
}

/// Any of these in its list gives Amiberry its Amiga 1200, first one first.
const A1200_IDS: [u16; 7] = [11, 15, 276, 281, 286, 291, 304];
/// The same ones by checksum, as EmuWiz looks for them: Kickstart 3.1, else
/// 3.0, else a newer one.
const A1200_WANTED: [u32; 7] = [
    0x1483_a091,
    0x6c9b_07d2,
    NEWER_A1200[0].1,
    NEWER_A1200[1].1,
    NEWER_A1200[2].1,
    NEWER_A1200[3].1,
    NEWER_A1200[4].1,
];
/// 3.1.4 (two makes), 3.2, 3.2.1 and 3.2.2: number in the list and CRC32.
const NEWER_A1200: [(u16, u32); 5] = [
    (276, 0xf17f_a97f),
    (281, 0xb875_06a7),
    (286, 0xbd1f_f75e),
    (291, 0x2b65_3371),
    (304, 0x5c40_328a),
];
/// Whether an older version than this knows them was not read.
const NEWER_A1200_SINCE: (u32, u32, u32) = (7, 0, 0);
/// With one of these Amiberry may choose an Amiga 600 instead.
const A600_IDS: [u16; 2] = [9, 10];
const A1200_NAME: &str = "the Kickstart 3.1 for the Amiga 1200 (kick40068.A1200)";

const SIZES: [u64; 2] = [256 * 1024, 512 * 1024];
/// An encrypted Kickstart begins with this and is that much longer.
const ENCRYPTED: &[u8; 11] = b"AMIROMTYPE1";
const MAX_LIST_BYTES: u64 = 1024 * 1024;
const MAX_DEPTH: usize = 6;
const MAX_ENTRIES: usize = 20_000;
const MAX_ROMS: usize = 512;

/// Where the player's own Kickstart files may be.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KickstartPlaces {
    /// The BIOS folder picked on the Firmware page.
    pub remembered: Option<PathBuf>,
    /// RetroArch's system folders, looked in only when none was picked.
    pub fallback: Vec<PathBuf>,
    /// Why the picked folder is not known although there may be one.
    pub problem: Option<String>,
}

impl KickstartPlaces {
    /// Reads EmuWiz's own setting, and RetroArch's when there is none, once it
    /// is called: on the thread that may wait for a drive.
    pub fn reader() -> impl FnOnce() -> Self + Send + 'static {
        // A test's own choice belongs to the thread of that test.
        #[cfg(any(test, feature = "test-support"))]
        let picked = crate::bios_folder::remembered();
        move || {
            #[cfg(not(any(test, feature = "test-support")))]
            let picked = crate::bios_folder::remembered();
            Self::from_choice(picked)
        }
    }

    fn from_choice(picked: Result<Option<PathBuf>, String>) -> Self {
        let places = Self::from_picked(picked);
        // Kickstarts EmuWiz made from the person's own ZIPs: looked in last.
        #[cfg(all(unix, not(any(test, feature = "test-support"))))]
        let places = {
            let mut places = places;
            if let Some(folder) = crate::amiga_system_rom::managed_folder() {
                places.fallback.push(folder);
            }
            places
        };
        places
    }

    fn from_picked(picked: Result<Option<PathBuf>, String>) -> Self {
        match picked {
            Ok(Some(folder)) => Self {
                remembered: Some(folder),
                ..Self::default()
            },
            Ok(None) => Self {
                fallback: fallback(),
                ..Self::default()
            },
            Err(problem) => Self {
                problem: Some(problem),
                ..Self::default()
            },
        }
    }
}

#[cfg(all(unix, not(any(test, feature = "test-support"))))]
fn fallback() -> Vec<PathBuf> {
    super::amiga_caps_plugin::retroarch_system_folders()
}
// Tests never look at the player's own RetroArch.
#[cfg(not(all(unix, not(any(test, feature = "test-support")))))]
fn fallback() -> Vec<PathBuf> {
    Vec::new()
}

/// A Kickstart to hand to Amiberry, with the checksum it was found by.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct HandedOver {
    path: PathBuf,
    crc32: u32,
}

/// What was found out about the Kickstarts of one start.
#[derive(Default)]
pub(super) struct Kickstarts {
    pub hand_over: Vec<HandedOver>,
    /// Whole sentences.
    pub missing: Vec<String>,
    /// The same, about Kickstarts the game only probably needs.
    pub probably: Vec<String>,
    /// The reason, for "Not checked: ...".
    pub unknown: Option<String>,
}

pub(super) struct Start<'a> {
    pub settings: &'a Path,
    pub roms: Option<&'a Path>,
    pub whdboot: &'a Path,
    pub executable: Option<&'a Path>,
    pub slave: &'a ParsedWHDLoadSlave,
    pub places: &'a KickstartPlaces,
    /// The name of the settings file Amiberry has for this one game.
    pub own_settings: Option<String>,
}

/// One Kickstart this start needs.
struct Need {
    name: String,
    ids: Vec<u16>,
    crc32: Vec<u32>,
    /// What the game's own start-up file asks for.
    size_and_crc16: Option<(u64, u16)>,
    /// Only a hint says that it is needed: never a reason to refuse Play.
    probably: bool,
}

impl Kickstarts {
    fn say(&mut self, probably: bool, sentence: String) {
        if probably {
            self.probably.push(sentence);
        } else {
            self.missing.push(sentence);
        }
    }
}

impl Need {
    fn is(&self, rom: &Rom) -> bool {
        self.crc32.contains(&rom.crc32)
            && self
                .size_and_crc16
                .is_none_or(|(size, crc16)| rom.size == size && rom.crc16 == crc16)
    }
}

/// The arguments that hand these files to Amiberry. They belong before
/// `--autoload`: a later one would replace the Amiga's own Kickstart.
pub(super) fn arguments(files: &[HandedOver]) -> Vec<OsString> {
    files
        .iter()
        .flat_map(|file| {
            let mut value = OsString::from(ROM_ARGUMENT);
            value.push(&file.path);
            [OsString::from("-s"), value]
        })
        .collect()
}

pub(super) fn look(start: &Start<'_>) -> Kickstarts {
    let mut out = Kickstarts::default();
    let mut needs = vec![Need {
        name: A1200_NAME.into(),
        ids: A1200_IDS.to_vec(),
        crc32: A1200_WANTED.to_vec(),
        size_and_crc16: None,
        probably: false,
    }];
    if let Some(file) = &start.own_settings {
        // Amiberry takes that file's Kickstart, whichever it is.
        needs.clear();
        out.unknown = Some(format!(
            "Amiberry has its own settings for this game ({file}), and they name the Kickstart it \
             starts with"
        ));
    }
    let version = start.executable.and_then(version_of);
    // Only a version that knows a newer Kickstart takes it from its folder.
    let may_not_know = |file: &HandedOver| {
        NEWER_A1200.iter().any(|(_, crc32)| *crc32 == file.crc32)
            && version.is_none_or(|version| version < NEWER_A1200_SINCE)
    };
    let newer = "the Kickstart in Amiberry's ROM folder is newer than this Amiberry may know";
    if let (Some(name), Some(size), Some(crc16)) = (
        start.slave.kick_name.as_deref().map(str::trim),
        start.slave.kick_size,
        start.slave.kick_crc,
    ) && !name.is_empty()
    {
        let wanted = (u64::from(size), crc16);
        let known = KNOWN
            .iter()
            .find(|known| known.name.eq_ignore_ascii_case(name));
        let right = |rom: &Rom| (rom.size, rom.crc16) == wanted;
        match beside_whdload(start.whdboot, name, right) {
            Beside::Right => {}
            Beside::Wrong(place) => out.missing.push(in_the_way(name, &place)),
            Beside::Unknown(why) => out.unknown = out.unknown.take().or(Some(why)),
            Beside::Absent => match known {
                Some(known) => needs.push(Need {
                    name: format!("{}, which this game needs", known.name),
                    ids: vec![known.id],
                    crc32: vec![known.crc32],
                    size_and_crc16: Some(wanted),
                    probably: false,
                }),
                None => {
                    out.unknown = out
                        .unknown
                        .take()
                        .or(Some(format!("Amiberry does not hand {name} on by itself")));
                }
            },
        }
    }
    for name in &start.slave.kick_hints {
        let Some(known) = KNOWN.iter().find(|known| known.name == *name) else {
            out.probably.push(format!(
                "This game probably needs {name}, which Amiberry does not hand on by itself."
            ));
            continue;
        };
        match beside_whdload(start.whdboot, name, |rom| rom.crc32 == known.crc32) {
            Beside::Right => {}
            Beside::Wrong(place) => out.probably.push(in_the_way(name, &place)),
            Beside::Unknown(why) => out.unknown = out.unknown.take().or(Some(why)),
            Beside::Absent => needs.push(Need {
                name: format!("{name}, which this game probably needs"),
                ids: vec![known.id],
                crc32: vec![known.crc32],
                size_and_crc16: None,
                probably: true,
            }),
        }
    }

    let mut open = Vec::new();
    let mut a600 = false;
    match read_list(start.settings, start.roms) {
        List::Known(list) => {
            a600 = A600_IDS.iter().any(|id| list.contains_key(id));
            for need in needs {
                match listed(&need, &list) {
                    Listed::There => {}
                    Listed::Unsure(why) => out.unknown = out.unknown.take().or(Some(why)),
                    Listed::Stale => out.say(
                        need.probably,
                        format!(
                            "Amiberry's own list has {}, but that file is gone or has changed. \
                             Open Paths in Amiberry and press \"Rescan ROMs\".",
                            need.name
                        ),
                    ),
                    Listed::No => open.push(need),
                }
            }
        }
        // No list yet: Amiberry looks through its ROM folder at this start.
        List::NotMade => {
            let own = in_rom_folder(start.roms, &needs);
            for (need, found) in needs.into_iter().zip(own.found) {
                match found {
                    Some(file) if may_not_know(&file) => {
                        out.unknown = out.unknown.take().or(Some(newer.into()));
                    }
                    Some(_) => {}
                    None => open.push(need),
                }
            }
        }
        List::Unreadable(why) => {
            // What is handed over does not depend on the list, but a stale
            // entry in it would be taken first, so nothing is certain.
            out.unknown = out.unknown.take().or(Some(why));
            return out;
        }
    }
    if open.is_empty() {
        return out;
    }

    let hands_over = version.is_some_and(|version| version >= HANDED_OVER_SINCE);
    let searched = hands_over.then(|| search_places(start.places, &open));
    let waiting = in_rom_folder(start.roms, &open);
    let mut absent: Vec<(bool, &str)> = Vec::new();
    for (index, need) in open.iter().enumerate() {
        // One in Amiberry's own folder that it has not listed goes the same way.
        let listed_late = waiting.found[index]
            .clone()
            .filter(|file| hands_over && can_be_an_argument(&file.path));
        if let Some(file) = searched
            .as_ref()
            .and_then(|it| it.found[index].clone())
            .or(listed_late)
        {
            // One file may be both the Amiga's own and the one the game names.
            if !out.hand_over.contains(&file) {
                out.hand_over.push(file);
            }
            continue;
        }
        if waiting.found[index].as_ref().is_some_and(may_not_know) {
            out.unknown = out.unknown.take().or(Some(newer.into()));
            continue;
        }
        if waiting.found[index].is_some() {
            out.say(
                need.probably,
                format!(
                    "Amiberry's ROM folder holds {}, but Amiberry has not listed it yet. Open \
                     Paths in Amiberry and press \"Rescan ROMs\".",
                    need.name
                ),
            );
            continue;
        }
        let unsure = searched
            .as_ref()
            .and_then(|it| it.unsure.clone())
            .or_else(|| waiting.unsure.clone());
        if let Some(why) = unsure {
            out.unknown = out
                .unknown
                .take()
                .or(Some(format!("{} was not found, and {why}", need.name)));
        } else if a600 && index == 0 && need.ids.len() > 1 {
            out.unknown = out.unknown.take().or(Some(format!(
                "Amiberry has no Kickstart for the Amiga 1200 and may start this game as an Amiga \
                 600, without {}",
                need.name
            )));
        } else {
            absent.push((need.probably, &need.name));
        }
    }
    // One sentence for all of them: what to do is the same.
    for probably in [false, true] {
        let names: Vec<&str> = absent
            .iter()
            .filter(|(it, _)| *it == probably)
            .map(|(_, name)| *name)
            .collect();
        if !names.is_empty() {
            out.say(probably, what_to_do(start, &names.join(" and "), version));
        }
    }
    out
}

fn in_the_way(name: &str, place: &Path) -> String {
    format!(
        "The file {name} in {} is not the Kickstart this game asks for, and Amiberry does not \
         replace it. Move it out of that folder.",
        place.display()
    )
}

/// The sentence for a Kickstart that was found nowhere.
fn what_to_do(start: &Start<'_>, name: &str, version: Option<(u32, u32, u32)>) -> String {
    let by_hand = match start.roms {
        Some(folder) => format!(
            "put your own copy into {}; any file name will do. Then open Paths in Amiberry and \
             press \"Rescan ROMs\".",
            folder.display()
        ),
        None => "put your own copy into Amiberry's ROM folder; any file name will do. Then open \
                 Paths in Amiberry and press \"Rescan ROMs\"."
            .into(),
    };
    match version {
        None => {
            return format!(
                "Amiberry does not have {name}. EmuWiz cannot tell which version of Amiberry this \
                 is, so it does not hand over yours: {by_hand}"
            );
        }
        Some(version) if version < HANDED_OVER_SINCE => {
            return format!(
                "Amiberry does not have {name}. EmuWiz can hand over yours from Amiberry 8.3.0 \
                 on. Update Amiberry, or {by_hand}"
            );
        }
        Some(_) => {}
    }
    let places = start.places;
    if let Some(problem) = &places.problem {
        return format!("Amiberry does not have {name}. {problem}");
    }
    match &places.remembered {
        // What to do comes first: the Library card has room for two lines, and
        // a folder's name can fill both.
        Some(folder) if !folder.is_dir() => format!(
            "Connect the drive with your BIOS folder. Amiberry does not have {name}, and {} is not \
             connected.",
            folder.display()
        ),
        Some(folder) => format!(
            "Put your own copy into your BIOS folder: {name}. Any file name will do. EmuWiz looked \
             in {} and in Amiberry.",
            folder.display()
        ),
        None => format!(
            "Pick your BIOS folder on the Firmware page, or {by_hand} Amiberry does not have {name}."
        ),
    }
}

/// `Amiberry-8.5.0-x86_64.AppImage` says its version; a program that does not
/// is of an unknown version. A link is followed to the file it names.
pub(super) fn version_of(executable: &Path) -> Option<(u32, u32, u32)> {
    let named = |path: &Path| {
        let name = path.file_name()?.to_str()?;
        let version = crate::emulator_inventory::version_from_file_name(name)?;
        let mut parts = version.split('.').map(|part| part.parse::<u32>().ok());
        Some((
            parts.next()??,
            parts.next()??,
            parts.next().unwrap_or(Some(0))?,
        ))
    };
    named(executable).or_else(|| named(&std::fs::canonicalize(executable).ok()?))
}

enum Beside {
    Right,
    /// Its content was read, or its size alone says so.
    Wrong(PathBuf),
    /// The reason, for "Not checked: ...".
    Unknown(String),
    Absent,
}

/// A file the player put beside WHDLoad's tables. A link there is Amiberry's
/// own and is made anew at each start.
fn beside_whdload(whdboot: &Path, name: &str, right: impl Fn(&Rom) -> bool) -> Beside {
    let folder = whdboot.join("save-data/Kickstarts");
    let entries = match std::fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Beside::Absent,
        Err(_) => {
            return Beside::Unknown(format!("{} could not be read", folder.display()));
        }
    };
    for entry in entries.take(4096).flatten() {
        let same = entry
            .file_name()
            .to_str()
            .is_some_and(|held| held.eq_ignore_ascii_case(name));
        if same && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            let path = entry.path();
            let unknown = |why: &str| {
                Beside::Unknown(format!("the file {name} in {} {why}", folder.display()))
            };
            return match rom_facts(&path) {
                Ok(Some(rom)) if right(&rom) => Beside::Right,
                Ok(Some(_)) => Beside::Wrong(folder),
                Ok(None) => match closed(&path) {
                    Some(why) => unknown(&format!("is {why}")),
                    None if std::fs::File::open(&path).is_ok() => Beside::Wrong(folder),
                    None => unknown("cannot be read"),
                },
                Err(_) => unknown("cannot be read"),
            };
        }
    }
    Beside::Absent
}

enum List {
    Known(BTreeMap<u16, PathBuf>),
    NotMade,
    Unreadable(String),
}

/// Amiberry's list: `ROM_015=<title> / "<path>"` below `[DetectedROMs]`.
fn read_list(settings: &Path, roms: Option<&Path>) -> List {
    let file = settings.with_file_name("amiberry.ini");
    let unreadable = |why: &str| {
        List::Unreadable(format!(
            "Amiberry's list of Kickstarts ({}) {why}",
            file.display()
        ))
    };
    let opened = match std::fs::File::open(&file) {
        Ok(opened) => opened,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return List::NotMade,
        Err(_) => return unreadable("could not be read"),
    };
    let mut bytes = Vec::new();
    match opened.take(MAX_LIST_BYTES + 1).read_to_end(&mut bytes) {
        Ok(_) if bytes.len() as u64 <= MAX_LIST_BYTES => {}
        _ => return unreadable("could not be read"),
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return unreadable("has a form EmuWiz does not know");
    };
    let mut inside = false;
    let mut made = false;
    let mut list = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        if let Some(section) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            inside = section.eq_ignore_ascii_case("DetectedROMs");
            made |= inside;
            continue;
        }
        if !inside || line.is_empty() || line.starts_with(';') {
            continue;
        }
        let entry = line.split_once('=').and_then(|(key, value)| {
            let number = key.trim().strip_prefix("ROM_")?;
            Some((number, value.trim()))
        });
        let Some((number, value)) = entry else {
            return unreadable("has a form EmuWiz does not know");
        };
        // `ROM_015_01_02` is half of a Kickstart; `:AROS` is built in.
        if number.len() != 3 || value.starts_with(':') {
            continue;
        }
        let path = value
            .split_once('"')
            .and_then(|(_, rest)| rest.split_once('"'))
            .map(|(path, _)| path);
        let (Ok(id), Some(path)) = (number.parse::<u16>(), path) else {
            return unreadable("has a form EmuWiz does not know");
        };
        let path = Path::new(path);
        let path = match (path.is_absolute(), roms) {
            (true, _) => path.to_path_buf(),
            (false, Some(roms)) => roms.join(path),
            (false, None) => return unreadable("has a form EmuWiz does not know"),
        };
        list.insert(id, path);
    }
    if made {
        List::Known(list)
    } else {
        List::NotMade
    }
}

enum Listed {
    There,
    No,
    Stale,
    Unsure(String),
}

fn listed(need: &Need, list: &BTreeMap<u16, PathBuf>) -> Listed {
    // Amiberry takes the first number it has, whatever became of the file.
    let Some((id, path)) = need.ids.iter().find_map(|id| Some((*id, list.get(id)?))) else {
        return Listed::No;
    };
    let expected = KNOWN
        .iter()
        .map(|known| (known.id, known.crc32))
        .chain(NEWER_A1200)
        .find(|(known, _)| *known == id);
    match rom_facts(path) {
        Ok(Some(rom)) => match expected {
            Some((_, crc32)) if rom.crc32 == crc32 => {
                if need.crc32.len() > 1 || need.is(&rom) {
                    Listed::There
                } else {
                    Listed::Unsure(format!("this game asks for another make of {}", need.name))
                }
            }
            None => Listed::There,
            Some(_) => Listed::Stale,
        },
        Ok(None) => match closed(path) {
            Some(why) => {
                Listed::Unsure(format!("the file Amiberry has for {} is {why}", need.name))
            }
            None => Listed::Stale,
        },
        Err(_) => Listed::Unsure(format!(
            "the file Amiberry has for {} cannot be read",
            need.name
        )),
    }
}

struct Search {
    found: Vec<Option<HandedOver>>,
    unsure: Option<String>,
}

fn in_rom_folder(roms: Option<&Path>, needs: &[Need]) -> Search {
    roms.map_or_else(
        || Search {
            found: vec![None; needs.len()],
            unsure: Some("Amiberry's settings do not say where its Kickstart files are".into()),
        },
        |folder| search(folder, needs, "Amiberry's ROM folder", true),
    )
}

fn search_places(places: &KickstartPlaces, needs: &[Need]) -> Search {
    let mut out = Search {
        found: vec![None; needs.len()],
        unsure: None,
    };
    let folders = places
        .remembered
        .iter()
        .map(|folder| (folder, "your BIOS folder"))
        .chain(
            places
                .fallback
                .iter()
                .map(|folder| (folder, "RetroArch's system folder")),
        );
    for (folder, name) in folders {
        let here = search(folder, needs, name, false);
        for (held, found) in out.found.iter_mut().zip(here.found) {
            if held.is_none() {
                *held = found.filter(|file| can_be_an_argument(&file.path));
            }
        }
        out.unsure = out.unsure.or(here.unsure);
        if out.found.iter().all(Option::is_some) {
            break;
        }
    }
    out
}

/// Amiberry reads the value as one line of settings text.
fn can_be_an_argument(file: &Path) -> bool {
    file.is_absolute()
        && file.to_str().is_some_and(|text| {
            text.len() < 900 && text == text.trim() && !text.chars().any(char::is_control)
        })
}

/// Looks for the wanted Kickstarts below `folder`, by content only.
///
/// `only_amiga`: every packed file in there may be a Kickstart, not only one
/// whose name says so.
fn search(folder: &Path, needs: &[Need], name: &str, only_amiga: bool) -> Search {
    let mut out = Search {
        found: vec![None; needs.len()],
        unsure: None,
    };
    let mut files = Vec::new();
    let mut seen = 0;
    collect(folder, 0, &mut seen, &mut files, &mut out.unsure, name);
    files.retain(|file| {
        let why = closed(file);
        if let Some(why) = why
            && (only_amiga || likely(file))
        {
            out.unsure = Some(format!("a file in {name} is {why}"));
        }
        why.is_none()
    });
    // The likely ones are only read first; the content decides.
    files.sort_by_cached_key(|file| (!likely(file), file.clone()));
    let mut preferred = vec![usize::MAX; needs.len()];
    for (read, file) in files.iter().enumerate() {
        if out
            .found
            .iter()
            .zip(&preferred)
            .all(|(found, rank)| found.is_some() && *rank == 0)
        {
            break;
        }
        if read >= MAX_ROMS {
            out.unsure = Some(format!("{name} holds too many files to read them all"));
            break;
        }
        match rom_facts(file) {
            Ok(Some(rom)) => {
                for (index, need) in needs.iter().enumerate() {
                    let rank = need.crc32.iter().position(|crc| *crc == rom.crc32);
                    if let Some(rank) = rank
                        && need.is(&rom)
                        && rank < preferred[index]
                    {
                        preferred[index] = rank;
                        out.found[index] = Some(HandedOver {
                            path: file.clone(),
                            crc32: rom.crc32,
                        });
                    }
                }
            }
            Ok(None) => {}
            Err(_) => out.unsure = Some(format!("a file in {name} could not be read")),
        }
    }
    out
}

/// The files that may be Kickstarts by their size, or cannot be judged. Links to folders are not
/// followed.
fn collect(
    folder: &Path,
    depth: usize,
    seen: &mut usize,
    files: &mut Vec<PathBuf>,
    unsure: &mut Option<String>,
    name: &str,
) {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if depth == 0 && error.kind() == std::io::ErrorKind::NotFound => return,
        Err(_) => {
            *unsure = Some(format!("a folder in {name} could not be read"));
            return;
        }
    };
    for entry in entries {
        *seen += 1;
        if *seen > MAX_ENTRIES {
            *unsure = Some(format!("{name} holds too many files to look at them all"));
            return;
        }
        let Ok(entry) = entry else {
            *unsure = Some(format!("a folder in {name} could not be read"));
            continue;
        };
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            if depth < MAX_DEPTH {
                collect(&path, depth + 1, seen, files, unsure, name);
            } else {
                *unsure = Some(format!("{name} has too many folders inside each other"));
            }
        } else if closed(&path).is_some()
            || std::fs::metadata(&path)
                .is_ok_and(|facts| facts.is_file() && SIZES.contains(&facts.len()))
        {
            files.push(path);
        }
    }
}

/// Checks once more, on the opened files and without anything remembered,
/// that these are still the Kickstarts they were found to be.
pub(super) fn still_the_same(files: &[HandedOver]) -> bool {
    files.iter().all(|file| {
        read_rom(&file.path).is_ok_and(|read| read.is_some_and(|(_, rom)| rom.crc32 == file.crc32))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Rom {
    size: u64,
    crc32: u32,
    crc16: u16,
}

/// Why a file that may hold a Kickstart cannot be judged by its content.
fn closed(path: &Path) -> Option<&'static str> {
    let packed = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["zip", "7z", "lha", "lzx", "rar", "gz", "adz", "roz"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        });
    if packed {
        return Some("packed");
    }
    let facts = std::fs::metadata(path).ok()?;
    if !facts.is_file() || !SIZES.contains(&facts.len().saturating_sub(ENCRYPTED.len() as u64)) {
        return None;
    }
    let mut start = [0u8; ENCRYPTED.len()];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok_and(|()| start == *ENCRYPTED)
        .then_some("encrypted")
}

fn likely(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        let name = name.to_string_lossy().to_ascii_lowercase();
        name.contains("kick") || name.contains("amiga")
    })
}

type Stamp = (u64, SystemTime);

static HELD: Mutex<Option<HashMap<PathBuf, (Stamp, Rom)>>> = Mutex::new(None);

/// What an emulator printed, with the files handed to Amiberry named by what
/// they are and not by where the player keeps them. `cut`: the output was
/// longer than what is kept, so it may end inside such a path.
pub(super) fn without_paths(mut output: Vec<u8>, arguments: &[OsString], cut: bool) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    for argument in arguments {
        let Some(path) = argument.as_bytes().strip_prefix(ROM_ARGUMENT.as_bytes()) else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        let role = role_of(Path::new(std::ffi::OsStr::from_bytes(path)));
        let mut kept = Vec::with_capacity(output.len());
        let mut rest = output.as_slice();
        while let Some(at) = rest.windows(path.len()).position(|held| held == path) {
            kept.extend_from_slice(&rest[..at]);
            kept.extend_from_slice(role.as_bytes());
            rest = &rest[at + path.len()..];
        }
        if cut && let Some(part) = (2..path.len()).rev().find(|&n| rest.ends_with(&path[..n])) {
            rest = &rest[..rest.len() - part];
        }
        kept.extend_from_slice(rest);
        output = kept;
    }
    output
}

/// From what was read before the start; the file is not asked again.
fn role_of(path: &Path) -> &'static str {
    let crc32 = HELD
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(|held| held.get(path).map(|(_, rom)| rom.crc32));
    KNOWN
        .iter()
        .map(|known| (known.crc32, known.role))
        .chain(NEWER_A1200.map(|(_, crc32)| (crc32, "Kickstart 3.1.4 or newer (A1200)")))
        .find(|(known, _)| Some(*known) == crc32)
        .map_or("a Kickstart file", |(_, role)| role)
}

/// `None` for a file that is not there or not the size of a Kickstart. A file
/// is read once while its size and time stay the same.
fn rom_facts(path: &Path) -> std::io::Result<Option<Rom>> {
    let facts = match std::fs::metadata(path) {
        Ok(facts) => facts,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !facts.is_file() || !SIZES.contains(&facts.len()) {
        return Ok(None);
    }
    let stamp = (facts.len(), facts.modified()?);
    if let Some((_, rom)) = HELD
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_default()
        .get(path)
        .filter(|(held, _)| *held == stamp)
    {
        return Ok(Some(*rom));
    }
    let Some((stamp, rom)) = read_rom(path)? else {
        return Ok(None);
    };
    let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
    let held = held.get_or_insert_default();
    if held.len() >= MAX_ROMS * 4 {
        held.clear();
    }
    held.insert(path.to_path_buf(), (stamp, rom));
    Ok(Some(rom))
}

/// Reads the file; everything is said of the file that was opened.
fn read_rom(path: &Path) -> std::io::Result<Option<(Stamp, Rom)>> {
    // Not opened when it is something other than a file, which could block.
    if !std::fs::metadata(path)?.is_file() {
        return Ok(None);
    }
    let file = std::fs::File::open(path)?;
    let facts = file.metadata()?;
    if !facts.is_file() || !SIZES.contains(&facts.len()) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(facts.len() + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != facts.len() {
        return Err(std::io::Error::other("it changed while it was read"));
    }
    let mut crc16 = Crc16::default();
    crc16.update(&bytes);
    Ok(Some((
        (facts.len(), facts.modified()?),
        Rom {
            size: facts.len(),
            crc32: crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC).checksum(&bytes),
            crc16: crc16.finish(),
        },
    )))
}

/// Made-up bytes of this size whose CRC32 is `wanted`: no real ROM in tests.
#[cfg(test)]
pub(super) fn made_up_rom(size: usize, wanted: u32) -> Vec<u8> {
    let table: Vec<u32> = (0..256u32)
        .map(|byte| {
            (0..8).fold(byte, |crc, _| {
                if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                }
            })
        })
        .collect();
    let mut bytes = vec![0x4e_u8; size - 4];
    let mut state = bytes.iter().fold(u32::MAX, |state, byte| {
        table[((state ^ u32::from(*byte)) & 0xff) as usize] ^ (state >> 8)
    });
    let mut back = !wanted;
    let mut steps = Vec::new();
    for _ in 0..4 {
        let step = table
            .iter()
            .position(|entry| entry >> 24 == back >> 24)
            .unwrap();
        steps.push(step as u32);
        back = (back ^ table[step]) << 8;
    }
    for step in steps.into_iter().rev() {
        bytes.push(((state ^ step) & 0xff) as u8);
        state = table[step as usize] ^ (state >> 8);
    }
    assert_eq!(!state, wanted);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_output_names_a_handed_over_file_by_what_it_is() {
        let root = tempfile::tempdir().unwrap();
        let rom = root.path().join("My [BIOS] (all) kick.rom");
        std::fs::write(&rom, made_up_rom(512 * 1024, 0x1483_a091)).unwrap();
        rom_facts(&rom).unwrap().unwrap();
        let path = rom.to_str().unwrap();
        let unread = "/another drive/x.rom";
        let arguments = arguments(&[
            HandedOver {
                path: rom.clone(),
                crc32: 0x1483_a091,
            },
            HandedOver {
                path: unread.into(),
                crc32: 0,
            },
        ]);
        let printed = format!("a '{path}' b {path}\nc {unread} d");
        assert_eq!(
            without_paths(printed.into_bytes(), &arguments, false),
            b"a 'Kickstart 3.1 (A1200)' b Kickstart 3.1 (A1200)\nc a Kickstart file d"
        );
        // Cut off inside a path.
        let printed = format!("opening {}", &path[..path.len() - 3]);
        assert_eq!(
            without_paths(printed.into_bytes(), &arguments, true),
            b"opening "
        );
        // Another emulator's output stays as it is.
        let printed = format!("x {path}").into_bytes();
        assert_eq!(without_paths(printed.clone(), &[], true), printed);
    }
}

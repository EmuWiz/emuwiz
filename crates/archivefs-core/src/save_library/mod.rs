//! Save library: the saves and save states on this machine, by game.
//!
//! A thin layer over what EmuWiz already has. Memory cards are found and read
//! by [`crate::memory_card_manager`]; this module adds DuckStation and PCSX2
//! save states ([`states`]), every install of those two emulators (including
//! portable ones, and more than one at a time), the tie between a save and a
//! library game ([`associate`]) and verified backups and exports
//! ([`preserve`]).
//!
//! Rules that hold everywhere here:
//!
//! 1. **An original is only ever read.** Nothing here can write to, move,
//!    replace or delete a card, a save or a state. Every result is a new file
//!    outside the emulators' own folders.
//! 2. **A tie to a game is only as strong as its evidence**, and says which
//!    evidence that is. A name is a suggestion, never a confirmation.
//!
//! Other emulators: a source only has to yield [`SaveEntry`] values. Nothing
//! after [`load`] knows which emulator wrote them.

use self::storage::{Guard, Storage};
use crate::memory_card_manager::{
    self as cards, CardFormat, CardHealth, CardPlatform,
    discovery::{self, FoundCard},
    vmu,
};
use crate::patch_manager::duckstation_native::ini_value;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub mod associate;
pub mod by_game;
pub mod catalogue;
pub mod disc_check;
pub(crate) mod path_text;
pub mod pre_cheat;
pub mod preserve;
pub mod save_evidence;
pub mod state_fingerprint;
pub mod state_names;
pub mod state_origin;
pub mod states;
pub mod storage;
#[cfg(test)]
mod tests;
pub mod xbox_drive;

const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;
const MAX_GAME_INDEX_BYTES: u64 = 32 * 1024 * 1024;
/// Entries looked at in one state folder.
const MAX_STATES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum StateEmulator {
    DuckStation,
    Pcsx2,
}

impl StateEmulator {
    pub fn label(self) -> &'static str {
        match self {
            Self::DuckStation => "DuckStation",
            Self::Pcsx2 => "PCSX2",
        }
    }

    /// Its settings file, what the state folder is called there, and the
    /// folder used when it is not.
    fn settings(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::DuckStation => ("settings.ini", "SaveStates", "savestates"),
            Self::Pcsx2 => ("inis/PCSX2.ini", "Savestates", "sstates"),
        }
    }
}

/// One install's data folder.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EmulatorProfile {
    pub emulator: StateEmulator,
    pub root: PathBuf,
}

/// Where to look.
#[derive(Debug, Clone, Default)]
pub struct SearchRoots {
    /// Install data folders, each with its own settings file.
    pub profiles: Vec<EmulatorProfile>,
    /// Those of them the person pointed EmuWiz at.
    pub chosen: BTreeSet<PathBuf>,
    /// EmuWiz's own settings these come from: named if they were not read.
    pub settings: Vec<PathBuf>,
    /// Stand-ins for home, config and data, for the standard card folders
    /// (RetroArch and RPCS3 included).
    pub standard: Option<(PathBuf, PathBuf, PathBuf)>,
    /// RPCS3 storage folders (`dev_hdd0`), which hold PS1 Classics' cards.
    pub rpcs3_storage: Vec<PathBuf>,
    /// Copies of PCSX2's `GameIndex.yaml`, which names games by disc code.
    pub game_indexes: Vec<PathBuf>,
    /// RetroArch settings folders, for what its playlists and database say.
    pub retroarch_configs: Vec<PathBuf>,
    /// Nothing outside local storage is listed or read.
    pub guard: Guard,
}

/// Where this user's things are.
struct Surroundings {
    home: PathBuf,
    config: PathBuf,
    data: PathBuf,
    /// Folders of `PATH`.
    programs: Vec<PathBuf>,
    /// The folder of the AppImage EmuWiz runs from.
    appimage: Option<PathBuf>,
    /// EmuWiz's list of installs the person pointed it at.
    remembered: Option<PathBuf>,
}

impl Surroundings {
    fn live() -> Option<Self> {
        let path = |name: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        let home = path("HOME")?;
        Some(Self {
            config: path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")),
            data: path("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share")),
            programs: std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).take(128).collect())
                .unwrap_or_default(),
            appimage: path("APPIMAGE").and_then(|image| Some(image.parent()?.to_path_buf())),
            remembered: crate::patch_manager::default_emulator_profile_memory_path().ok(),
            home,
        })
    }
}

impl SearchRoots {
    /// This user's emulators. Looks only at known install locations, and at
    /// each only once `guard` has placed it on local storage.
    pub fn live(guard: Guard) -> Self {
        match Surroundings::live() {
            Some(around) => Self::around(&around, guard),
            None => Self {
                guard,
                ..Self::default()
            },
        }
    }

    fn around(around: &Surroundings, guard: Guard) -> Self {
        use StateEmulator::{DuckStation, Pcsx2};
        let Surroundings {
            home, config, data, ..
        } = around;
        let flatpak = |app: &str, rest: &str| home.join(".var/app").join(app).join(rest);
        // Named only; [`load`] places each before it looks.
        let mut profiles: BTreeSet<(StateEmulator, PathBuf)> = [
            (DuckStation, config.join("duckstation")),
            (DuckStation, data.join("duckstation")),
            (
                DuckStation,
                flatpak("org.duckstation.DuckStation", "config/duckstation"),
            ),
            (
                DuckStation,
                flatpak("org.duckstation.DuckStation", "data/duckstation"),
            ),
            (Pcsx2, config.join("PCSX2")),
            (Pcsx2, data.join("PCSX2")),
            (Pcsx2, home.join("Documents/PCSX2")),
            (Pcsx2, flatpak("net.pcsx2.PCSX2", "config/PCSX2")),
        ]
        .into();
        if let Some(folder) = &around.appimage {
            profiles.insert((DuckStation, folder.join("duckstation")));
            profiles.insert((Pcsx2, folder.clone()));
        }
        profiles.extend(portable_installs(around, &guard));
        // Installs the person has already pointed EmuWiz at.
        let remembered = around
            .remembered
            .as_ref()
            .filter(|list| guard.is_local(list))
            .and_then(|list| {
                crate::patch_manager::load_remembered_emulator_profiles_from(list).ok()
            })
            .unwrap_or_default();
        let mut chosen = BTreeSet::new();
        for remembered in remembered {
            let emulator = match remembered.adapter.as_str() {
                "duckstation" => DuckStation,
                "pcsx2" => Pcsx2,
                _ => continue,
            };
            chosen.insert(remembered.root.clone());
            profiles.insert((emulator, remembered.root));
        }
        Self {
            retroarch_configs: vec![
                config.join("retroarch"),
                flatpak("org.libretro.RetroArch", "config/retroarch"),
            ],
            profiles: profiles
                .into_iter()
                .map(|(emulator, root)| EmulatorProfile { emulator, root })
                .collect(),
            chosen,
            settings: around.remembered.iter().cloned().collect(),
            standard: Some((home.clone(), config.clone(), data.clone())),
            rpcs3_storage: vec![
                config.join("rpcs3/dev_hdd0"),
                data.join("rpcs3/dev_hdd0"),
                flatpak("net.rpcs3.RPCS3", "config/rpcs3/dev_hdd0"),
                flatpak("net.rpcs3.RPCS3", "data/rpcs3/dev_hdd0"),
            ],
            game_indexes: vec![
                PathBuf::from("/usr/share/PCSX2/resources/GameIndex.yaml"),
                PathBuf::from(
                    "/var/lib/flatpak/app/net.pcsx2.PCSX2/current/active/files/bin/resources/GameIndex.yaml",
                ),
                data.join(
                    "flatpak/app/net.pcsx2.PCSX2/current/active/files/bin/resources/GameIndex.yaml",
                ),
            ],
            guard,
        }
    }
}

/// Portable installs of DuckStation and PCSX2, through the places EmuWiz
/// knows their programs to be kept in.
fn portable_installs(around: &Surroundings, guard: &Guard) -> BTreeSet<(StateEmulator, PathBuf)> {
    use crate::launch::installation_known::{DUCKSTATION, PCSX2};
    const DUCKSTATION_PROGRAMS: [&str; 8] = [
        "DuckStation",
        "duckstation",
        "duckstation-qt",
        "duckstation-nogui",
        "DuckStation.AppImage",
        "duckstation.AppImage",
        "DuckStation/DuckStation.AppImage",
        "DuckStation/duckstation-qt",
    ];
    let mut found = BTreeSet::new();
    let mut look = |emulator, program: &Path, markers: &[&str]| {
        for marker in markers {
            if let Some(folder) = portable_folder(program, marker, guard) {
                found.insert((emulator, folder));
            }
        }
    };
    for folder in [
        "Applications",
        ".local/bin",
        ".local/share/applications",
        "AppImages",
        "bin",
    ] {
        for program in DUCKSTATION_PROGRAMS {
            let program = around.home.join(folder).join(program);
            look(StateEmulator::DuckStation, &program, &["portable.txt"]);
        }
    }
    for folder in around.programs.iter().chain(&around.appimage) {
        for program in ["duckstation-qt", "duckstation"] {
            let program = folder.join(program);
            look(StateEmulator::DuckStation, &program, &["portable.txt"]);
        }
        // A native pcsx2-qt reads a marker beside itself (unlike its
        // AppImage, see `installation_known::PCSX2`).
        let program = folder.join("pcsx2-qt");
        look(
            StateEmulator::Pcsx2,
            &program,
            &["portable.ini", "portable.txt"],
        );
    }
    for (emulator, known) in [
        (StateEmulator::DuckStation, &DUCKSTATION),
        (StateEmulator::Pcsx2, &PCSX2),
    ] {
        let of_it = |name: &str| {
            known
                .appimage_stems
                .iter()
                .any(|stem| name.starts_with(stem))
        };
        let mut folders = vec![
            around.home.join("Applications"),
            around.home.join("Applications/emulators"),
        ];
        for folder in folders.clone() {
            folders.extend(
                listed(&folder, guard)
                    .into_iter()
                    .filter_map(|(name, path)| of_it(&name).then_some(path)),
            );
        }
        for folder in folders {
            for (name, path) in listed(&folder, guard) {
                if of_it(&name) && name.ends_with(".appimage") {
                    look(emulator, &path, known.portable_markers);
                }
            }
        }
    }
    found
}

/// Whether the storage under `path` answers, looked at through the reading
/// check's gate (directly outside a check). Not answering or disconnected is
/// noted for the check, which names the place and keeps its saves.
fn answers(path: &Path) -> bool {
    use crate::bounded_paths::{Storage as Answer, note_unreachable, storage_of};
    match storage_of(path) {
        why @ (Answer::NotAnswering | Answer::Disconnected) => {
            note_unreachable(path, why);
            false
        }
        _ => true,
    }
}

/// [`answers`] for a path the mount table (by its spelling, no look) calls
/// local; other storage is left to the guard's own rules (it is not read),
/// so a silent share is never touched here.
fn answers_where_local(guard: &Guard, path: &Path) -> bool {
    guard.mounts().storage_as_spelt(path) != Storage::Local || answers(path)
}

/// What is in `folder`, listed through the reading check's gate.
fn entries_of(folder: &Path) -> std::io::Result<Vec<(PathBuf, bool)>> {
    match crate::bounded_paths::list_folder(folder) {
        crate::bounded_paths::Looked::Answered(listed) => listed,
        crate::bounded_paths::Looked::NotAnswering => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "its drive did not answer in time",
        )),
    }
}

/// Lower-case names and paths of what is in a folder on local storage.
fn listed(folder: &Path, guard: &Guard) -> Vec<(String, PathBuf)> {
    // Through the check's gate before is_local looks at it (review X2).
    if !answers_where_local(guard, folder) || !guard.is_local(folder) {
        return Vec::new();
    }
    entries_of(folder)
        .into_iter()
        .flatten()
        .take(512)
        .map(|(path, _)| {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            (name, path)
        })
        .collect()
}

/// The folder an executable keeps its data in when `marker` sits beside it
/// (a portable install). Follows the link a launcher name usually is, on
/// local storage only.
fn portable_folder(executable: &Path, marker: &str, guard: &Guard) -> Option<PathBuf> {
    // Through the check's gate first (review X2): a launcher that is a link
    // to a local drive that does not answer holds up nothing.
    if !answers_where_local(guard, executable) || !guard.is_local(executable) {
        return None;
    }
    let real = fs::canonicalize(executable).ok()?;
    let folder = real.parent()?;
    let marker = folder.join(marker);
    (answers_where_local(guard, &real)
        && fs::metadata(&real).is_ok_and(|meta| meta.is_file())
        && answers_where_local(guard, &marker)
        && guard.is_local(&marker)
        && fs::metadata(&marker).is_ok_and(|meta| meta.is_file()))
    .then(|| folder.to_path_buf())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum EntryKind {
    /// One save on a memory card.
    CardSave {
        /// The name the card stores: what selects it for export.
        name: String,
        card_format: CardFormat,
        /// `mcs` / `psu`, when this save can be exported on its own.
        export_format: Option<&'static str>,
        /// Games cannot find it, and EmuWiz can repair its folder records
        /// (`memory_card_manager::backup::repaired_backup`).
        repairable: bool,
    },
    State {
        slot: states::Slot,
        /// The emulator's own format version, when the file states it.
        version: Option<u32>,
        /// The game file the emulator recorded, when it records one.
        game_file: Option<PathBuf>,
    },
}

/// One save or save state. `source` is only ever read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SaveEntry {
    pub kind: EntryKind,
    pub platform: CardPlatform,
    pub emulator: String,
    /// The card (file or folder) or the state file.
    pub source: PathBuf,
    /// The title written by the game or the emulator.
    pub title: Option<String>,
    /// For example `SLUS-20915`.
    pub product_code: Option<String>,
    /// Where the product code was read, in plain words.
    pub code_evidence: &'static str,
    pub size_bytes: u64,
    /// Modification time of the file on disk.
    pub modified_unix: Option<i64>,
    /// The time the console wrote inside the save, as stored.
    pub internal_modified: Option<String>,
    pub notes: Vec<String>,
}

impl SaveEntry {
    pub fn is_state(&self) -> bool {
        matches!(self.kind, EntryKind::State { .. })
    }
}

/// One card, whatever is on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CardSummary {
    pub path: PathBuf,
    pub emulator: String,
    pub format: CardFormat,
    pub health: CardHealth,
    pub saves: usize,
    pub size_bytes: u64,
    pub free_space: Option<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SaveLibrary {
    pub entries: Vec<SaveEntry>,
    pub cards: Vec<CardSummary>,
    /// Folders saves were looked for in: nothing is ever written to these.
    pub save_folders: Vec<PathBuf>,
    /// Disc code to game name, from PCSX2's own index. Only codes seen here.
    pub index_names: BTreeMap<String, String>,
    /// What RetroArch knows about the disc codes seen here. Suggestions only.
    #[serde(skip)]
    pub catalogue: catalogue::Catalogue,
    /// The pictures Dreamcast saves carry, by card file and save name.
    #[serde(skip)]
    pub icons: BTreeMap<(PathBuf, String), vmu::VmuIcon>,
    /// Save folders left alone for the storage they are on.
    pub skipped: Vec<SkippedFolder>,
    /// Folders that hold saves EmuWiz does not read yet (RetroArch's save
    /// states), so an answer never takes them for "no saves".
    pub not_read: Vec<SkippedFolder>,
    /// What could not be read, in plain words.
    pub problems: Vec<String>,
}

/// Why a RetroArch states folder is named but not read.
pub const RETROARCH_STATES_NOT_READ: &str = "EmuWiz does not read RetroArch save states yet";

/// Letters and digits only, upper case: `SLUS_203.12` and `SLUS-20312` agree.
pub fn plain_code(code: &str) -> String {
    code.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|character| character.to_ascii_uppercase())
        .collect()
}

/// Why a folder was skipped: its drive did not answer in time.
pub const DID_NOT_ANSWER_NOW: &str =
    "its drive did not answer in time, so it was not read now; nothing was changed";
/// Why a folder was skipped: its drive is disconnected.
pub const DISCONNECTED_NOW: &str =
    "its drive is disconnected, so it was not read now; nothing was changed";

/// The folders a reading under `gate` left unread because their drive did
/// not answer or is disconnected, as skipped folders (each once).
pub fn note_unreachable_as_skipped(
    gate: &crate::bounded_paths::PathGate,
    guard: &Guard,
    skipped: &mut Vec<SkippedFolder>,
) {
    for (path, why) in gate.not_answering() {
        if skipped.iter().any(|known| known.path == path) {
            continue;
        }
        skipped.push(SkippedFolder {
            storage: guard.mounts().storage_as_spelt(&path),
            what: "Save or save folder".into(),
            because: if why == crate::bounded_paths::Storage::Disconnected {
                DISCONNECTED_NOW
            } else {
                DID_NOT_ANSWER_NOW
            },
            path,
        });
    }
}

/// A save folder that was not looked into.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct SkippedFolder {
    pub path: PathBuf,
    /// Whose, for example `RetroArch save folder`.
    pub what: String,
    pub storage: Storage,
    pub because: &'static str,
}

impl SaveLibrary {
    /// Whether a save folder may be looked into. If not, says so in
    /// [`Self::skipped`], except that an unset folder that is simply not
    /// there (`chosen` false, and no link leads there) is not worth a word.
    fn may_read(&mut self, guard: &Guard, path: &Path, what: &str, chosen: bool) -> bool {
        // Local drives can hang too: looked at through the reading check's
        // gate before place() looks at every folder on the way; one not
        // answering is named and kept.
        if !answers_where_local(guard, path) {
            return false;
        }
        let place = guard.place(path);
        if place.storage == Storage::Local {
            return true;
        }
        if (chosen || !place.absent || place.through_link)
            && !self.skipped.iter().any(|known| known.path == path)
        {
            self.skipped.push(SkippedFolder {
                path: path.to_path_buf(),
                what: what.to_string(),
                storage: place.storage,
                because: place.because(),
            });
        }
        false
    }
}

/// Finds and reads every save and state under `roots`. Read-only.
type Refused = std::cell::RefCell<BTreeSet<(PathBuf, Storage, &'static str)>>;

/// Whether a path may be read, noting in `refused` each one that may not.
fn allowed_by<'a>(guard: &'a Guard, refused: &'a Refused) -> impl Fn(&Path) -> bool + 'a {
    move |path: &Path| {
        // Through the check's gate first: place() looks at every folder on
        // the way, and a local drive can hang too.
        if !answers_where_local(guard, path) {
            return false;
        }
        let place = guard.place(path);
        if place.storage != Storage::Local && (!place.absent || place.through_link) {
            refused
                .borrow_mut()
                .insert((path.to_path_buf(), place.storage, place.because()));
        }
        if place.storage != Storage::Local {
            return false;
        }
        // A folder card is read with all that is in it.
        let whole = !guard.mounts().other_inside(path) || !path.join("_pcsx2_superblock").is_file();
        if !whole {
            let because = storage::OTHER_INSIDE;
            refused
                .borrow_mut()
                .insert((path.to_path_buf(), Storage::Unknown, because));
        }
        whole
    }
}

/// What a search found, before anything is read.
struct Search {
    found: Vec<FoundCard>,
    state_folders: BTreeSet<(StateEmulator, PathBuf)>,
    refused: BTreeSet<(PathBuf, Storage, &'static str)>,
}

/// Every memory card `load` would read, found the same way (every emulator
/// profile EmuWiz knows, installs the person pointed it at, RetroArch's
/// folders) but not read. Lets other pages list the very cards this one does.
pub fn found_cards(roots: &SearchRoots) -> Vec<FoundCard> {
    search_cards(roots).0
}

/// [`found_cards`] and the save locations left unread on the way, so a page
/// can say why a card is missing from its list.
pub fn search_cards(roots: &SearchRoots) -> (Vec<FoundCard>, Vec<SkippedFolder>) {
    let mut scratch = SaveLibrary::default();
    let search = search(roots, &mut scratch);
    note_refused(&mut scratch, search.refused);
    scratch.skipped.sort();
    (discovery::without_duplicates(search.found), scratch.skipped)
}

/// Adds each refused path that is not already named as skipped.
fn note_refused(library: &mut SaveLibrary, refused: BTreeSet<(PathBuf, Storage, &'static str)>) {
    for (path, storage, because) in refused {
        if !library.skipped.iter().any(|known| known.path == path) {
            library.skipped.push(SkippedFolder {
                path,
                what: "Save or save folder".into(),
                storage,
                because,
            });
        }
    }
}

fn search(roots: &SearchRoots, library: &mut SaveLibrary) -> Search {
    let mut found: Vec<FoundCard> = Vec::new();
    let mut state_folders: BTreeSet<(StateEmulator, PathBuf)> = BTreeSet::new();

    let guard = &roots.guard;
    // Whatever else is on the way: the standard folders, and items in any
    // folder that are links or mounts of their own.
    let refused = Refused::default();
    let allowed = allowed_by(guard, &refused);
    for file in &roots.settings {
        library.may_read(guard, file, "EmuWiz's list of emulators", false);
    }
    // Every folder saves are or could be kept in, read or not: nothing is
    // ever written to these.
    let mut duckstation_unclear = false;
    for profile in &roots.profiles {
        let label = profile.emulator.label();
        let (_, _, usual_states) = profile.emulator.settings();
        for usual in ["memcards", usual_states] {
            library.save_folders.push(profile.root.join(usual));
        }
        let chosen = roots.chosen.contains(&profile.root);
        if !library.may_read(guard, &profile.root, &format!("{label} folder"), chosen) {
            library.save_folders.push(profile.root.clone());
            continue;
        }
        let root = profile.root.clone();
        let is_folder = crate::bounded_paths::look(&profile.root, move || {
            fs::metadata(root).is_ok_and(|meta| meta.is_dir())
        });
        if is_folder != crate::bounded_paths::Looked::Answered(true) {
            continue;
        }
        match profile_folders(profile, &mut *library, guard) {
            Ok(folders) => {
                for (folder, states, chosen) in folders {
                    let what = if states {
                        "save states"
                    } else {
                        "memory cards"
                    };
                    if !library.may_read(guard, &folder, &format!("{label} {what}"), chosen) {
                        continue;
                    }
                    if states {
                        state_folders.insert((profile.emulator, folder));
                    } else {
                        found.extend(discovery::find_cards_in_where(
                            &folder,
                            Some(label),
                            &allowed,
                        ));
                    }
                }
            }
            Err(why) => {
                duckstation_unclear |= profile.emulator == StateEmulator::DuckStation;
                library.save_folders.push(profile.root.clone());
                library
                    .problems
                    .push(format!("{label} in {}: {why}", profile.root.display()));
            }
        }
    }
    if let Some((home, config, data)) = &roots.standard {
        let folders = discovery::StandardFolders::of(home, config, data, &allowed);
        library.save_folders.extend(folders.all());
        found.extend(
            discovery::find_cards_in_standard_folders_where(home, config, data, &allowed)
                .into_iter()
                // A custom card folder that was refused must not be quietly
                // replaced by the default one.
                .filter(|card| {
                    !(duckstation_unclear && card.emulator.as_deref() == Some("DuckStation"))
                }),
        );
    }
    for folder in &roots.rpcs3_storage {
        library.save_folders.push(folder.clone());
        if library.may_read(guard, folder, "RPCS3 storage", false) {
            found.extend(discovery::find_rpcs3_cards_where(folder, &allowed));
        }
    }
    let home = roots.standard.as_ref().map(|(home, _, _)| home.as_path());
    let mut retroarch_saves = Vec::new();
    for config in &roots.retroarch_configs {
        for usual in ["saves", "states"] {
            library.save_folders.push(config.join(usual));
        }
        // Named if not read: it may say that saves are kept elsewhere.
        let file = config.join("retroarch.cfg");
        let local = library.may_read(guard, &file, "RetroArch settings", false);
        let mut states_folders = vec![config.join("states")];
        match catalogue::kept_in(config, home, guard) {
            Some((saves, states)) => {
                library.save_folders.extend(states.clone());
                states_folders.extend(states);
                retroarch_saves.extend(saves);
            }
            None => {
                library.save_folders.push(config.clone());
                if local && !guard.place(&file).absent {
                    library.problems.push(format!(
                        "RetroArch settings could not be read, so where it keeps saves is not known: {}",
                        file.display()
                    ));
                }
            }
        }
        // RetroArch's states are not read: named, never taken for "none".
        for folder in states_folders {
            if !answers_where_local(guard, &folder) {
                continue;
            }
            let place = guard.place(&folder);
            if !place.absent && !library.not_read.iter().any(|known| known.path == folder) {
                library.not_read.push(SkippedFolder {
                    path: folder,
                    what: "RetroArch save states".to_string(),
                    storage: place.storage,
                    because: RETROARCH_STATES_NOT_READ,
                });
            }
        }
    }
    for folder in retroarch_saves {
        library.save_folders.push(folder.clone());
        if !library.may_read(guard, &folder, "RetroArch save folder", true) {
            continue;
        }
        found.extend(discovery::find_cards_in_where(
            &folder,
            Some("RetroArch"),
            &allowed,
        ));
        // Saves sorted into a folder per core, as in the usual place.
        for (sub_folder, is_folder) in entries_of(&folder).into_iter().flatten().take(512) {
            if is_folder {
                found.extend(discovery::find_cards_in_where(
                    &sub_folder,
                    Some("RetroArch"),
                    &allowed,
                ));
            }
        }
    }
    drop(allowed);
    Search {
        found,
        state_folders,
        refused: refused.into_inner(),
    }
}

pub fn load(roots: &SearchRoots) -> SaveLibrary {
    let mut library = SaveLibrary::default();
    let Search {
        found,
        state_folders,
        refused,
    } = search(roots, &mut library);
    let guard = &roots.guard;
    let refused_now = Refused::default();
    refused_now.borrow_mut().extend(refused);
    let allowed = allowed_by(guard, &refused_now);
    let home = roots.standard.as_ref().map(|(home, _, _)| home.as_path());
    for card in discovery::without_duplicates(found) {
        if let Some(folder) = card.path.parent() {
            library.save_folders.push(folder.to_path_buf());
        }
        read_card(&card, &mut library);
    }
    let mut seen = BTreeSet::new();
    for (emulator, folder) in state_folders {
        read_states(emulator, &folder, &mut seen, &mut library, &allowed);
    }
    drop(allowed);
    note_refused(&mut library, refused_now.into_inner());
    library.skipped.sort();
    library.not_read.sort();
    library.save_folders.sort();
    library.save_folders.dedup();
    library.problems.sort();
    library.problems.dedup();
    let wanted: BTreeSet<String> = library
        .entries
        .iter()
        .filter(|entry| entry.platform == CardPlatform::PlayStation2)
        .filter_map(|entry| entry.product_code.clone())
        .collect();
    library.index_names = game_names(&roots.game_indexes, &wanted, guard);
    let codes = library
        .entries
        .iter()
        .filter_map(|entry| {
            let code = plain_code(entry.product_code.as_deref()?);
            Some((entry.platform.label(), code))
        })
        .collect();
    library.catalogue = catalogue::look_up(&roots.retroarch_configs, home, &codes, guard);
    library
}

/// The card folder and the state folder an install uses, from its settings:
/// the folder, whether it is for states, and whether the settings name it.
/// What they name is never written into, even if it is then refused.
fn profile_folders(
    profile: &EmulatorProfile,
    library: &mut SaveLibrary,
    guard: &Guard,
) -> Result<Vec<(PathBuf, bool, bool)>, String> {
    let (file, states_key, usual_states) = profile.emulator.settings();
    let file = profile.root.join(file);
    if !library.may_read(guard, &file, "Emulator settings", false) {
        let place = guard.place(&file);
        if !place.absent || place.through_link {
            return Err(format!("{}: not on local storage", file.display()));
        }
    }
    let text = settings_text(&file)?;
    let states = setting(&text, "Folders", states_key)?;
    let mut folders = vec![(
        profile.root.join(states.as_deref().unwrap_or(usual_states)),
        true,
        states.is_some(),
    )];
    library.save_folders.push(folders[0].0.clone());
    match profile.emulator {
        StateEmulator::DuckStation => {
            let named = setting(&text, "MemoryCards", "Directory")?;
            let folder = profile.root.join(named.as_deref().unwrap_or("memcards"));
            library.save_folders.push(folder.clone());
            if !answers_where_local(guard, &folder) {
                return Ok(folders);
            }
            let place = guard.place(&folder);
            // Looked at by the shared rules below, so only on local storage.
            if place.storage == Storage::Local || (place.absent && !place.through_link) {
                let (folder, _) =
                    crate::patch_manager::resolve_duckstation_memory_cards_folder(&profile.root)
                        .map_err(|refusal| {
                            format!("the memory-card folder was refused: {refusal:?}")
                        })?;
                folders.push((folder, false, named.is_some()));
            } else {
                folders.push((folder, false, true));
            }
        }
        StateEmulator::Pcsx2 => {
            let named = setting(&text, "Folders", "MemoryCards")?;
            let folder = profile.root.join(named.as_deref().unwrap_or("memcards"));
            library.save_folders.push(folder.clone());
            folders.push((folder, false, named.is_some()));
        }
    }
    Ok(folders)
}

fn setting(text: &str, section: &str, key: &str) -> Result<Option<String>, String> {
    Ok(ini_value(text, section, key)?
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty()))
}

fn settings_text(path: &Path) -> Result<String, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_SETTINGS_BYTES => {
            fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
        }
        Ok(_) => Err(format!("{} is not a plain settings file", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

fn read_card(card: &FoundCard, library: &mut SaveLibrary) {
    let report = match cards::read_card(&card.path) {
        Ok(report) => report,
        Err(error) => {
            library
                .problems
                .push(format!("{}: {error}", card.path.display()));
            return;
        }
    };
    let Some(platform) = report.format.platform() else {
        return;
    };
    let emulator = card
        .emulator
        .clone()
        .unwrap_or_else(|| "Unknown".to_string());
    let modified_unix = fs::symlink_metadata(&card.path)
        .ok()
        .map(|meta| meta.mtime());
    match crate::memory_card_manager::read_icons(&card.path, report.format) {
        Ok(icons) => library.icons.extend(
            icons
                .into_iter()
                .map(|icon| ((card.path.clone(), icon.save_name.clone()), icon)),
        ),
        Err(error) => library
            .problems
            .push(format!("{}: {error}", card.path.display())),
    }
    for save in &report.saves {
        library.entries.push(SaveEntry {
            kind: EntryKind::CardSave {
                name: save.name.clone(),
                card_format: report.format,
                export_format: report.export_format,
                repairable: save.repairable,
            },
            platform,
            emulator: emulator.clone(),
            source: card.path.clone(),
            title: save.title.clone(),
            product_code: save.product_code.clone(),
            code_evidence: "written by the game in the save's name on the card",
            size_bytes: save.size_bytes,
            modified_unix,
            internal_modified: save.modified.clone(),
            notes: save.notes.clone(),
        });
    }
    library.cards.push(CardSummary {
        path: card.path.clone(),
        emulator,
        format: report.format,
        health: report.health,
        saves: report.saves.len(),
        size_bytes: report.size_bytes,
        free_space: report.free_space,
        notes: report.notes,
    });
}

fn read_states(
    emulator: StateEmulator,
    folder: &Path,
    seen: &mut BTreeSet<PathBuf>,
    library: &mut SaveLibrary,
    allowed: &dyn Fn(&Path) -> bool,
) {
    let entries = match entries_of(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        // Not answering: already noted for the check, which names it.
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => return,
        Err(error) => {
            library
                .problems
                .push(format!("{}: {error}", folder.display()));
            return;
        }
    };
    let mut paths: Vec<PathBuf> = entries.into_iter().map(|(path, _)| path).collect();
    paths.sort();
    if paths.len() > MAX_STATES {
        library.problems.push(format!(
            "{} holds more than {MAX_STATES} items; only the first {MAX_STATES} were looked at",
            folder.display()
        ));
        paths.truncate(MAX_STATES);
    }
    for path in paths {
        if !states::named_like_a_state(emulator, &path) || !allowed(&path) {
            continue;
        }
        if !seen.insert(fs::canonicalize(&path).unwrap_or_else(|_| path.clone())) {
            continue;
        }
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => meta,
            _ => {
                library.problems.push(format!(
                    "{} is not a plain file, so it was not read",
                    path.display()
                ));
                continue;
            }
        };
        match states::read_state(emulator, &path) {
            Ok(info) => library.entries.push(SaveEntry {
                kind: EntryKind::State {
                    slot: info.slot,
                    version: info.version,
                    game_file: info.game_file,
                },
                platform: match emulator {
                    StateEmulator::DuckStation => CardPlatform::PlayStation,
                    StateEmulator::Pcsx2 => CardPlatform::PlayStation2,
                },
                emulator: emulator.label().to_string(),
                source: path,
                title: info.title,
                product_code: info.product_code,
                code_evidence: info.code_evidence,
                size_bytes: meta.len(),
                modified_unix: Some(meta.mtime()),
                internal_modified: None,
                notes: info
                    .made_by
                    .map(|version| {
                        format!(
                            "Made by PCSX2 v{version}. PCSX2 may refuse to load a state made by \
                             a different version; keep this file, and your memory-card saves are \
                             not affected."
                        )
                    })
                    .into_iter()
                    .collect(),
            }),
            Err(why) => library.problems.push(format!("{}: {why}", path.display())),
        }
    }
}

/// Names for the wanted disc codes from PCSX2's `GameIndex.yaml`: a top-level
/// `CODE:` line followed by an indented `name: "…"`. Anything else is skipped.
fn game_names(
    indexes: &[PathBuf],
    wanted: &BTreeSet<String>,
    guard: &Guard,
) -> BTreeMap<String, String> {
    let mut names = BTreeMap::new();
    if wanted.is_empty() {
        return names;
    }
    for path in indexes.iter().filter(|path| guard.is_local(path)) {
        let Ok(file) = fs::File::open(path) else {
            continue;
        };
        if !file
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_GAME_INDEX_BYTES)
        {
            continue;
        }
        let mut text = String::new();
        if file
            .take(MAX_GAME_INDEX_BYTES)
            .read_to_string(&mut text)
            .is_err()
        {
            continue;
        }
        let mut current: Option<&str> = None;
        for line in text.lines() {
            if !line.starts_with([' ', '#']) {
                current = line
                    .strip_suffix(':')
                    .filter(|code| wanted.contains(*code) && !names.contains_key(*code));
            } else if let Some(code) = current
                && let Some(name) = line.trim().strip_prefix("name:")
            {
                let name = name.trim().trim_matches('"').trim();
                if !name.is_empty() {
                    names.insert(code.to_string(), name.to_string());
                }
                current = None;
            }
        }
        if names.len() == wanted.len() {
            break;
        }
    }
    names
}

/// Everything found for one game (one disc code on one console).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GameSaves {
    pub platform: CardPlatform,
    /// `None`: saves that carry no disc code (console settings, for example).
    pub product_code: Option<String>,
    /// Dreamcast saves have no disc code: they are grouped by the file name
    /// the game gives its save, held here.
    pub vmu_file: Option<String>,
    /// The best name the saves themselves give; the library's is better.
    pub title: String,
    /// Indexes into [`SaveLibrary::entries`], newest first.
    pub entries: Vec<usize>,
}

impl GameSaves {
    /// Stable across refreshes.
    pub fn key(&self) -> String {
        format!(
            "{}:{}",
            self.platform.label(),
            self.product_code
                .as_deref()
                .map(plain_code)
                .or_else(|| self.vmu_file.clone())
                .unwrap_or_default()
        )
    }
}

/// The name of a Dreamcast save's file on its card.
fn vmu_file(entry: &SaveEntry) -> Option<String> {
    match &entry.kind {
        EntryKind::CardSave { name, .. } if entry.platform == CardPlatform::Dreamcast => {
            Some(name.clone())
        }
        _ => None,
    }
}

/// Groups saves and states by console and disc code, sorted by name.
pub fn by_game(library: &SaveLibrary) -> Vec<GameSaves> {
    let mut groups: BTreeMap<(&'static str, String), Vec<usize>> = BTreeMap::new();
    for (index, entry) in library.entries.iter().enumerate() {
        let code = entry
            .product_code
            .as_deref()
            .map(plain_code)
            .or_else(|| vmu_file(entry))
            .unwrap_or_default();
        groups
            .entry((entry.platform.label(), code))
            .or_default()
            .push(index);
    }
    let mut games: Vec<GameSaves> = groups
        .into_values()
        .map(|mut entries| {
            entries.sort_by_key(|index| {
                let entry = &library.entries[*index];
                (entry.is_state(), std::cmp::Reverse(entry.modified_unix))
            });
            let first = &library.entries[entries[0]];
            let code = first.product_code.clone();
            let named = |state: bool| {
                entries.iter().find_map(|index| {
                    let entry = &library.entries[*index];
                    (entry.is_state() == state)
                        .then(|| entry.title.clone())
                        .flatten()
                })
            };
            let vmu_file = vmu_file(first);
            let title = match &code {
                None if vmu_file.is_some() => named(false)
                    .or_else(|| vmu_file.clone())
                    .unwrap_or_default(),
                None => "Saves without a game code".to_string(),
                Some(code) => library
                    .index_names
                    .get(code)
                    .cloned()
                    .or_else(|| named(true))
                    .or_else(|| named(false))
                    .unwrap_or_else(|| code.clone()),
            };
            GameSaves {
                platform: first.platform,
                product_code: code,
                vmu_file,
                title,
                entries,
            }
        })
        .collect();
    games.sort_by_key(|game| {
        (
            game.product_code.is_none() && game.vmu_file.is_none(),
            game.title.to_lowercase(),
        )
    });
    games
}

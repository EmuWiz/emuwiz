//! Finding PlayStation and Dreamcast memory cards. Read-only: a card is recognised from
//! its size and first bytes, never from its extension, and nothing is opened
//! for writing.

use super::{CardFormat, MAX_CARD_BYTES, PS2_MAGIC, vmu};
use crate::persistent_state_inventory::{PersistentStateRoot, PersistentStateType, StateEmulator};
use crate::save_state_orchestration::inventory_configured_save_locations;
use serde::Serialize;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FoundCard {
    pub path: PathBuf,
    /// The emulator whose save folder the card was found in, when known.
    pub emulator: Option<String>,
    pub format: CardFormat,
    pub size_bytes: u64,
}

/// Ends each [`CardSearch::unavailable`] line about storage that was left
/// unread on purpose, so a page can put those in plain sight.
pub const LOCAL_STORAGE_ONLY: &str = "saves are only read from local storage)";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CardSearch {
    pub cards: Vec<FoundCard>,
    /// Save folders that are configured but could not be read.
    pub unavailable: Vec<String>,
    /// Cards of consoles EmuWiz cannot open yet (GameCube), found to be shown.
    pub seen: Vec<super::seen_cards::SeenCard>,
}

/// The name the search for GameCube cards and N64 paks is given up under
/// (see [`crate::bounded_paths::PathGate::jobs_not_answering`]).
pub const SEEN_CARDS_JOB: &str = "GameCube cards and N64 paks";

const PS1_CARD: u64 = ps1_memcard::CAPACITY as u64;

/// Roots that make the persistent-state inventory (Save Centre) list the very
/// cards this search found, so the two pages cannot disagree about which
/// cards exist. A card that is already a root of its own is skipped. A broader
/// root that merely contains a card (a RetroArch saves folder) lists it as a
/// plain save, so the card is still added here and
/// `PersistentStateInventory::keep_cards_as_cards` removes that duplicate.
/// Card folders (PCSX2's folder format) are left to the Memory cards page.
pub fn card_state_roots(
    cards: &[FoundCard],
    existing: &[PersistentStateRoot],
) -> Vec<PersistentStateRoot> {
    let mut added: Vec<PersistentStateRoot> = Vec::new();
    for card in cards {
        if card.format == CardFormat::Pcsx2Folder {
            continue;
        }
        if existing
            .iter()
            .chain(added.iter())
            .any(|root| root.path == card.path)
        {
            continue;
        }
        let emulator = match card.emulator.as_deref() {
            Some("PCSX2") => StateEmulator::Pcsx2,
            Some("DuckStation") => StateEmulator::DuckStation,
            Some("RetroArch") => StateEmulator::RetroArch,
            Some("RPCS3") => StateEmulator::Rpcs3,
            Some("Flycast") => StateEmulator::Flycast,
            _ => StateEmulator::Unknown,
        };
        added.push(PersistentStateRoot::configured(
            emulator,
            card.path.clone(),
            Some(PersistentStateType::MemoryCard),
        ));
    }
    added
}

/// What kind of card `path` is, from its size and header. Reads at most a
/// few kilobytes; the full structure is checked when the card is opened.
pub fn sniff_format(path: &Path) -> CardFormat {
    sniff_format_checked(path).unwrap_or(CardFormat::NotACard)
}

/// Fills `buffer`: `Ok(false)` when the file ends first (too short to be that
/// kind of card), an error for any other failure to read.
fn fill(file: &mut fs::File, buffer: &mut [u8]) -> std::io::Result<bool> {
    crate::bounded_paths::still_going();
    match file.read_exact(buffer) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error),
    }
}

/// Like [`sniff_format`], but a file that cannot be read (a drive that went
/// away between looking and reading, a permission error) is an error, not
/// "not a card": the caller must not remember that as an answer. A file that
/// is simply too short or has no card header is `Ok(NotACard)`.
pub fn sniff_format_checked(path: &Path) -> std::io::Result<CardFormat> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Ok(CardFormat::NotACard);
    }
    if metadata.is_dir() {
        let marker = path.join("_pcsx2_superblock");
        return Ok(
            if fs::symlink_metadata(marker).is_ok_and(|marker| marker.is_file()) {
                CardFormat::Pcsx2Folder
            } else {
                CardFormat::NotACard
            },
        );
    }
    let length = metadata.len();
    if !metadata.is_file() || length > MAX_CARD_BYTES {
        return Ok(CardFormat::NotACard);
    }
    let ps1 = match length.checked_sub(PS1_CARD) {
        Some(0) => Some((0, CardFormat::Ps1Raw, &b""[..])),
        Some(3904) => Some((3904, CardFormat::Ps1DexDrive, &b"123-456-STD"[..])),
        Some(64) => Some((64, CardFormat::Ps1Vgs, &b"VgsM"[..])),
        Some(128) => Some((128, CardFormat::Ps1Vmp, &b"\0PMV"[..])),
        _ => None,
    };
    let mut file = fs::File::open(path)?;
    let mut head = [0u8; 32];
    if !fill(&mut file, &mut head)? {
        return Ok(CardFormat::NotACard);
    }
    // A VMU is the same size as a plain PS1 card; its last block tells.
    if length == vmu::VMU_BYTES as u64 && !head.starts_with(b"MC") {
        let mut mark = [0u8; 16];
        file.seek(SeekFrom::Start(vmu::VMU_ROOT_OFFSET as u64))?;
        let marked = fill(&mut file, &mut mark)? && mark == vmu::VMU_ROOT_MARK;
        return Ok(if marked {
            CardFormat::DreamcastVmu
        } else {
            CardFormat::NotACard
        });
    }
    if let Some((offset, format, magic)) = ps1 {
        let mut card_magic = [0u8; 2];
        file.seek(SeekFrom::Start(offset))?;
        let positioned = fill(&mut file, &mut card_magic)?;
        return Ok(
            if positioned && head.starts_with(magic) && &card_magic == b"MC" {
                format
            } else {
                CardFormat::NotACard
            },
        );
    }
    if head.starts_with(PS2_MAGIC) {
        // 528-byte pages when the size only divides that way, or when it
        // divides both ways and the page count is the power of two a card has.
        let raw_pages = length / 528;
        let with_ecc = length.is_multiple_of(528)
            && (!length.is_multiple_of(512) || raw_pages.is_power_of_two());
        return Ok(if with_ecc {
            CardFormat::Ps2WithEcc
        } else {
            CardFormat::Ps2DataOnly
        });
    }
    Ok(CardFormat::NotACard)
}

/// The cards directly inside `folder` (not its sub-folders, except that a
/// PCSX2 folder card is itself a sub-folder). Sorted by path.
pub fn find_cards_in(folder: &Path, emulator: Option<&str>) -> Vec<FoundCard> {
    find_cards_in_where(folder, emulator, &|_| true)
}

/// Like [`find_cards_in`], but lists only a folder, and opens only items in
/// it, that `allowed` says may be read.
pub(crate) fn find_cards_in_where(
    folder: &Path,
    emulator: Option<&str>,
    allowed: &dyn Fn(&Path) -> bool,
) -> Vec<FoundCard> {
    if !allowed(folder) {
        return Vec::new();
    }
    // Listed and opened through the reading check's gate (directly outside
    // a check): a card folder whose storage does not answer holds up nothing.
    let mut cards: Vec<FoundCard> = listed(folder)
        .into_iter()
        .map(|(path, _)| path)
        .filter(|path| allowed(path))
        .filter_map(|path| found(&path, emulator))
        .collect();
    cards.sort_by(|left, right| left.path.cmp(&right.path));
    cards
}

/// The entries of `folder` through the check's gate; none when it cannot be
/// read or did not answer (then the check names it and keeps its saves).
fn listed(folder: &Path) -> Vec<(PathBuf, bool)> {
    match crate::bounded_paths::list_folder(folder) {
        crate::bounded_paths::Looked::Answered(Ok(entries)) => entries,
        _ => Vec::new(),
    }
}

/// The card at `path`, looked at through the check's gate. A card whose
/// drive did not answer or is disconnected is not "no card": its folder is
/// noted for the check, which names it and keeps what was known there.
fn found(path: &Path, emulator: Option<&str>) -> Option<FoundCard> {
    use crate::bounded_paths::{Looked, Storage, note_unreachable};
    let asked = path.to_path_buf();
    let emulator = emulator.map(str::to_string);
    let unreachable = |why| {
        note_unreachable(path.parent().unwrap_or(path), why);
        None
    };
    match crate::bounded_paths::look(path, move || found_directly(&asked, emulator.as_deref())) {
        Looked::NotAnswering => unreachable(Storage::NotAnswering),
        Looked::Answered(Err(why)) => unreachable(why),
        // No card there, while the drive its folder was last on has gone
        // from the mount table (a USB drive pulled out): disconnected, its
        // cards kept; never "no card". Only the table is consulted.
        Looked::Answered(Ok(None))
            if crate::bounded_paths::judged(path.parent().unwrap_or(path), Storage::Missing)
                == Storage::Disconnected =>
        {
            unreachable(Storage::Disconnected)
        }
        Looked::Answered(Ok(card)) => {
            if card.is_some() {
                crate::bounded_paths::note_answered(path.parent().unwrap_or(path));
            }
            card
        }
    }
}

/// The card at `path`, or why its drive could not say.
fn found_directly(
    path: &Path,
    emulator: Option<&str>,
) -> Result<Option<FoundCard>, crate::bounded_paths::Storage> {
    let format = match sniff_format_checked(path) {
        Ok(format) => format,
        Err(error) => {
            let why = crate::bounded_paths::Storage::from_error(&error);
            if why.keeps_last_known() {
                return Err(why);
            }
            CardFormat::NotACard
        }
    };
    Ok((format != CardFormat::NotACard).then(|| FoundCard {
        path: path.to_path_buf(),
        emulator: emulator.map(str::to_string),
        format,
        size_bytes: fs::symlink_metadata(path)
            .ok()
            .filter(|metadata| metadata.is_file())
            .map_or(0, |metadata| metadata.len()),
    }))
}

/// PS1 cards inside an RPCS3 storage folder (`dev_hdd0`): each PS1 Classic
/// keeps its cards in `game/<title id>/USRDIR/SAVEDATA`, and `savedata/vmc`
/// holds shared ones. Looks only in those folders; a folder that is not
/// there is simply skipped.
pub fn find_rpcs3_cards(dev_hdd0: &Path) -> Vec<FoundCard> {
    find_rpcs3_cards_where(dev_hdd0, &|_| true)
}

pub(crate) fn find_rpcs3_cards_where(
    dev_hdd0: &Path,
    allowed: &dyn Fn(&Path) -> bool,
) -> Vec<FoundCard> {
    let cards_in = |folder: &Path| find_cards_in_where(folder, Some("RPCS3"), allowed);
    let mut cards = cards_in(&dev_hdd0.join("savedata/vmc"));
    let games = dev_hdd0.join("game");
    if !allowed(&games) {
        return cards;
    }
    let mut titles: Vec<PathBuf> = listed(&games).into_iter().map(|(path, _)| path).collect();
    titles.sort();
    for title in titles.into_iter().take(4096) {
        cards.extend(cards_in(&title.join("USRDIR/SAVEDATA")));
    }
    cards
}

/// One entry per card file: the same file reached twice (reported by two
/// sources, or through two installs that share a card folder by a link) is
/// listed once, under the path found first. Sorted by path.
pub fn without_duplicates(cards: Vec<FoundCard>) -> Vec<FoundCard> {
    let mut seen = std::collections::HashSet::new();
    let mut unique: Vec<FoundCard> = cards
        .into_iter()
        .filter(|card| {
            let asked = card.path.clone();
            let real = crate::bounded_paths::look(&card.path, move || fs::canonicalize(asked).ok())
                .answered()
                .flatten();
            seen.insert(real.unwrap_or_else(|| card.path.clone()))
        })
        .collect();
    unique.sort_by(|left, right| left.path.cmp(&right.path));
    unique
}

/// The standard save folders of a native install and of the Flatpak of each.
pub(crate) struct StandardFolders {
    pub pcsx2: [PathBuf; 2],
    pub duckstation: [PathBuf; 4],
    pub retroarch: [PathBuf; 2],
    /// Storage folders (`dev_hdd0`).
    pub rpcs3: [PathBuf; 2],
    /// Where Flycast keeps its cards: its data folder, unless its settings
    /// name another; and the RetroArch core's shared cards.
    pub flycast: Vec<PathBuf>,
}

impl StandardFolders {
    /// `allowed` is asked before Flycast's settings file is touched.
    pub fn of(home: &Path, config: &Path, data: &Path, allowed: &dyn Fn(&Path) -> bool) -> Self {
        let flatpak = |app: &str, rest: &str| home.join(".var/app").join(app).join(rest);
        Self {
            pcsx2: [
                config.join("PCSX2/memcards"),
                flatpak("net.pcsx2.PCSX2", "config/PCSX2/memcards"),
            ],
            duckstation: [
                data.join("duckstation/memcards"),
                config.join("duckstation/memcards"),
                flatpak("org.duckstation.DuckStation", "data/duckstation/memcards"),
                flatpak("org.duckstation.DuckStation", "config/duckstation/memcards"),
            ],
            retroarch: [
                config.join("retroarch/saves"),
                flatpak("org.libretro.RetroArch", "config/retroarch/saves"),
            ],
            rpcs3: [
                config.join("rpcs3/dev_hdd0"),
                flatpak("net.rpcs3.RPCS3", "config/rpcs3/dev_hdd0"),
            ],
            flycast: flycast_folders(
                [
                    (config.join("flycast"), data.join("flycast")),
                    (
                        flatpak("org.flycast.Flycast", "config/flycast"),
                        flatpak("org.flycast.Flycast", "data/flycast"),
                    ),
                ],
                [
                    config.join("retroarch/system/dc"),
                    flatpak("org.libretro.RetroArch", "config/retroarch/system/dc"),
                ],
                allowed,
            ),
        }
    }

    pub fn all(self) -> impl Iterator<Item = PathBuf> {
        self.pcsx2
            .into_iter()
            .chain(self.duckstation)
            .chain(self.retroarch)
            .chain(self.rpcs3)
            .chain(self.flycast)
    }
}

/// Flycast's card folders for each install given as (settings, data): the
/// folder `Dreamcast.VMUPath` names, else the data folder. Then the given
/// RetroArch core folders.
fn flycast_folders(
    installs: [(PathBuf, PathBuf); 2],
    core: [PathBuf; 2],
    allowed: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    installs
        .into_iter()
        .map(|(config, data)| {
            let settings = config.join("emu.cfg");
            // Settings on refused (remote or linked-to) storage are never read.
            if allowed(&settings) {
                flycast_vmu_path(&settings)
            } else {
                None
            }
            .unwrap_or(data)
        })
        .chain(core)
        .collect()
}

/// `Dreamcast.VMUPath` from Flycast's `emu.cfg`, when it names an absolute
/// folder.
pub(crate) fn flycast_vmu_path(settings: &Path) -> Option<PathBuf> {
    let asked = settings.to_path_buf();
    crate::bounded_paths::look(settings, move || flycast_vmu_path_directly(&asked))
        .answered()
        .flatten()
}

fn flycast_vmu_path_directly(settings: &Path) -> Option<PathBuf> {
    let metadata = fs::symlink_metadata(settings).ok()?;
    if !metadata.is_file() || metadata.len() > 1024 * 1024 {
        return None;
    }
    let text = fs::read_to_string(settings).ok()?;
    let value = text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "Dreamcast.VMUPath").then(|| value.trim().to_string())
    })?;
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

/// A save-state folder an emulator has not made yet is no problem for a card
/// browser, so it is not reported (a path that is not absolute still is).
fn worth_saying(root: &crate::save_state_orchestration::UnavailableStateRoot) -> bool {
    !(root.reason == crate::save_state_orchestration::PATH_UNAVAILABLE
        && root.path.as_ref().is_none_or(|path| path.is_absolute()))
}

/// Cards in the standard save folders of Flycast, PCSX2, DuckStation,
/// RetroArch and RPCS3, for a native install and for the Flatpak of each. Only these
/// folders are listed; nothing is read beyond each file's header.
pub fn find_cards_in_standard_folders(home: &Path, config: &Path, data: &Path) -> Vec<FoundCard> {
    find_cards_in_standard_folders_where(home, config, data, &|_| true)
}

pub(crate) fn find_cards_in_standard_folders_where(
    home: &Path,
    config: &Path,
    data: &Path,
    allowed: &dyn Fn(&Path) -> bool,
) -> Vec<FoundCard> {
    let find_cards_in =
        |folder: &Path, emulator: Option<&str>| find_cards_in_where(folder, emulator, allowed);
    let folders = StandardFolders::of(home, config, data, allowed);
    let mut cards = Vec::new();
    for folder in folders.pcsx2 {
        cards.extend(find_cards_in(&folder, Some("PCSX2")));
    }
    for folder in folders.duckstation {
        cards.extend(find_cards_in(&folder, Some("DuckStation")));
    }
    for folder in folders.retroarch {
        cards.extend(find_cards_in(&folder, Some("RetroArch")));
        // RetroArch can sort saves into one sub-folder per core or per game
        // folder: look one level down as well, never deeper.
        if !allowed(&folder) {
            continue;
        }
        let mut sub_folders: Vec<PathBuf> = listed(&folder)
            .into_iter()
            .filter(|(_, is_folder)| *is_folder)
            .map(|(path, _)| path)
            .collect();
        sub_folders.sort();
        for sub_folder in sub_folders.into_iter().take(1024) {
            cards.extend(
                find_cards_in(&sub_folder, Some("RetroArch"))
                    .into_iter()
                    .filter(|card| card.format != CardFormat::Pcsx2Folder),
            );
        }
    }
    for folder in folders.rpcs3 {
        cards.extend(find_rpcs3_cards_where(&folder, allowed));
    }
    for folder in folders.flycast {
        let emulator = if folder.ends_with("system/dc") {
            "RetroArch"
        } else {
            "Flycast"
        };
        cards.extend(find_cards_in(&folder, Some(emulator)));
    }
    cards
}

/// The cards in the save folders of the emulators EmuWiz already knows
/// (the same read-only inventory the Saves page uses): PCSX2 and DuckStation
/// memory-card folders, RetroArch saves, RPCS3 PS1 Classics.
pub fn find_configured_cards() -> CardSearch {
    // Where the card search's time goes, part by part (Save Centre: 8.6 s
    // of a 10.5 s check on a large library, 2026-12-23).
    let mut part_at = std::time::Instant::now();
    let mut part = |name: &str, count: usize| {
        let now = std::time::Instant::now();
        log::info!(
            "card search: {name} took {} ms ({count})",
            now.duration_since(part_at).as_millis()
        );
        part_at = now;
    };
    // Only the save locations: no emulator version probes (Save Centre).
    let configured = inventory_configured_save_locations();
    part("save locations read", configured.inventory.records.len());
    let mut cards: Vec<FoundCard> = configured
        .inventory
        .records
        .iter()
        .filter_map(|record| found(&record.path, Some(record.emulator.as_str())))
        .collect();
    part("cards among them", cards.len());
    // The inventory records RPCS3's storage folder (`dev_hdd0`) as one opaque
    // item, so the PS1 cards inside it are looked for here.
    for record in &configured.inventory.records {
        if record.emulator == crate::persistent_state_inventory::StateEmulator::Rpcs3 {
            cards.extend(find_rpcs3_cards(&record.path));
        }
    }
    part("RPCS3 cards", cards.len());
    // The inventory reports an emulator only when it finds exactly one
    // profile for it (for example not when PCSX2 is installed both natively
    // and as a Flatpak). A card browser wants every card, so the emulators'
    // standard folders are also looked in directly.
    // A custom DuckStation card folder that was refused must not be quietly
    // replaced by the default one.
    let duckstation_refused = configured.unavailable.iter().any(|root| {
        root.emulator == crate::persistent_state_inventory::StateEmulator::DuckStation
            && root.reason.contains("memory-card folder was refused")
    });
    if let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
    {
        let from_env = |name: &str, fallback: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| home.join(fallback))
        };
        cards.extend(
            find_cards_in_standard_folders(
                &home,
                &from_env("XDG_CONFIG_HOME", ".config"),
                &from_env("XDG_DATA_HOME", ".local/share"),
            )
            .into_iter()
            .filter(|card| {
                !(duckstation_refused && card.emulator.as_deref() == Some("DuckStation"))
            }),
        );
    }
    // The Saves page also reads every emulator install EmuWiz knows or was
    // pointed at (an AppImage or portable PCSX2 next to a native one, a
    // custom folder). Its search is the most complete, so its cards are
    // listed here too and the two pages agree.
    part("standard folders", cards.len());
    // One read-only search over many files: the mount table is read again
    // every quarter second, not for every file (10 s -> see the log).
    let (found, skipped) = crate::save_library::storage::for_one_search(|| {
        crate::save_library::search_cards(&crate::save_library::SearchRoots::live(
            crate::save_library::storage::Guard::default(),
        ))
    });
    part("emulator installs searched", found.len());
    cards.extend(found);
    let cards = without_duplicates(cards);
    let seen = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| {
            let data = std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| home.join(".local/share"));
            // Backstop (review A1): a look inside that was missed gives up
            // only this part, named; the page keeps the cards seen before.
            match crate::bounded_paths::bounded_job(SEEN_CARDS_JOB, move || {
                super::seen_cards::find_seen_cards(&home, &data)
            }) {
                crate::bounded_paths::Looked::Answered(seen) => seen,
                crate::bounded_paths::Looked::NotAnswering => Vec::new(),
            }
        })
        .unwrap_or_default();
    part("cards seen before", cards.len());
    CardSearch {
        cards,
        seen,
        unavailable: configured
            .unavailable
            .iter()
            .filter(|root| worth_saying(root))
            .map(|root| {
                format!(
                    "{}: {}",
                    root.emulator.as_str(),
                    root.path
                        .as_ref()
                        .map(|path| format!("{} ({})", path.display(), root.reason))
                        .unwrap_or_else(|| root.reason.clone())
                )
            })
            // Cards behind the storage protections are not listed; say so.
            .chain(skipped.iter().map(|folder| {
                format!(
                    "{}: {} ({}; {LOCAL_STORAGE_ONLY}",
                    folder.what,
                    folder.path.display(),
                    folder.because
                )
            }))
            .collect(),
    }
}

#[cfg(test)]
mod vmu_tests {
    use super::*;

    #[test]
    fn a_save_state_folder_that_does_not_exist_yet_is_not_a_card_problem() {
        use crate::persistent_state_inventory::StateEmulator;
        use crate::save_state_orchestration::{PATH_UNAVAILABLE, UnavailableStateRoot};
        let root = |path: &str, reason: &str| UnavailableStateRoot {
            emulator: StateEmulator::Pcsx2,
            profile: None,
            path: Some(PathBuf::from(path)),
            reason: reason.into(),
        };
        assert!(!worth_saying(&root(
            "/home/p/.config/PCSX2/sstates",
            PATH_UNAVAILABLE
        )));
        // A relative path is a real configuration problem; any other reason stays.
        assert!(worth_saying(&root("sstates", PATH_UNAVAILABLE)));
        assert!(worth_saying(&root("/x", "memory-card folder was refused")));
    }

    #[test]
    fn a_vmu_is_not_mistaken_for_a_ps1_card_and_other_files_are_ignored() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(
            folder.path().join("vmu_save_A1.bin"),
            super::super::vmu::tests::test_card(),
        )
        .unwrap();
        fs::write(folder.path().join("blank.bin"), vec![0u8; 131072]).unwrap();
        fs::write(folder.path().join("emu.cfg"), "[config]\n").unwrap();
        let cards = find_cards_in(folder.path(), Some("Flycast"));
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].format, CardFormat::DreamcastVmu);
    }

    #[test]
    fn the_vmu_folder_setting_is_read_and_must_be_absolute() {
        let folder = tempfile::tempdir().unwrap();
        let settings = folder.path().join("emu.cfg");
        fs::write(&settings, "[config]\nDreamcast.VMUPath = /srv/cards\n").unwrap();
        assert_eq!(
            flycast_vmu_path(&settings),
            Some(PathBuf::from("/srv/cards"))
        );
        fs::write(&settings, "[config]\nDreamcast.VMUPath = cards\n").unwrap();
        assert_eq!(flycast_vmu_path(&settings), None);
        fs::write(&settings, "[config]\n").unwrap();
        assert_eq!(flycast_vmu_path(&settings), None);
    }

    #[test]
    fn flycast_settings_on_refused_storage_are_not_read() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config");
        let data = home.path().join("data");
        fs::create_dir_all(config.join("flycast")).unwrap();
        fs::write(
            config.join("flycast/emu.cfg"),
            "[config]\nDreamcast.VMUPath = /srv/cards\n",
        )
        .unwrap();
        let asked = std::cell::RefCell::new(Vec::new());
        let refuse_settings = |path: &Path| {
            asked.borrow_mut().push(path.to_path_buf());
            path.file_name().is_none_or(|name| name != "emu.cfg")
        };
        let folders = StandardFolders::of(home.path(), &config, &data, &refuse_settings);
        assert!(asked.borrow().contains(&config.join("flycast/emu.cfg")));
        assert!(!folders.flycast.contains(&PathBuf::from("/srv/cards")));
        assert!(folders.flycast.contains(&data.join("flycast")));
        let folders = StandardFolders::of(home.path(), &config, &data, &|_| true);
        assert!(folders.flycast.contains(&PathBuf::from("/srv/cards")));
    }
}

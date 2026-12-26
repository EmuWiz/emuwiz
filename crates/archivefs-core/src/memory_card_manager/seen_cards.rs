//! Memory cards of consoles EmuWiz cannot open yet, found only so the
//! Memory Cards page can show them (with their picture and a plain note)
//! instead of leaving them out. Nothing is read beyond a file's size, and
//! nothing is ever written.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// GameCube card sizes: the block counts the console and Dolphin use.
const GAMECUBE_SIZES: [(u64, u32); 6] = [
    (524_288, 59),
    (1_048_576, 123),
    (2_097_152, 251),
    (4_194_304, 507),
    (8_388_608, 1019),
    (16_777_216, 2043),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SeenDevice {
    GameCube {
        blocks: u32,
    },
    /// Dolphin's folder card: one `.gci` file per save.
    GameCubeFolder {
        saves: u32,
    },
    /// Controller Pak data inside an emulator save.
    N64Pak {
        notes: u32,
    },
}

impl SeenDevice {
    /// The text shown beside the picture.
    pub fn label(self) -> String {
        match self {
            Self::GameCube { blocks } => format!("GameCube memory card, {blocks} blocks"),
            Self::GameCubeFolder { saves } => {
                format!("GameCube memory card (a folder of {saves} saves)")
            }
            Self::N64Pak { notes } => format!("Nintendo 64 Controller Pak, {notes} notes"),
        }
    }

    /// What EmuWiz does not do yet, and what is planned, in one line.
    pub fn plan(self) -> &'static str {
        match self {
            Self::N64Pak { .. } => {
                "EmuWiz can see this Controller Pak data but cannot open it yet. Planned: list \
                 the notes with their names, and back them up."
            }
            Self::GameCube { .. } | Self::GameCubeFolder { .. } => {
                "EmuWiz can see this card but cannot open it yet. Planned: list the saves on it \
                 and back it up, as for PlayStation and PlayStation 2 cards."
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SeenCard {
    pub path: PathBuf,
    pub emulator: &'static str,
    pub device: SeenDevice,
    pub size_bytes: u64,
    /// The saves on it, read from its first five blocks (read only), when
    /// the file reads as a GameCube card.
    pub contents: Option<super::gamecube::GcCard>,
    /// One plain line per save on it ("Eternal Darkness (GEDE), 3 blocks").
    pub lines: Vec<String>,
}

fn gc_line(save: &super::gamecube::GcSave) -> String {
    format!("{} ({}), {} blocks", save.name, save.game_code, save.blocks)
}

fn read_start(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = vec![0u8; super::gamecube::FILESYSTEM_BYTES];
    fs::File::open(path).ok()?.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

/// Whether a folder to search answers (through the search's gate; directly
/// outside one). One on a drive that does not answer, or whose drive is
/// gone, is named as such and not read (review A1: a link or mount onto a
/// silent share held Save Centre and Memory cards).
fn folder_answers(folder: &Path) -> bool {
    use crate::bounded_paths::Storage;
    match crate::bounded_paths::storage_of(folder) {
        why @ (Storage::NotAnswering | Storage::Disconnected) => {
            crate::bounded_paths::note_unreachable(folder, why);
            false
        }
        _ => true,
    }
}

/// A card file's device, from its size alone (`None`: not a card size).
pub fn gamecube_card(size_bytes: u64) -> Option<SeenDevice> {
    GAMECUBE_SIZES
        .iter()
        .find(|(size, _)| *size == size_bytes)
        .map(|(_, blocks)| SeenDevice::GameCube { blocks: *blocks })
}

/// Dolphin's GameCube cards (`.raw`, `.gcp`) in its `GC` folder, native and
/// Flatpak. Plain files only (no links), at most 256 looked at.
pub fn find_seen_cards(home: &Path, data: &Path) -> Vec<SeenCard> {
    let folders = [
        data.join("dolphin-emu/GC"),
        home.join(".var/app/org.DolphinEmu.dolphin-emu/data/dolphin-emu/GC"),
    ];
    let mut found = Vec::new();
    for folder in folders {
        if !folder_answers(&folder) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        files.sort();
        for path in files.into_iter().take(256) {
            let wanted = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("raw") || e.eq_ignore_ascii_case("gcp"));
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !wanted || !meta.is_file() {
                continue;
            }
            if let Some(device) = gamecube_card(meta.len()) {
                let contents = read_start(&path).and_then(|b| super::gamecube::read(&b));
                let lines = contents
                    .iter()
                    .flat_map(|card| card.saves.iter().map(gc_line))
                    .collect();
                found.push(SeenCard {
                    contents,
                    lines,
                    path,
                    emulator: "Dolphin",
                    device,
                    size_bytes: meta.len(),
                });
            }
        }
    }
    found.dedup_by(|a, b| a.path == b.path);
    found.extend(find_folder_cards(home, data));
    found.extend(find_n64_paks(home));
    found
}

/// N64 Controller Paks held inside RetroArch saves (`.srm` with four paks):
/// listed only when a pak actually holds notes, so blank ones add no rows.
fn find_n64_paks(home: &Path) -> Vec<SeenCard> {
    let folders = [
        home.join(".config/retroarch/saves"),
        home.join(".var/app/org.libretro.RetroArch/config/retroarch/saves"),
    ];
    let mut found = Vec::new();
    for folder in folders {
        if !folder_answers(&folder) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        files.sort();
        for path in files.into_iter().take(4096) {
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let sized = meta.len() == 0x48800 || meta.len() == 4 * super::n64_pak::PAK_BYTES as u64;
            let named = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("srm") || e.eq_ignore_ascii_case("mpk"));
            if !meta.is_file() || !sized || !named {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let notes: Vec<_> = super::n64_pak::read_banks(&bytes)
                .into_iter()
                .flat_map(|pak| pak.notes)
                .collect();
            if notes.is_empty() {
                continue;
            }
            found.push(SeenCard {
                path,
                emulator: "RetroArch",
                device: SeenDevice::N64Pak {
                    notes: notes.len() as u32,
                },
                size_bytes: meta.len(),
                contents: None,
                lines: notes
                    .iter()
                    .map(|n| format!("{} ({}), {} pages", n.name, n.game_code, n.pages))
                    .collect(),
            });
        }
    }
    found
}

/// Dolphin's folder cards: `GC/<region>/Card A` (or `Card B`) holding one
/// `.gci` file per save. Only files whose size matches their own entry count.
fn find_folder_cards(home: &Path, data: &Path) -> Vec<SeenCard> {
    let roots = [
        data.join("dolphin-emu/GC"),
        home.join(".var/app/org.DolphinEmu.dolphin-emu/data/dolphin-emu/GC"),
    ];
    let mut found = Vec::new();
    for root in roots {
        if !folder_answers(&root) {
            continue;
        }
        let Ok(regions) = fs::read_dir(&root) else {
            continue;
        };
        let mut regions: Vec<PathBuf> = regions.flatten().map(|e| e.path()).collect();
        regions.sort();
        for region in regions.into_iter().take(16) {
            for slot in ["Card A", "Card B"] {
                let folder = region.join(slot);
                let Ok(meta) = fs::symlink_metadata(&folder) else {
                    continue;
                };
                if !meta.is_dir() {
                    continue;
                }
                let mut saves = Vec::new();
                let mut size = 0u64;
                let mut files: Vec<PathBuf> = fs::read_dir(&folder)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .collect();
                files.sort();
                for file in files.into_iter().take(256) {
                    let is_gci = file
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("gci"));
                    let Ok(meta) = fs::symlink_metadata(&file) else {
                        continue;
                    };
                    if !is_gci || !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
                        continue;
                    }
                    if let Some(save) = fs::read(&file)
                        .ok()
                        .and_then(|bytes| super::gamecube::read_gci(&bytes))
                    {
                        size += meta.len();
                        saves.push(save);
                    }
                }
                if saves.is_empty() {
                    continue;
                }
                found.push(SeenCard {
                    path: folder,
                    emulator: "Dolphin",
                    device: SeenDevice::GameCubeFolder {
                        saves: saves.len() as u32,
                    },
                    size_bytes: size,
                    contents: None,
                    lines: saves.iter().map(gc_line).collect(),
                });
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gamecube_sizes_give_their_block_counts() {
        assert_eq!(
            gamecube_card(2_097_152),
            Some(SeenDevice::GameCube { blocks: 251 })
        );
        assert_eq!(
            gamecube_card(524_288),
            Some(SeenDevice::GameCube { blocks: 59 })
        );
        assert_eq!(
            gamecube_card(8_388_608),
            Some(SeenDevice::GameCube { blocks: 1019 })
        );
        assert_eq!(gamecube_card(131_072), None);
        assert_eq!(gamecube_card(0), None);
        assert!(SeenDevice::GameCube { blocks: 251 }.label().contains("251"));
        assert!(
            SeenDevice::GameCube { blocks: 251 }
                .plan()
                .contains("cannot open it yet")
        );
    }

    #[test]
    fn only_card_sized_raw_and_gcp_files_in_the_dolphin_folder_are_listed() {
        let home = tempfile::tempdir().unwrap();
        let gc = home.path().join("data/dolphin-emu/GC");
        fs::create_dir_all(&gc).unwrap();
        fs::write(gc.join("MemoryCardA.USA.raw"), vec![0u8; 2_097_152]).unwrap();
        fs::write(gc.join("small.raw"), vec![0u8; 1000]).unwrap();
        fs::write(gc.join("notes.txt"), vec![0u8; 524_288]).unwrap();
        std::os::unix::fs::symlink(gc.join("MemoryCardA.USA.raw"), gc.join("link.raw")).unwrap();
        let found = find_seen_cards(home.path(), &home.path().join("data"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].device, SeenDevice::GameCube { blocks: 251 });
        assert!(found[0].path.ends_with("MemoryCardA.USA.raw"));
        // Zeros are not a card the reader understands: listed, not read.
        assert!(found[0].contents.is_none());
    }

    #[test]
    fn a_card_built_from_the_layout_shows_its_saves() {
        let home = tempfile::tempdir().unwrap();
        let gc = home.path().join("data/dolphin-emu/GC");
        fs::create_dir_all(&gc).unwrap();
        let card = super::super::gamecube::tests::fixture(16, &[("GALE", "Smash", 5, 3)]);
        fs::write(gc.join("A.raw"), card).unwrap();
        let found = find_seen_cards(home.path(), &home.path().join("data"));
        let contents = found[0].contents.as_ref().expect("read");
        assert_eq!(contents.saves.len(), 1);
        assert!(contents.problems.is_empty());
    }

    #[test]
    fn a_dolphin_folder_card_is_listed_with_its_save_count() {
        let home = tempfile::tempdir().unwrap();
        let card = home.path().join("data/dolphin-emu/GC/USA/Card A");
        fs::create_dir_all(&card).unwrap();
        let mut gci = vec![0u8; 0x40 + 0x2000];
        gci[..4].copy_from_slice(b"GEDE");
        gci[6] = 0xFF;
        gci[0x38..0x3A].copy_from_slice(&1u16.to_be_bytes());
        fs::write(card.join("01-GEDE-Save.gci"), &gci).unwrap();
        fs::write(card.join("junk.gci"), b"not a save").unwrap();
        let found = find_seen_cards(home.path(), &home.path().join("data"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].device, SeenDevice::GameCubeFolder { saves: 1 });
        assert!(found[0].path.ends_with("Card A"));
    }

    #[test]
    fn an_emulator_save_with_pak_notes_lists_them_and_blank_ones_are_left_out() {
        let home = tempfile::tempdir().unwrap();
        let saves = home.path().join(".config/retroarch/saves");
        fs::create_dir_all(&saves).unwrap();
        let mut with_notes = vec![0u8; 0x48800];
        let pak = super::super::n64_pak::tests::fixture(&[("NSME", "MARIO", 5, 2)]);
        with_notes[0x800..0x800 + pak.len()].copy_from_slice(&pak);
        fs::write(saves.join("Game.srm"), &with_notes).unwrap();
        let mut blank = vec![0u8; 0x48800];
        let empty = super::super::n64_pak::tests::fixture(&[]);
        blank[0x800..0x800 + empty.len()].copy_from_slice(&empty);
        fs::write(saves.join("Blank.srm"), &blank).unwrap();
        let found = find_seen_cards(home.path(), &home.path().join("data"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].device, SeenDevice::N64Pak { notes: 1 });
        assert_eq!(found[0].lines, vec!["MARIO (NSME), 2 pages".to_string()]);
    }

    /// Review A1: Dolphin's and RetroArch's folders on a drive that does
    /// not answer (a link or mount onto a silent share) are named and not
    /// read; the search does not wait for them.
    #[test]
    fn folders_on_a_silent_drive_are_named_not_read() {
        use crate::bounded_paths::{PathGate, Storage, with_gate};
        use crate::repair::duplicate_storage::StorageMap;
        use std::time::{Duration, Instant};
        let gate = std::sync::Arc::new(PathGate::with(
            StorageMap::from_mountinfo(
                "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:57 / /net-seen-silent-test rw - nfs4 a:/x rw\n",
            ),
            Duration::from_millis(200),
            Duration::MAX,
        ));
        let (release, held) = std::sync::mpsc::channel::<()>();
        let _ = gate.ask(Path::new("/net-seen-silent-test/x"), move || {
            held.recv().is_ok()
        });
        let home = Path::new("/net-seen-silent-test/home");
        let started = Instant::now();
        let found = with_gate(&gate, || find_seen_cards(home, &home.join(".local/share")));
        assert!(started.elapsed() < Duration::from_secs(2), "held up");
        assert!(found.is_empty());
        let noted = gate.not_answering();
        for folder in [
            home.join(".local/share/dolphin-emu/GC"),
            home.join(".config/retroarch/saves"),
        ] {
            assert!(
                noted.contains(&(folder.clone(), Storage::NotAnswering)),
                "{folder:?} not named: {noted:?}"
            );
        }
        let _ = release.send(());
    }
}

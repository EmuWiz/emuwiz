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
    GameCube { blocks: u32 },
}

impl SeenDevice {
    /// The text shown beside the picture.
    pub fn label(self) -> String {
        match self {
            Self::GameCube { blocks } => format!("GameCube memory card, {blocks} blocks"),
        }
    }

    /// What EmuWiz does not do yet, and what is planned, in one line.
    pub fn plan(self) -> &'static str {
        match self {
            Self::GameCube { .. } => {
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
}

fn read_start(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = vec![0u8; super::gamecube::FILESYSTEM_BYTES];
    fs::File::open(path).ok()?.read_exact(&mut bytes).ok()?;
    Some(bytes)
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
                found.push(SeenCard {
                    contents,
                    path,
                    emulator: "Dolphin",
                    device,
                    size_bytes: meta.len(),
                });
            }
        }
    }
    found.dedup_by(|a, b| a.path == b.path);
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
}

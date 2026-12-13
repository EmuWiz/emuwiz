//! Small made-up games in the AGI layout; no real game data.

use super::super::line_endings::copied_as_text;
use super::*;

/// A game whose index entries hold `0A` and `0D` as ordinary bytes.
pub(in super::super) struct Made {
    pub(in super::super) files: BTreeMap<String, Vec<u8>>,
}

impl Made {
    pub(in super::super) fn write(&self, folder: &Path) {
        std::fs::create_dir_all(folder).unwrap();
        for (name, bytes) in &self.files {
            std::fs::write(folder.join(name), bytes).unwrap();
        }
    }

    /// As a text-mode copy would have left it.
    pub(in super::super) fn damaged(&self) -> Self {
        let files = self
            .files
            .iter()
            .map(|(name, bytes)| {
                let bytes = if name.contains('.') {
                    bytes.clone()
                } else {
                    copied_as_text(bytes)
                };
                (name.clone(), bytes)
            })
            .collect();
        Self { files }
    }
}

fn logic(messages: &[&str], enciphered: bool) -> Vec<u8> {
    let mut data = vec![1, 0, 0, messages.len() as u8, 0, 0];
    data.extend(std::iter::repeat_n(0, messages.len() * 2));
    let text = messages.join("\0");
    data.extend(text.bytes().enumerate().map(|(at, byte)| {
        if enciphered {
            agi_objects::cipher(byte, at)
        } else {
            byte
        }
    }));
    data
}

/// Places a resource at `offset` of volume 0.
fn put(volume: &mut Vec<u8>, offset: usize, data: &[u8], combined: bool) {
    let size = (data.len() as u16).to_le_bytes();
    let mut resource = vec![0x12, 0x34, 0];
    resource.extend(size);
    if combined {
        resource.extend(size);
    }
    resource.extend(data);
    let end = offset + resource.len();
    if volume.len() < end {
        volume.resize(end, 0xEE);
    }
    volume[offset..end].copy_from_slice(&resource);
}

fn index(offsets: &[Option<usize>]) -> Vec<u8> {
    offsets
        .iter()
        .flat_map(|offset| match offset {
            Some(at) => [(at >> 16) as u8, (at >> 8) as u8, *at as u8],
            None => [0xff; 3],
        })
        .collect()
}

pub(in super::super) fn objects(names: &[(&str, u8)]) -> Vec<u8> {
    let mut plain = ((names.len() * 3) as u16).to_le_bytes().to_vec();
    plain.push(16);
    let mut at = names.len() * 3;
    for (name, room) in names {
        plain.extend((at as u16).to_le_bytes());
        plain.push(*room);
        at += name.len() + 1;
    }
    for (name, _) in names {
        plain.extend(name.bytes());
        plain.push(0);
    }
    plain
        .iter()
        .enumerate()
        .map(|(at, byte)| agi_objects::cipher(*byte, at))
        .collect()
}

const NAMES: [(&str, u8); 8] = [
    ("?", 0),
    ("Necklace", 1),
    ("Bracelet", 2),
    ("Empty Bottle", 0),
    ("Chicken Soup", 255),
    ("Trick Cane", 1),
    ("Marked Money", 2),
    ("Pocket Knife", 0),
];
const TALK: [&str; 3] = [
    "You see a necklace and a bracelet.",
    "The empty bottle smells of chicken soup.",
    "A trick cane, marked money and a pocket knife.",
];

pub(in super::super) fn separate() -> Made {
    let mut volume = Vec::new();
    let talk = logic(&TALK, true);
    put(&mut volume, 0x0000, &talk, false);
    put(&mut volume, 0x0a0d, b"room one", false);
    put(&mut volume, 0x0d20, b"room two", false);
    put(&mut volume, 0x210a, b"picture", false);
    put(&mut volume, 0x1d0a, b"view", false);
    put(&mut volume, 0x300d, b"view two", false);
    let mut pictures = index(&[Some(0x210a), None]);
    pictures.extend([0xff; 30]);
    Made {
        files: BTreeMap::from([
            (
                "LOGDIR".into(),
                index(&[Some(0), Some(0x0a0d), Some(0x0d20), None]),
            ),
            ("PICDIR".into(), pictures),
            (
                "VIEWDIR".into(),
                index(&[Some(0x1d0a), Some(0x300d), None, Some(0x210a)]),
            ),
            ("SNDDIR".into(), index(&[None, None])),
            ("OBJECT".into(), objects(&NAMES)),
            ("VOL.0".into(), volume),
            ("WORDS.TOK".into(), vec![0; 52]),
        ]),
    }
}

fn combined() -> Made {
    let mut volume = Vec::new();
    put(&mut volume, 0x0000, &logic(&TALK, true), true);
    put(&mut volume, 0x0a0d, b"room one", true);
    put(&mut volume, 0x0d20, b"room two", true);
    put(&mut volume, 0x210a, b"picture", true);
    let logics = index(&[Some(0), Some(0x0a0d), Some(0x0d20)]);
    let pictures = index(&[Some(0x210a), None]);
    let views = index(&[None, Some(0x210a), None]);
    let sounds = index(&[None, None]);
    let mut header = Vec::new();
    let mut at = 8;
    for part in [&logics, &pictures, &views, &sounds] {
        header.extend((at as u16).to_le_bytes());
        at += part.len();
    }
    Made {
        files: BTreeMap::from([
            (
                "XXDIR".into(),
                [header, logics, pictures, views, sounds].concat(),
            ),
            ("OBJECT".into(), objects(&NAMES)),
            ("XXVOL.0".into(), volume),
        ]),
    }
}

fn rebuilt_as_before(game: &Made) {
    let folder = tempfile::tempdir().unwrap();
    let damaged = game.damaged();
    damaged.write(folder.path());
    let rebuilt = rebuild(folder.path());
    let changed: Vec<&String> = game
        .files
        .keys()
        .filter(|name| damaged.files[*name] != game.files[*name])
        .collect();
    assert!(changed.len() >= 2, "{changed:?}");
    assert_eq!(rebuilt.len(), changed.len());
    for file in &rebuilt {
        assert_eq!(file.bytes, game.files[&file.name], "{}", file.name);
        assert!(file.certain, "{}", file.name);
    }
    assert!(
        rebuilt
            .iter()
            .any(|file| file.main && file.proven && file.unique)
    );
}

#[test]
fn every_small_file_is_rebuilt_byte_for_byte() {
    rebuilt_as_before(&separate());
}

#[test]
fn a_combined_index_is_rebuilt_byte_for_byte() {
    rebuilt_as_before(&combined());
}

#[test]
fn a_healthy_game_has_nothing_to_rebuild() {
    let folder = tempfile::tempdir().unwrap();
    separate().write(folder.path());
    assert!(rebuild(folder.path()).is_empty());
}

#[test]
fn an_entry_that_leads_somewhere_either_way_is_not_certain() {
    let mut game = separate();
    // Both 210A and 210D now hold a resource.
    let volume = game.files.get_mut("VOL.0").unwrap();
    put(volume, 0x210a, b"", false);
    volume[0x210d..0x2112].copy_from_slice(&[0x12, 0x34, 0, 0, 0]);
    volume[0x210a..0x210f].copy_from_slice(&[0x12, 0x34, 0, 0x12, 0x34]);
    volume.resize(0x9000, 0);
    let folder = tempfile::tempdir().unwrap();
    game.damaged().write(folder.path());
    let rebuilt = rebuild(folder.path());
    let pictures = rebuilt.iter().find(|file| file.name == "PICDIR").unwrap();
    assert!(!pictures.unique && !pictures.certain);
}

#[test]
fn an_item_is_named_with_words_the_game_uses() {
    // `d` and `c` swap when a line ending is read as its other half.
    let names: Vec<(String, u8)> = ["One Keycard", "Two Keycards", "Three Keycards"]
        .iter()
        .chain(&["Four Keycards", "Five Keycards", "Six Keycards"])
        .chain(&["Seven Keycards", "Eight Keycards", "Nine Keycards"])
        .map(|name| ((*name).to_owned(), 0))
        .collect();
    let names: Vec<(&str, u8)> = names.iter().map(|(n, room)| (n.as_str(), *room)).collect();
    let healthy = objects(&names);
    let found = symbols(&copied_as_text(&healthy)).unwrap();
    assert!(pairs(&found) > 0);
    let nothing = BTreeSet::new;
    let read = agi_objects::rebuild(&found, &BTreeSet::new(), &nothing).unwrap();
    assert_eq!(read.bytes, healthy);
    assert!(read.certain);
}

#[test]
fn compressed_messages_are_read() {
    // 9-bit codes: start, A, B, then the pair just made, then end.
    let codes = [256_u32, 65, 66, 258, 257];
    let mut packed = Vec::new();
    let (mut bits, mut held) = (0_u32, 0);
    for code in codes {
        bits |= code << held;
        held += 9;
        while held >= 8 {
            packed.push(bits as u8);
            bits >>= 8;
            held -= 8;
        }
    }
    packed.push(bits as u8);
    assert_eq!(unpack(&packed, 4), b"ABAB");
}

/// `EMUWIZ_AGI_GAMES=<folder of copies> EMUWIZ_AGI_FIXED=<folder of results>`:
/// compares with copies rebuilt by other means. Reads only.
#[test]
#[ignore = "by hand, on copies of real games"]
fn by_hand() {
    let games = PathBuf::from(std::env::var_os("EMUWIZ_AGI_GAMES").unwrap());
    let fixed = std::env::var_os("EMUWIZ_AGI_FIXED").map(PathBuf::from);
    let mut folders: Vec<_> = std::fs::read_dir(games).unwrap().flatten().collect();
    folders.sort_by_key(std::fs::DirEntry::file_name);
    for folder in folders {
        println!("{}", folder.file_name().display());
        for file in rebuild(&folder.path()) {
            let same = fixed
                .as_ref()
                .and_then(|fixed| {
                    std::fs::read(fixed.join(folder.file_name()).join(&file.name)).ok()
                })
                .map(|other| other == file.bytes);
            println!(
                "  {:8} proven {} certain {} unique {} same as reference {same:?}",
                file.name, file.proven, file.certain, file.unique
            );
        }
    }
}

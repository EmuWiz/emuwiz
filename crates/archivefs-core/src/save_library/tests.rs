//! Synthetic saves in temporary folders only.

use super::associate::*;
use super::preserve::*;
use super::states::{Slot, screenshot};
use super::*;
use crate::memory_card_manager::sha256_hex;
use crate::memory_card_manager::tests::{icon_sys, ps1_card, ps1_save};
use std::io::Write;
use std::os::unix::fs::symlink;

/// A DuckStation state: header, game path, screenshot.
pub(super) fn duckstation_state(
    title: &str,
    serial: &str,
    game: &str,
    compression: u32,
    stored: &[u8],
    (width, height): (u32, u32),
) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend(0x4343_5544u32.to_le_bytes());
    bytes.extend(94u32.to_le_bytes());
    let mut field = title.as_bytes().to_vec();
    field.resize(128, 0);
    bytes.extend(&field);
    let mut field = serial.as_bytes().to_vec();
    field.resize(32, 0);
    bytes.extend(&field);
    let path_at = 224u32;
    let shot_at = path_at + game.len() as u32;
    for word in [
        game.len() as u32,
        path_at,
        0,
        compression,
        width,
        height,
        stored.len() as u32,
        shot_at,
        2,
        0,
        0,
        0,
        0,
        0,
    ] {
        bytes.extend(word.to_le_bytes());
    }
    assert_eq!(bytes.len(), 224);
    bytes.extend(game.as_bytes());
    bytes.extend(stored);
    bytes
}

/// A PCSX2 state: a ZIP with a version record and, perhaps, a screenshot.
fn pcsx2_state(path: &Path, picture: Option<(u32, u32)>) {
    let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer
        .start_file("PCSX2 Savestate Version.id", stored)
        .unwrap();
    writer.write_all(&[0; 4]).unwrap();
    if let Some((width, height)) = picture {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(width, height, image::Rgba([200, 10, 20, 0]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        writer.start_file("Screenshot.png", stored).unwrap();
        writer.write_all(png.get_ref()).unwrap();
    }
    writer.finish().unwrap();
}

struct World {
    dir: tempfile::TempDir,
    roots: SearchRoots,
}

impl World {
    fn path(&self, rest: &str) -> PathBuf {
        self.dir.path().join(rest)
    }

    fn write(&self, rest: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path(rest);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    /// Every file under the emulators' folders, with its content.
    fn originals(&self) -> BTreeMap<PathBuf, String> {
        fn walk(folder: &Path, out: &mut BTreeMap<PathBuf, String>) {
            for entry in fs::read_dir(folder).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    let meta = fs::metadata(&path).unwrap();
                    out.insert(
                        path.clone(),
                        format!(
                            "{} {} {}",
                            sha256_hex(&fs::read(&path).unwrap()),
                            meta.mtime_nsec(),
                            meta.ino()
                        ),
                    );
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.path("emulators"), &mut out);
        out
    }
}

/// Two DuckStation installs (one with folders set in its settings), one PCSX2
/// with a moved state folder and a folder card, and a RetroArch PS1 card.
fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("emulators");
    let world = World {
        roots: SearchRoots {
            profiles: vec![
                EmulatorProfile {
                    emulator: StateEmulator::DuckStation,
                    root: root.join("duck-portable"),
                },
                EmulatorProfile {
                    emulator: StateEmulator::DuckStation,
                    root: root.join("duck-custom"),
                },
                EmulatorProfile {
                    emulator: StateEmulator::Pcsx2,
                    root: root.join("pcsx2"),
                },
                EmulatorProfile {
                    emulator: StateEmulator::Pcsx2,
                    root: root.join("not-installed"),
                },
            ],
            standard: Some((
                root.join("home"),
                root.join("home/.config"),
                root.join("home/.local/share"),
            )),
            game_indexes: vec![dir.path().join("GameIndex.yaml")],
            retroarch_configs: vec![root.join("home/.config/retroarch")],
            ..SearchRoots::default()
        },
        dir,
    };
    world.write(
        "emulators/duck-portable/memcards/Star Racer (Europe)_1.mcd",
        &ps1_card(&[ps1_save("BESLES-03784STAR", 1, "STAR RACER A")]),
    );
    world.write(
        "emulators/duck-portable/savestates/SLES-03784_resume.sav",
        &duckstation_state(
            "Star Racer",
            "SLES-03784",
            "/games/psx/Star Racer (EU).chd",
            0,
            &[9; 16],
            (2, 2),
        ),
    );
    world.write(
        "emulators/duck-custom/settings.ini",
        b"[MemoryCards]\nDirectory = my cards\n[Folders]\nSaveStates = my states\n",
    );
    world.write(
        "emulators/duck-custom/my cards/shared.mcd",
        &ps1_card(&[ps1_save("BASLUS-00594SAVE", 2, "OTHER GAME")]),
    );
    world.write(
        "emulators/duck-custom/my states/SLUS-00594_3.sav",
        &duckstation_state("Other Game", "SLUS-00594", "", 0, &[], (0, 0)),
    );
    // Ignored: DuckStation is told to use other folders here.
    world.write(
        "emulators/duck-custom/memcards/old.mcd",
        &ps1_card(&[ps1_save("BASLUS-00001OLD", 1, "OLD")]),
    );
    world.write(
        "emulators/pcsx2/inis/PCSX2.ini",
        b"[Folders]\nSavestates = moved/states\nMemoryCards = memcards\n",
    );
    let states = world.path("emulators/pcsx2/moved/states");
    fs::create_dir_all(&states).unwrap();
    pcsx2_state(&states.join("SLUS-20915 (AA31B5BF).01.p2s"), Some((64, 48)));
    pcsx2_state(&states.join("SLUS-20915 (AA31B5BF).01.p2s.backup"), None);
    pcsx2_state(&states.join("SLUS-20915 (AA31B5BF).resume.p2s"), None);
    world.write("emulators/pcsx2/moved/states/broken.p2s", b"not a zip");
    world.write(
        "emulators/pcsx2/memcards/Folder.ps2/_pcsx2_superblock",
        b"superblock",
    );
    world.write(
        "emulators/pcsx2/memcards/Folder.ps2/BASLUS-20915SNAKE/icon.sys",
        &icon_sys("SNAKE", 0),
    );
    world.write(
        "emulators/pcsx2/memcards/Folder.ps2/BASLUS-20915SNAKE/data",
        &[7; 3000],
    );
    world.write(
        "emulators/home/.config/retroarch/saves/Star Racer (EU).srm",
        &ps1_card(&[ps1_save("BESLES-03784STAR", 1, "STAR RACER B")]),
    );
    world.write(
        "GameIndex.yaml",
        b"# comment\nSLUS-20914:\n  name: \"Wrong\"\nSLUS-20915:\n  name: \"Snake Game 3\"\n  region: \"NTSC-U\"\n",
    );
    world
}

fn game<'a>(games: &'a [GameSaves], code: &str) -> &'a GameSaves {
    games
        .iter()
        .find(|game| game.product_code.as_deref() == Some(code))
        .unwrap_or_else(|| panic!("no group for {code}: {games:#?}"))
}

#[test]
fn finds_saves_and_states_of_every_install_where_its_settings_say() {
    let world = world();
    let before = world.originals();
    let library = load(&world.roots);
    let games = by_game(&library);

    let star = game(&games, "SLES-03784");
    // DuckStation card, RetroArch card and the state, in one place.
    assert_eq!(star.entries.len(), 3);
    assert_eq!(star.title, "Star Racer");
    let emulators: BTreeSet<&str> = star
        .entries
        .iter()
        .map(|at| library.entries[*at].emulator.as_str())
        .collect();
    assert_eq!(emulators, BTreeSet::from(["DuckStation", "RetroArch"]));
    let state = star
        .entries
        .iter()
        .map(|at| &library.entries[*at])
        .find(|entry| entry.is_state())
        .unwrap();
    assert_eq!(
        state.kind,
        EntryKind::State {
            slot: Slot::Resume,
            version: Some(94),
            game_file: Some(PathBuf::from("/games/psx/Star Racer (EU).chd")),
        }
    );

    assert_eq!(game(&games, "SLUS-00594").entries.len(), 2);
    assert!(
        !games
            .iter()
            .any(|game| game.product_code.as_deref() == Some("SLUS-00001")),
        "a folder the install does not use was read"
    );
    let snake = game(&games, "SLUS-20915");
    assert_eq!(snake.title, "Snake Game 3");
    let labels: Vec<String> = snake
        .entries
        .iter()
        .filter_map(|at| match &library.entries[*at].kind {
            EntryKind::State { slot, .. } => Some(slot.label()),
            EntryKind::CardSave { .. } => None,
        })
        .collect();
    assert_eq!(snake.entries.len(), 4);
    for expected in ["Slot 1", "Slot 1 (previous)", "Resume point"] {
        assert!(labels.iter().any(|label| label == expected), "{labels:?}");
    }
    assert!(
        library
            .problems
            .iter()
            .any(|problem| problem.contains("broken.p2s")),
        "{:?}",
        library.problems
    );
    assert_eq!(world.originals(), before);
}

#[test]
fn empty_and_missing_folders_are_ordinary() {
    let dir = tempfile::tempdir().unwrap();
    for folder in ["duck/memcards", "duck/savestates"] {
        fs::create_dir_all(dir.path().join(folder)).unwrap();
    }
    let library = load(&SearchRoots {
        profiles: [StateEmulator::DuckStation, StateEmulator::Pcsx2]
            .into_iter()
            .zip(["duck", "absent"])
            .map(|(emulator, name)| EmulatorProfile {
                emulator,
                root: dir.path().join(name),
            })
            .collect(),
        ..SearchRoots::default()
    });
    assert!(library.entries.is_empty() && library.problems.is_empty());
}

#[test]
fn a_portable_install_is_found_through_its_launcher_link() {
    let dir = tempfile::tempdir().unwrap();
    let install = dir.path().join("Apps/Duck");
    fs::create_dir_all(&install).unwrap();
    fs::write(install.join("Duck.AppImage"), b"").unwrap();
    let launcher = dir.path().join("duckstation");
    symlink(install.join("Duck.AppImage"), &launcher).unwrap();
    let guard = Guard::default();
    assert_eq!(portable_folder(&launcher, "portable.txt", &guard), None);
    fs::write(install.join("portable.txt"), b"").unwrap();
    assert_eq!(
        portable_folder(&launcher, "portable.txt", &guard),
        Some(fs::canonicalize(&install).unwrap())
    );
}

#[test]
fn screenshots_are_read_and_damage_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    let duck = StateEmulator::DuckStation;
    let pixels: Vec<u8> = (0..16).collect();
    let mut opaque = pixels.clone();
    opaque.chunks_exact_mut(4).for_each(|pixel| pixel[3] = 255);

    let zstd = zstd::encode_all(&pixels[..], 1).unwrap();
    let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    zlib.write_all(&pixels).unwrap();
    let zlib = zlib.finish().unwrap();
    for (name, kind, stored) in [
        ("plain", 0, &pixels),
        ("zlib", 1, &zlib),
        ("zstd", 2, &zstd),
    ] {
        let path = at(name);
        fs::write(
            &path,
            duckstation_state("T", "SLUS-00001", "/g", kind, stored, (2, 2)),
        )
        .unwrap();
        let shot = screenshot(duck, &path).unwrap().unwrap();
        assert_eq!((shot.width, shot.height), (2, 2), "{name}");
        assert_eq!(shot.rgba, opaque, "{name}");
        // The size in the header disagreeing with the pixels: no picture.
        fs::write(
            &path,
            duckstation_state("T", "SLUS-00001", "/g", kind, stored, (1, 2)),
        )
        .unwrap();
        assert_eq!(screenshot(duck, &path).unwrap(), None, "{name}");
        fs::write(
            &path,
            duckstation_state("T", "SLUS-00001", "/g", kind, stored, (u32::MAX, 2)),
        )
        .unwrap();
        assert_eq!(screenshot(duck, &path).unwrap(), None, "{name}");
    }
    // Offsets past the end of the file.
    let mut bytes = duckstation_state("T", "SLUS-00001", "/g", 0, &pixels, (2, 2));
    bytes.truncate(230);
    fs::write(at("short"), &bytes).unwrap();
    assert_eq!(screenshot(duck, &at("short")).unwrap(), None);
    fs::write(at("tiny"), b"DUCC").unwrap();
    assert!(states::read_state(duck, &at("tiny")).is_err());
    fs::write(at("gba.sav"), [0; 4096]).unwrap();
    assert!(states::read_state(duck, &at("gba.sav")).is_err());
    symlink(at("plain"), at("link")).unwrap();
    assert!(states::read_state(duck, &at("link")).is_err());

    let state = at("SLUS-20915 (AA31B5BF).01.p2s");
    pcsx2_state(&state, Some((64, 48)));
    let shot = screenshot(StateEmulator::Pcsx2, &state).unwrap().unwrap();
    assert_eq!(shot.width * 48, shot.height * 64);
    assert_eq!(&shot.rgba[..4], [200, 10, 20, 255]);
    let huge = at("huge.p2s");
    pcsx2_state(&huge, Some((5000, 1)));
    assert!(screenshot(StateEmulator::Pcsx2, &huge).is_err());
}

#[test]
fn a_renamed_pcsx2_state_gives_no_disc_code() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "my state.p2s",
        "SLUS-2091 (AA31B5BF).01.p2s",
        "SLUS-20915 (nothex!!).01.p2s",
        "SLUS-20915.01.p2s",
    ] {
        let path = dir.path().join(name);
        pcsx2_state(&path, None);
        let info = states::read_state(StateEmulator::Pcsx2, &path).unwrap();
        assert_eq!(info.product_code, None, "{name}");
    }
}

fn library_game(id: i64, title: &str, path: &Path, platform: CardPlatform) -> LibraryGame {
    LibraryGame {
        id,
        title: title.to_string(),
        path: path.to_path_buf(),
        platform,
        verified_codes: Vec::new(),
    }
}

fn tie(library: &SaveLibrary, game: &GameSaves, games: &[LibraryGame], links: &Links) -> Tied {
    let mounts = storage::Mounts::live();
    tied(&associate(
        library,
        game,
        &LibraryIndex::new(games, links, mounts),
        links,
    ))
}

/// The strength, and the copies that have it.
#[derive(Debug, PartialEq, Eq)]
struct Tied {
    strength: Strength,
    games: Vec<i64>,
}

fn tied(found: &Association) -> Tied {
    Tied {
        strength: found.strength,
        games: found
            .copies
            .iter()
            .filter(|copy| copy.strength == found.strength)
            .map(|copy| copy.id)
            .collect(),
    }
}

#[test]
fn a_tie_is_only_as_strong_as_its_evidence() {
    use CardPlatform::{PlayStation, PlayStation2};
    let world = world();
    let library = load(&world.roots);
    let groups = by_game(&library);
    let star = game(&groups, "SLES-03784");
    let other = game(&groups, "SLUS-00594");
    let none = Links::default();

    assert_eq!(
        tie(&library, star, &[], &none).strength,
        Strength::NotInLibrary
    );

    // A name is a suggestion, and only on the same console.
    let mut named = library_game(
        1,
        "Star Racer (Europe)",
        Path::new("/elsewhere/star.chd"),
        PlayStation,
    );
    let found = tie(&library, star, &[named.clone()], &none);
    assert_eq!(
        (found.strength, found.games),
        (Strength::PossibleByName, vec![1])
    );
    named.platform = PlayStation2;
    assert_eq!(
        tie(&library, star, &[named.clone()], &none).strength,
        Strength::NotInLibrary
    );
    // …and never when that game's own disc code is known to be another.
    named.platform = PlayStation;
    named.verified_codes = vec!["SLES_999.99".into()];
    assert_eq!(
        tie(&library, star, &[named.clone()], &none).strength,
        Strength::NotInLibrary
    );

    // The exact file the emulator wrote into its state beats a name.
    let recorded = library_game(
        2,
        "Something Else",
        Path::new("/games/psx/Star Racer (EU).chd"),
        PlayStation,
    );
    named.verified_codes.clear();
    let found = tie(&library, star, &[named.clone(), recorded.clone()], &none);
    assert_eq!(
        (found.strength, found.games),
        (Strength::RecordedByEmulator, vec![2])
    );
    // Unless that file is known to be another disc.
    let mut replaced = recorded.clone();
    replaced.verified_codes = vec!["SLES-11111".into()];
    assert_eq!(
        tie(&library, star, &[replaced], &none).strength,
        Strength::NotInLibrary
    );

    // A verified disc code beats both, in any spelling, and lists every copy.
    let verified = |id| LibraryGame {
        verified_codes: vec!["SLES_037.84".into()],
        ..library_game(id, "Star", Path::new("/copy"), PlayStation)
    };
    let found = tie(
        &library,
        star,
        &[named, recorded, verified(7), verified(8)],
        &none,
    );
    assert_eq!(
        (found.strength, found.games),
        (Strength::DiscVerified, vec![7, 8])
    );
    // The same digits on the other console are another game.
    let mut ps2 = verified(9);
    ps2.platform = PlayStation2;
    assert_eq!(
        tie(&library, star, &[ps2], &none).strength,
        Strength::NotInLibrary
    );

    // The person's own link, remembered across a reload, and removable.
    let file = world.write("games/other.chd", b"x");
    let mine = [library_game(4, "Unrelated Name", &file, PlayStation)];
    let mut links = Links::default();
    links.choose(other, &file);
    let at = world.path("data/links.json");
    links.save(&at).unwrap();
    let mut links = Links::load(&at).unwrap();
    assert_eq!(
        tie(&library, other, &mine, &links).strength,
        Strength::ChosenByYou
    );
    links.unlink(other);
    assert_eq!(
        tie(&library, other, &mine, &links).strength,
        Strength::NotInLibrary
    );
}

/// A card alone, with a title and file name that match nothing.
#[test]
fn a_card_without_a_state_gets_suggestions_never_a_match() {
    let world = world();
    let retroarch = world.path("emulators/home/.config/retroarch");
    world.write(
        "emulators/duck-portable/memcards/shared.mcd",
        &ps1_card(&[ps1_save("BASLUS-00404SAVE", 1, "ZZZ")]),
    );
    let ps1 = CardPlatform::PlayStation;
    let listed = library_game(1, "Renamed", Path::new("/g/listed.chd"), ps1);
    let named = library_game(2, "Sky Ace 2 (NA)", Path::new("/g/named.chd"), ps1);
    let games = [listed.clone(), named.clone()];
    let none = Links::default();
    let of = |games: &[LibraryGame]| {
        let library = load(&world.roots);
        let groups = by_game(&library);
        let found = tie(&library, game(&groups, "SLUS-00404"), games, &none);
        (found.strength, found.games)
    };
    assert_eq!(of(&games), (Strength::NotInLibrary, vec![]));

    world.write(
        "emulators/home/.config/retroarch/database/rdb/Sony - PlayStation.rdb",
        &catalogue::tests::rdb(&[
            ("SLUS-00404", "Sky Ace 2 (USA)"),
            ("SLUS-00405", "Sky Ace 3 (USA)"),
        ]),
    );
    assert_eq!(of(&games), (Strength::SuggestedByCatalogue, vec![2]));
    // A list in the folder RetroArch is told to use; its file comes first.
    world.write(
        "emulators/home/lists/Sony - PlayStation.lpl",
        br#"{"items":[{"path":"/g/listed.chd","crc32":"SLUS-00404|serial"},
            {"path":"/g/gone.chd","crc32":"SLUS-00404|serial"}]}"#,
    );
    fs::write(
        retroarch.join("retroarch.cfg"),
        "playlist_directory = \"~/lists\"\nsavefile_directory = \"~/ra saves\"\n",
    )
    .unwrap();
    assert_eq!(of(&games), (Strength::SuggestedByCatalogue, vec![1, 2]));
    assert!(!Strength::SuggestedByCatalogue.is_link());
    // A file known to be another disc, or of the other console, is dropped.
    let mut other = listed;
    other.verified_codes = vec!["SLUS-99999".into()];
    let mut ps2 = named;
    ps2.platform = CardPlatform::PlayStation2;
    assert_eq!(of(&[other, ps2]), (Strength::NotInLibrary, vec![]));

    // RetroArch's own save folder is used, and only those card folders.
    world.write(
        "emulators/home/ra saves/Core/Tanks (USA).srm",
        &ps1_card(&[ps1_save("BASLUS-00777SAVE", 1, "TANKS")]),
    );
    let library = load(&world.roots);
    game(&by_game(&library), "SLUS-00777");
}

/// A card-only PS1 game with copies on local disks and on a Ratarmount mount.
struct Copies {
    world: World,
    table: String,
}

impl Copies {
    fn new() -> Self {
        let world = world();
        world.write(
            "emulators/duck-portable/memcards/shared.mcd",
            &ps1_card(&[ps1_save("BASLUS-00404SAVE", 1, "ZZZ")]),
        );
        let mount = fs::canonicalize(world.dir.path())
            .unwrap()
            .join("ratarmount");
        for file in [
            "psx/Sky Ace 2 (NA).chd",
            "ps/Sky Ace 2 (NA).chd",
            "ratarmount/Sky Ace 2 (NA).chd",
        ] {
            world.write(file, b"game");
        }
        // As RetroArch lists it: only the mounted copy.
        world.write(
            "emulators/home/.config/retroarch/playlists/Sony - PlayStation.lpl",
            serde_json::json!({"items": [{
                "path": mount.join("Sky Ace 2 (NA).chd"),
                "crc32": "SLUS-00404|serial",
            }]})
            .to_string()
            .as_bytes(),
        );
        // Only the name on the card ties the local copies.
        fs::rename(
            world.path("emulators/duck-portable/memcards/shared.mcd"),
            world.path("emulators/duck-portable/memcards/Sky Ace 2 (USA)_1.mcd"),
        )
        .unwrap();
        let table = format!(
            "1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {} rw - fuse FuseMount rw\n",
            mount.display()
        );
        Self { world, table }
    }

    fn mounts(&self) -> storage::Mounts {
        storage::Mounts::parse(self.table.as_bytes())
    }

    fn file(&self, folder: &str) -> PathBuf {
        fs::canonicalize(self.world.dir.path())
            .unwrap()
            .join(folder)
            .join("Sky Ace 2 (NA).chd")
    }

    fn game(&self, id: i64, folder: &str) -> LibraryGame {
        library_game(
            id,
            "Sky Ace 2 (NA)",
            &self.file(folder),
            CardPlatform::PlayStation,
        )
    }

    fn copies(
        &self,
        games: &[LibraryGame],
        links: &Links,
    ) -> Vec<(i64, Strength, storage::Storage)> {
        self.copies_on(games, links, self.mounts())
    }

    fn copies_on(
        &self,
        games: &[LibraryGame],
        links: &Links,
        mounts: storage::Mounts,
    ) -> Vec<(i64, Strength, storage::Storage)> {
        let library = load(&self.world.roots);
        let groups = by_game(&library);
        let index = LibraryIndex::new(games, links, mounts);
        associate(&library, game(&groups, "SLUS-00404"), &index, links)
            .copies
            .iter()
            .map(|copy| (copy.id, copy.strength, copy.storage))
            .collect()
    }
}

#[test]
fn local_copies_come_first_and_every_copy_is_judged_alone() {
    use Strength::{DiscChecked, PossibleByName, SuggestedByCatalogue};
    use storage::Storage::{Local, Remote, Unknown};
    let copies = Copies::new();
    let none = Links::default();
    let remote = copies.game(1, "ratarmount");
    let local = copies.game(2, "psx");
    let local_too = copies.game(3, "ps");
    let all = [remote.clone(), local.clone(), local_too.clone()];

    // Both kinds: local first, though RetroArch lists only the remote one.
    assert_eq!(
        copies.copies(&all, &none),
        [
            (2, PossibleByName, Local),
            (3, PossibleByName, Local),
            (1, SuggestedByCatalogue, Remote)
        ]
    );
    // One kind only.
    assert_eq!(
        copies.copies(std::slice::from_ref(&local), &none),
        [(2, PossibleByName, Local)]
    );
    assert_eq!(
        copies.copies(std::slice::from_ref(&remote), &none),
        [(1, SuggestedByCatalogue, Remote)]
    );
    // Remote storage that is connected no longer, with nothing at its place.
    let mut gone = remote.clone();
    gone.path = copies.file("ratarmount").with_file_name("gone.chd");
    gone.title = "Sky Ace 2 (USA)".into();
    let unmounted = storage::Mounts::parse(b"1 1 0:1 / / rw - ext4 /dev/a rw\n");
    assert_eq!(
        copies.copies_on(&[gone.clone(), local.clone()], &none, unmounted.clone()),
        [(2, PossibleByName, Local), (1, PossibleByName, Unknown)]
    );
    // …or mounted but dead: still known to be remote, and not looked at.
    assert_eq!(copies.copies(&[gone], &none), [(1, PossibleByName, Remote)]);

    // A checked remote copy confirms itself alone.
    let mut links = Links::default();
    links.remember(&associate::tests::checked(
        &remote.path,
        "SLUS-00404",
        &copies.mounts(),
    ));
    assert_eq!(
        copies.copies(&all, &links),
        [
            (1, DiscChecked, Remote),
            (2, PossibleByName, Local),
            (3, PossibleByName, Local)
        ]
    );
    // Nor once anything was mounted or unmounted: a new mount at the same
    // place can have the old one's id.
    let mut lapsed = links.clone();
    let check = associate::tests::checked(&remote.path, "SLUS-00404", &copies.mounts());
    assert!(lapsed.remember(&check) && !lapsed.forget_lapsed());
    check.watch.as_ref().unwrap().note_change();
    assert_eq!(
        copies.copies(std::slice::from_ref(&remote), &lapsed),
        [(1, SuggestedByCatalogue, Remote)]
    );
    assert!(lapsed.forget_lapsed() && !lapsed.forget_lapsed());
    assert!(!lapsed.remember(&check));
    let mut unwatched = check.clone();
    unwatched.watch = None;
    assert!(!lapsed.remember(&unwatched));
    assert_eq!(
        copies.copies(std::slice::from_ref(&remote), &lapsed),
        [(1, SuggestedByCatalogue, Remote)]
    );
    // Not after a restart, nor on another mount, nor for a local file that
    // has come to be at the same path.
    let at = copies.world.path("data/links.json");
    links.save(&at).unwrap();
    assert_eq!(
        copies.copies(std::slice::from_ref(&remote), &Links::load(&at).unwrap()),
        [(1, SuggestedByCatalogue, Remote)]
    );
    let again = copies.table.replace("2 1 0:2", "7 1 0:7");
    assert_eq!(
        copies.copies_on(
            std::slice::from_ref(&remote),
            &links,
            storage::Mounts::parse(again.as_bytes())
        ),
        [(1, SuggestedByCatalogue, Remote)]
    );
    assert_eq!(
        copies.copies_on(std::slice::from_ref(&remote), &links, unmounted.clone()),
        [(1, SuggestedByCatalogue, Local)]
    );

    // A checked local copy confirms neither the remote one nor its twin, and
    // is remembered only as that local file.
    let mut links = Links::default();
    links.remember(&associate::tests::checked(
        &local.path,
        "SLUS_004.04",
        &copies.mounts(),
    ));
    links.save(&at).unwrap();
    let links = Links::load(&at).unwrap();
    assert_eq!(
        copies.copies(&all, &links),
        [
            (2, DiscChecked, Local),
            (3, PossibleByName, Local),
            (1, SuggestedByCatalogue, Remote)
        ]
    );
    let over = format!(
        "{}5 1 0:5 / {} rw - fuse FuseMount rw\n",
        copies.table,
        local.path.parent().unwrap().display()
    );
    assert_eq!(
        copies.copies_on(&[local], &links, storage::Mounts::parse(over.as_bytes())),
        [(2, PossibleByName, Remote)]
    );

    // A copy found to be another disc goes; the others stay.
    let mut links = Links::default();
    links.remember(&associate::tests::checked(
        &local_too.path,
        "SLUS-99999",
        &copies.mounts(),
    ));
    assert_eq!(
        copies.copies(&all, &links),
        [
            (2, PossibleByName, Local),
            (1, SuggestedByCatalogue, Remote)
        ]
    );
}

/// RetroArch told to keep saves in `folder`, which the world then has.
fn retroarch_saves(world: &World, folder: &Path) {
    let config = world.path("emulators/home/.config/retroarch");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("retroarch.cfg"),
        format!("savefile_directory = \"{}\"\n", folder.display()),
    )
    .unwrap();
}

/// Tells whether a folder was listed, or it or a file in it opened. Access
/// times do not: many filesystems are mounted without them.
struct Watched(fs::File);

fn watch(path: &Path) -> Watched {
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: a new descriptor, owned from here on, and a valid path.
    unsafe {
        let descriptor = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        assert!(descriptor >= 0);
        let events = fs::File::from_raw_fd(descriptor);
        let what = libc::IN_OPEN | libc::IN_ACCESS;
        assert!(libc::inotify_add_watch(descriptor, name.as_ptr(), what) >= 0);
        Watched(events)
    }
}

impl Watched {
    fn touched(&self) -> bool {
        let read = (&self.0).read(&mut [0; 4096]);
        match read {
            Ok(_) => true,
            Err(error) => {
                assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
                false
            }
        }
    }
}

#[test]
fn a_listed_folder_and_a_read_file_are_seen_to_be() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a"), b"x").unwrap();
    let (folder, file) = (watch(dir.path()), watch(&dir.path().join("a")));
    fs::metadata(dir.path().join("a")).unwrap();
    assert!(!folder.touched() && !file.touched());
    fs::read_dir(dir.path()).unwrap().count();
    assert!(folder.touched() && !file.touched());
    fs::read(dir.path().join("a")).unwrap();
    assert!(file.touched());
}

#[test]
fn only_local_save_folders_are_looked_into_and_the_others_are_named() {
    use storage::{Mounts, Storage};
    let mut world = world();
    let root = fs::canonicalize(world.dir.path()).unwrap();
    for folder in ["kept/Core", "kept"] {
        world.write(
            &format!("{folder}/Tanks (USA).srm"),
            &ps1_card(&[ps1_save("BASLUS-00777SAVE", 1, "TANKS")]),
        );
    }
    let kept = root.join("kept");
    retroarch_saves(&world, &kept);
    let table = |mounts: &[(&Path, &str)]| {
        let mut table = String::from("1 1 0:1 / / rw - ext4 /dev/a rw\n");
        for (at, (point, kind)) in mounts.iter().enumerate() {
            let at = at + 2;
            table += &format!("{at} 1 0:{at} / {} rw - {kind} rw\n", point.display());
        }
        Mounts::parse(table.as_bytes())
    };
    let look = |world: &mut World, mounts: Mounts| {
        world.roots.guard.fixed = Some(mounts);
        let library = load(&world.roots);
        let cards = library
            .cards
            .iter()
            .filter(|card| card.path.starts_with(root.join("kept")))
            .count();
        (cards, library)
    };
    let others = |library: &SaveLibrary| library.cards.len();

    // Local.
    let (cards, library) = look(&mut world, table(&[]));
    assert_eq!((cards, library.skipped.as_slice()), (2, &[][..]));
    let everything = others(&library);

    // Remote, then a kind EmuWiz does not know: not listed, named, and
    // everything else is still found. Saves never go there either.
    for (kind, storage) in [
        ("fuse FuseMount", Storage::Remote),
        ("nfs4 host:/x", Storage::Remote),
        ("autofs systemd-1", Storage::Remote),
        ("fuse.mergerfs a:b", Storage::Unknown),
        ("fuse.something x", Storage::Unknown),
    ] {
        let untouched = watch(&kept);
        let (cards, library) = look(&mut world, table(&[(&kept, kind)]));
        assert_eq!(cards, 0, "{kind}");
        assert!(!untouched.touched(), "{kind}");
        assert_eq!(others(&library), everything - 2);
        assert_eq!(library.skipped.len(), 1, "{:?}", library.skipped);
        let skipped = &library.skipped[0];
        assert_eq!((&skipped.path, skipped.storage), (&kept, storage));
        // The other pages' card list is told too.
        let (_, told) = search_cards(&world.roots);
        assert!(told.iter().any(|folder| folder.path == kept), "{told:?}");
        assert_eq!(skipped.what, "RetroArch save folder");
        assert!(library.save_folders.contains(&kept));
    }

    // No mount table: nothing is known to be local, so nothing is read.
    let (cards, library) = look(&mut world, Mounts::default());
    assert_eq!((cards, others(&library), library.entries.len()), (0, 0, 0));
    assert!(!library.skipped.is_empty());

    // Through a link, and a mount or link deeper inside.
    let link = root.join("link");
    symlink(&kept, &link).unwrap();
    retroarch_saves(&world, &link);
    let remote = |point: &Path| table(&[(point, "fuse FuseMount")]);
    let (cards, library) = look(&mut world, remote(&kept));
    assert_eq!((cards, library.skipped.len()), (0, 1));
    assert_eq!(library.skipped[0].path, link);
    retroarch_saves(&world, &kept);
    let core = kept.join("Core");
    let untouched = watch(&core);
    let (cards, library) = look(&mut world, remote(&core));
    assert_eq!((cards, untouched.touched()), (1, false));
    assert!(library.skipped.iter().any(|skipped| skipped.path == core));
    world.write(
        "away/b.srm",
        &ps1_card(&[ps1_save("BASLUS-00778S", 1, "B")]),
    );
    symlink(root.join("away/b.srm"), kept.join("b.srm")).unwrap();
    let away = root.join("away");
    let (cards, library) = look(&mut world, remote(&away));
    assert_eq!(cards, 2);
    assert!(
        library
            .skipped
            .iter()
            .any(|skipped| skipped.path == kept.join("b.srm"))
    );

    // Not connected: named, as its storage may come back.
    let gone = root.join("gone/saves");
    retroarch_saves(&world, &gone);
    let (_, library) = look(&mut world, table(&[]));
    assert_eq!(library.skipped.len(), 1);
    assert_eq!(library.skipped[0].storage, Storage::Unknown);
    assert!(library.skipped[0].because.contains("may not be connected"));
    // Mounted but dead: remote, whatever is there.
    let (_, library) = look(&mut world, remote(&root.join("gone")));
    assert_eq!(library.skipped[0].storage, Storage::Remote);
}

#[test]
fn standard_and_emulator_folders_and_lists_are_guarded_too() {
    use storage::{Mounts, Storage};
    let mut world = world();
    let root = fs::canonicalize(world.dir.path())
        .unwrap()
        .join("emulators");
    let retroarch = root.join("home/.config/retroarch");
    for (folder, what) in [
        (retroarch.join("saves"), "Save or save folder"),
        (
            root.join("duck-custom/my cards"),
            "DuckStation memory cards",
        ),
        (
            root.join("duck-custom/my states"),
            "DuckStation save states",
        ),
        (root.join("pcsx2/memcards"), "PCSX2 memory cards"),
        (root.join("pcsx2/moved/states"), "PCSX2 save states"),
        (root.join("pcsx2"), "PCSX2 folder"),
    ] {
        let mounts = format!(
            "1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {} rw - fuse FuseMount rw\n",
            folder.display().to_string().replace(' ', "\\040")
        );
        world.roots.guard.fixed = Some(Mounts::parse(mounts.as_bytes()));
        let untouched = watch(&folder);
        let library = load(&world.roots);
        assert!(!untouched.touched(), "{}", folder.display());
        assert!(
            library
                .skipped
                .iter()
                .any(|skipped| fs::canonicalize(&skipped.path).unwrap() == folder
                    && skipped.what == what
                    && skipped.storage == Storage::Remote),
            "{what}: {:?}",
            library.skipped
        );
        assert!(library.entries.iter().all(|entry| {
            !fs::canonicalize(&entry.source)
                .unwrap()
                .starts_with(&folder)
        }));
    }

    // RetroArch's lists and settings.
    world.write(
        "emulators/home/.config/retroarch/retroarch.cfg",
        b"savefile_directory = \"/nowhere/at/all\"\n",
    );
    let mounts = format!(
        "1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {} rw - fuse FuseMount rw\n",
        retroarch.display()
    );
    world.roots.guard.fixed = Some(Mounts::parse(mounts.as_bytes()));
    let library = load(&world.roots);
    let skipped = |what: &str| library.skipped.iter().any(|skipped| skipped.what == what);
    assert!(skipped("RetroArch settings") && !skipped("RetroArch save folder"));
}

#[test]
fn saves_without_a_code_are_never_tied_to_a_game() {
    let world = world();
    world.write(
        "emulators/duck-portable/memcards/nocode.mcd",
        &ps1_card(&[ps1_save("HOMEBREW", 1, "STAR RACER")]),
    );
    let library = load(&world.roots);
    let groups = by_game(&library);
    let group = groups.last().unwrap();
    assert_eq!(group.product_code, None);
    let games = [library_game(
        1,
        "Star Racer",
        Path::new("/a"),
        CardPlatform::PlayStation,
    )];
    assert_eq!(
        tie(&library, group, &games, &Links::default()).strength,
        Strength::NotInLibrary
    );
}

#[test]
fn a_damaged_links_file_is_an_error_not_an_empty_list() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("links.json");
    assert_eq!(Links::load(&path).unwrap(), Links::default());
    fs::write(&path, b"{").unwrap();
    assert!(Links::load(&path).is_err());
    fs::write(&path, br#"{"format_version":9,"chosen":{},"checked":{}}"#).unwrap();
    assert!(Links::load(&path).is_err());
}

#[test]
fn titles_compare_without_tags_case_punctuation_or_articles() {
    for (a, b) in [
        ("Star Racer (Europe) (En,Fr)", "STAR RACER"),
        ("Legend of Dragoon, The (USA)", "The Legend of Dragoon"),
        (
            "Metal Gear Solid 3 - Snake Eater (USA)",
            "Metal Gear Solid 3: Snake Eater",
        ),
    ] {
        assert_eq!(plain_title(a), plain_title(b), "{a} / {b}");
    }
    assert_ne!(plain_title("Star Racer 2"), plain_title("Star Racer"));
}

#[test]
fn backups_and_exports_are_verified_copies_and_change_no_original() {
    let world = world();
    let before = world.originals();
    let library = load(&world.roots);
    let guard = Guard::default();
    let backups = world.path("data/backups");
    let exports = world.path("data/exports");
    let folders = &library.save_folders;

    let state = world.path("emulators/pcsx2/moved/states/SLUS-20915 (AA31B5BF).01.p2s");
    let describe = Describe {
        what: "Save state".into(),
        emulator: "PCSX2".into(),
        product_code: Some("SLUS-20915".into()),
        title: Some("Snake Game 3".into()),
    };
    let backup = back_up(&state, &describe, &backups, folders, &guard).unwrap();
    assert!(!backup.folder);
    let card = world.path("emulators/pcsx2/memcards/Folder.ps2");
    let card_backup = back_up(&card, &Describe::default(), &backups, folders, &guard).unwrap();
    assert!(card_backup.folder);
    assert_eq!(card_backup.files.len(), 3);
    let listed = list_backups(&backups);
    assert_eq!(listed.len(), 2);
    for backup in &listed {
        assert_eq!(
            check_backup(backup, &guard).unwrap(),
            BackupCheck {
                intact: true,
                original: Original::Unchanged
            }
        );
    }

    // Exports: one save, a whole state, a folder card; never overwriting.
    let duck = world.path("emulators/duck-portable/memcards/Star Racer (Europe)_1.mcd");
    let one =
        export_card_save(&duck, "BESLES-03784STAR", "mcs", &exports, folders, &guard).unwrap();
    assert_eq!(fs::metadata(&one).unwrap().len(), 128 + 8192);
    let first = export_copy(&state, &exports, folders, &guard).unwrap();
    let second = export_copy(&state, &exports, folders, &guard).unwrap();
    assert_ne!(first, second);
    for copy in [&first, &second] {
        assert_eq!(fs::read(copy).unwrap(), fs::read(&state).unwrap());
    }
    let whole = export_copy(&card, &exports, folders, &guard).unwrap();
    assert_eq!(
        fs::read(whole.join("BASLUS-20915SNAKE/data")).unwrap(),
        [7; 3000]
    );
    assert_eq!(world.originals(), before);

    // A damaged backup and a changed original are both told apart.
    let backup = &listed[0];
    let source = backup.source.clone();
    let kept = backup.location.join("content");
    let file = if backup.folder {
        kept.join("Folder.ps2/BASLUS-20915SNAKE/data")
    } else {
        kept.join(safe_name(&source.file_name().unwrap().to_string_lossy()))
    };
    fs::write(&file, b"damaged").unwrap();
    assert!(!check_backup(backup, &guard).unwrap().intact);
    let backup = &listed[1];
    let changed = if backup.folder {
        backup.source.join("BASLUS-20915SNAKE/new file")
    } else {
        backup.source.clone()
    };
    fs::write(&changed, b"played on").unwrap();
    assert_eq!(
        check_backup(backup, &guard).unwrap(),
        BackupCheck {
            intact: true,
            original: Original::Changed
        }
    );
}

#[test]
fn nothing_is_written_where_emulators_keep_saves_and_links_are_refused() {
    let world = world();
    let library = load(&world.roots);
    let guard = Guard::default();
    let before = world.originals();
    let state = world.path("emulators/duck-portable/savestates/SLES-03784_resume.sav");
    let folders = &library.save_folders;
    let saves = state.parent().unwrap();
    let disguised = world.path("disguised");
    symlink(saves, &disguised).unwrap();
    for destination in [
        saves.to_path_buf(),
        saves.join("made by emuwiz"),
        disguised.clone(),
        disguised.join("deeper/still"),
        world.path("emulators/home/.config/retroarch/saves"),
    ] {
        assert!(
            export_copy(&state, &destination, folders, &guard).is_err(),
            "{}",
            destination.display()
        );
        assert!(back_up(&state, &Describe::default(), &destination, folders, &guard).is_err());
    }
    assert_eq!(world.originals(), before);

    // A link inside a folder card: refused, and nothing is left behind.
    let card = world.path("emulators/pcsx2/memcards/Folder.ps2");
    symlink("/etc/hostname", card.join("BASLUS-20915SNAKE/link")).unwrap();
    let backups = world.path("data/backups");
    assert!(back_up(&card, &Describe::default(), &backups, folders, &guard).is_err());
    assert_eq!(fs::read_dir(&backups).unwrap().count(), 0);
    let link = world.path("state link.p2s");
    symlink(&state, &link).unwrap();
    assert!(export_copy(&link, &world.path("data/exports"), folders, &guard).is_err());
}

/// A table with `point` on storage of `kind`, and all else local.
fn with_mount(point: &Path, kind: &str) -> Guard {
    let point = point.display().to_string().replace(' ', "\\040");
    let table = format!("1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {point} rw - {kind} rw\n");
    Guard {
        fixed: Some(storage::Mounts::parse(table.as_bytes())),
    }
}

/// As [`with_mount`], on a network.
fn remote(point: &Path) -> Guard {
    with_mount(point, "nfs4 host:/x")
}

/// Its real path, with no links in it.
fn real(world: &World) -> PathBuf {
    fs::canonicalize(world.dir.path()).unwrap()
}

#[test]
fn a_cue_sheet_is_never_checked_nor_taken_for_checked() {
    let copies = Copies::new();
    let none = std::sync::atomic::AtomicBool::new(false);
    for name in ["Sky Ace 2 (NA).cue", "Sky Ace 2 (NA).CUE"] {
        let path = copies.file("psx").with_file_name(name);
        fs::write(&path, "FILE \"Sky Ace 2 (NA).chd\" BINARY").unwrap();
        let read = watch(&path);
        let why = check_disc(CardPlatform::PlayStation, &path, storage::Storage::Local);
        assert!(why.unwrap_err().contains(".cue"));
        assert!(!read.touched());
        // What an earlier version kept counts for nothing.
        let mut links = Links::default();
        links.remember(&associate::tests::checked(
            &path,
            "SLUS-00404",
            &copies.mounts(),
        ));
        let mut game = copies.game(1, "psx");
        game.path = path;
        assert_eq!(
            copies.copies(&[game], &links),
            [(1, Strength::PossibleByName, storage::Storage::Local)]
        );
    }
    // Through the reader as well.
    let checker = disc_check::DiscChecker::new("/no/such/reader".into(), Vec::new());
    assert!(
        checker
            .check(
                CardPlatform::PlayStation,
                Path::new("/x.cue"),
                storage::Storage::Remote,
                &none
            )
            .unwrap_err()
            .explanation()
            .contains(".cue")
    );
}

#[test]
fn a_file_known_to_be_another_game_is_not_offered_or_kept_as_a_link() {
    let copies = Copies::new();
    let game_file = copies.game(1, "psx");
    let mut other = game_file.clone();
    other.verified_codes = vec!["SLUS-99999".into()];
    let mut same = game_file.clone();
    same.verified_codes = vec!["SLUS_004.04".into()];
    for (candidate, checked, may) in [
        (&game_file, None, true),
        (&game_file, Some("SLUS00404"), true),
        (&game_file, Some("SLUS99999"), false),
        (&other, None, false),
        (&same, None, true),
        (&same, Some("SLUS99999"), false),
    ] {
        assert_eq!(may_belong("SLUS-00404", candidate, checked), may);
    }
    let library = load(&copies.world.roots);
    let groups = by_game(&library);
    let mut links = Links::default();
    links.choose(game(&groups, "SLUS-00404"), &game_file.path);
    assert_eq!(
        copies.copies(std::slice::from_ref(&game_file), &links)[0].1,
        Strength::ChosenByYou
    );
    assert_eq!(copies.copies(&[other], &links), []);
    links.remember(&associate::tests::checked(
        &game_file.path,
        "SLUS-99999",
        &copies.mounts(),
    ));
    assert_eq!(copies.copies(&[game_file], &links), []);
}

#[test]
fn a_check_and_a_verified_code_that_disagree_confirm_nothing() {
    let copies = Copies::new();
    let mut verified = copies.game(1, "psx");
    for (known, checked, expected) in [
        ("SLUS-00404", "SLUS-00404", Some(Strength::DiscVerified)),
        ("SLUS-00404", "SLUS-99999", None),
        ("SLUS-99999", "SLUS-00404", None),
    ] {
        verified.verified_codes = vec![known.into()];
        let mut links = Links::default();
        links.remember(&associate::tests::checked(
            &verified.path,
            checked,
            &copies.mounts(),
        ));
        let found = copies.copies(std::slice::from_ref(&verified), &links);
        assert_eq!(
            found.first().map(|copy| copy.1),
            expected,
            "{known} {checked}"
        );
    }
}

#[test]
fn a_backup_that_is_only_a_link_to_the_original_is_not_intact() {
    use std::os::unix::fs::symlink;
    let world = world();
    let guard = Guard::default();
    let backups = world.path("data/backups");
    let state = world.path("emulators/pcsx2/moved/states/SLUS-20915 (AA31B5BF).01.p2s");
    let card = world.path("emulators/pcsx2/memcards/Folder.ps2");
    for source in [state, card] {
        let backup = back_up(&source, &Describe::default(), &backups, &[], &guard).unwrap();
        assert!(check_backup(&backup, &guard).unwrap().intact);
        let name = safe_name(&source.file_name().unwrap().to_string_lossy());
        let content = backup.location.join("content");
        let away = backup.location.join("away");
        // Its own files, where nothing else is a link.
        fs::rename(&content, &away).unwrap();
        symlink(&away, &content).unwrap();
        assert!(!check_backup(&backup, &guard).unwrap().intact);
        fs::remove_file(&content).unwrap();
        // The original under the name the copy had.
        let elsewhere = world.path("data").join(format!("as {name}"));
        fs::create_dir(&elsewhere).unwrap();
        fs::rename(away.join(&name), elsewhere.join(&name)).unwrap();
        symlink(&elsewhere, &content).unwrap();
        assert!(!check_backup(&backup, &guard).unwrap().intact);
        // And the copy itself.
        fs::remove_file(&content).unwrap();
        fs::create_dir(&content).unwrap();
        symlink(&source, content.join(&name)).unwrap();
        assert!(!check_backup(&backup, &guard).unwrap().intact);
        // The whole backup.
        fs::remove_file(content.join(&name)).unwrap();
        fs::rename(elsewhere.join(&name), content.join(&name)).unwrap();
        assert!(check_backup(&backup, &guard).unwrap().intact);
        let moved = world.path("data").join(format!("moved {name}"));
        fs::rename(&backup.location, &moved).unwrap();
        symlink(&moved, &backup.location).unwrap();
        assert!(!check_backup(&backup, &guard).unwrap().intact);
    }
}

#[test]
fn checking_a_backup_leaves_an_original_on_other_storage_alone() {
    let world = world();
    let root = real(&world);
    let guard = Guard::default();
    let backups = root.join("data/backups");
    let states = root.join("emulators/pcsx2/moved/states");
    let state = states.join("SLUS-20915 (AA31B5BF).01.p2s");
    let backup = back_up(&state, &Describe::default(), &backups, &[], &guard).unwrap();
    let cards = root.join("emulators/duck-portable/memcards");
    let card = cards.join("Star Racer (Europe)_1.mcd");
    let card_backup = back_up_card(&card, &root.join("data/cards"), &[], &guard).unwrap();
    for (kind, why) in [
        ("nfs4 host:/x", "remote-backed"),
        ("fuse.mergerfs a:b", "cannot tell"),
    ] {
        let read = [watch(&state), watch(&card)];
        let check = check_backup(&backup, &with_mount(&states, kind)).unwrap();
        assert!(check.intact && matches!(check.original, Original::NotRead(_)));
        assert!(check.detail().contains("not compared") && check.detail().contains(why));
        let check =
            check_card_backup(&card_backup.record_file(), &with_mount(&cards, kind)).unwrap();
        assert!(check.backup_intact);
        assert!(check.detail.contains("not compared") && check.detail.contains(why));
        assert!(!read.iter().any(Watched::touched));
    }
    // A link to storage that is not connected is not "missing".
    fs::rename(&card, root.join("card")).unwrap();
    symlink(root.join("not connected/card"), &card).unwrap();
    let check = check_card_backup(&card_backup.record_file(), &guard).unwrap();
    assert!(check.detail.contains("may not be connected"));
    fs::remove_file(&card).unwrap();
    let check = check_card_backup(&card_backup.record_file(), &guard).unwrap();
    assert!(check.detail.contains("no longer at its path"));
    fs::rename(root.join("card"), &card).unwrap();
    let check = check_card_backup(&card_backup.record_file(), &guard).unwrap();
    assert!(check.detail.contains("exactly this content"));
    // The backups themselves are held to the same.
    assert!(check_backup(&backup, &remote(&backups)).is_err());
    assert!(check_card_backup(&card_backup.record_file(), &remote(&root.join("data"))).is_err());
}

#[test]
fn nothing_is_read_from_or_written_to_storage_that_is_not_local() {
    let world = world();
    let root = real(&world);
    let card = root.join("emulators/duck-portable/memcards/Star Racer (Europe)_1.mcd");
    let before = world.originals();
    let away = root.join("away");
    fs::create_dir_all(&away).unwrap();
    symlink(root.join("not connected"), root.join("gone")).unwrap();
    let all = |folder: &Path, guard: &Guard| {
        [
            back_up(&card, &Describe::default(), folder, &[], guard).err(),
            back_up_card(&card, folder, &[], guard).err(),
            export_copy(&card, folder, &[], guard).err(),
            export_card_save(&card, "BESLES-03784STAR", "mcs", folder, &[], guard).err(),
        ]
        .map(|error| error.map(|error| error.to_string()).unwrap_or_default())
    };
    for kind in ["nfs4 host:/x", "fuse FuseMount", "fuse.mergerfs a:b"] {
        for folder in [away.clone(), away.join("new/deeper")] {
            for error in all(&folder, &with_mount(&away, kind)) {
                assert!(error.contains("local storage"), "{kind}: {error}");
            }
        }
        let read = watch(&card);
        let guard = with_mount(card.parent().unwrap(), kind);
        for error in all(&root.join("data/exports"), &guard) {
            assert!(error.contains("was not read"), "{kind}: {error}");
        }
        assert!(!read.touched());
    }
    for error in all(&root.join("gone"), &Guard::default()) {
        assert!(error.contains("local storage"), "{error}");
    }
    assert_eq!(fs::read_dir(&away).unwrap().count(), 0);
    assert!(!root.join("data").exists() && !root.join("not connected").exists());
    assert_eq!(world.originals(), before);
    // On local storage, all four work.
    for error in all(&root.join("data/exports"), &Guard::default()) {
        assert_eq!(error, "");
    }
}

#[test]
fn folders_skipped_refused_or_empty_are_never_written_into() {
    let mut world = world();
    let root = real(&world);
    let emulators = root.join("emulators");
    let card = emulators.join("duck-portable/memcards/Star Racer (Europe)_1.mcd");
    let retroarch = emulators.join("home/.config/retroarch");
    // No PS1 or PS2 saves there, yet saves all the same.
    world.write("emulators/home/.config/retroarch/states/a.state", b"x");
    world.write("ra saves/SNES.srm", b"x");
    world.write("ra states/SNES.state", b"x");
    world.write(
        "emulators/home/.config/retroarch/retroarch.cfg",
        format!(
            "savefile_directory = \"{0}/ra saves\"\nsavestate_directory = \"{0}/ra states\"\n",
            root.display()
        )
        .as_bytes(),
    );
    // Its card folder is refused, so nothing in it is looked at.
    world.write(
        "emulators/duck-refused/settings.ini",
        b"[MemoryCards]\nDirectory = ../elsewhere\n[Folders]\nSaveStates = own states\n",
    );
    world.roots.profiles.push(EmulatorProfile {
        emulator: StateEmulator::DuckStation,
        root: emulators.join("duck-refused"),
    });
    world.roots.profiles.push(EmulatorProfile {
        emulator: StateEmulator::Pcsx2,
        root: emulators.join("pcsx2-away"),
    });
    world.roots.rpcs3_storage = vec![emulators.join("rpcs3/dev_hdd0")];
    world.roots.guard = remote(&emulators.join("pcsx2-away"));
    let library = load(&world.roots);
    assert!(library.problems.iter().any(|why| why.contains("refused")));
    let local = Guard::default();
    for folder in [
        root.join("ra saves"),
        root.join("ra states/deeper"),
        retroarch.join("saves"),
        retroarch.join("states"),
        emulators.join("duck-refused/own states"),
        emulators.join("duck-refused/savestates"),
        emulators.join("duck-refused/memcards"),
        emulators.join("duck-refused/anything"),
        emulators.join("elsewhere"),
        emulators.join("pcsx2-away/memcards"),
        emulators.join("pcsx2-away/anything"),
        emulators.join("not-installed/memcards"),
        // Used by neither install's settings, but by the emulator's default.
        emulators.join("duck-custom/savestates"),
        emulators.join("rpcs3/dev_hdd0/savedata/vmc"),
        emulators.join("home/.config/PCSX2/memcards"),
        emulators.join("home/.local/share/duckstation/memcards"),
        emulators.join("home/.config/rpcs3/dev_hdd0/game"),
    ] {
        let folders = &library.save_folders;
        let shown = folder.display();
        let error = export_copy(&card, &folder, folders, &local).unwrap_err();
        assert!(
            error.to_string().contains("keeps its saves"),
            "{shown}: {error}"
        );
        let error = back_up_card(&card, &folder, folders, &local).unwrap_err();
        assert!(
            error.to_string().contains("keeps its saves"),
            "{shown}: {error}"
        );
    }
    // EmuWiz's own folder, made a link into one.
    symlink(root.join("ra saves"), root.join("memory-card-backups")).unwrap();
    let linked = root.join("memory-card-backups");
    assert!(back_up_card(&card, &linked, &library.save_folders, &local).is_err());
    assert_eq!(fs::read_dir(root.join("ra saves")).unwrap().count(), 1);
    // RetroArch's settings could not be read: its whole folder.
    world.roots.guard = remote(&retroarch);
    let folders = load(&world.roots).save_folders;
    assert!(export_copy(&card, &retroarch.join("other"), &folders, &local).is_err());
    // An ordinary folder is not refused.
    export_copy(&card, &root.join("exports"), &folders, &local).unwrap();
}

#[test]
fn a_link_to_storage_that_is_not_connected_is_named() {
    let mut world = world();
    let emulators = real(&world).join("emulators");
    let gone = emulators.parent().unwrap().join("not connected");
    let retroarch = emulators.join("home/.config/retroarch/saves");
    fs::rename(&retroarch, emulators.join("was saves")).unwrap();
    let links = [
        retroarch,
        emulators.join("pcsx2/memcards/card.ps2"),
        emulators.join("duck-portable/savestates/SLES-03784_4.sav"),
        emulators.join("home/.config/PCSX2/memcards"),
        emulators.join("linked/memcards"),
        emulators.join("linked/inis/PCSX2.ini"),
    ];
    for link in &links {
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&gone, link).unwrap();
    }
    // Pointed at by the person, and not there without any link.
    let chosen = gone.join("PCSX2");
    for root in [emulators.join("linked"), chosen.clone()] {
        world.roots.profiles.push(EmulatorProfile {
            emulator: StateEmulator::Pcsx2,
            root,
        });
    }
    world.roots.chosen = [chosen.clone()].into();
    let library = load(&world.roots);
    let emulators = emulators.as_path();
    for path in links.iter().chain([&chosen]) {
        let named = library.skipped.iter().any(|skipped| {
            mounts_spelling(&skipped.path, emulators) == *path
                && skipped.because.contains("may not be connected")
        });
        // Its settings are unreadable, so its folders are not asked for.
        let unasked = path.ends_with("linked/memcards");
        assert!(
            named || unasked,
            "{}: {:?}",
            path.display(),
            library.skipped
        );
    }
    // One never there, and not asked for, is not worth a word.
    assert!(
        !library
            .skipped
            .iter()
            .any(|skipped| skipped.path.ends_with("not-installed"))
    );
    fs::remove_file(emulators.join("linked/inis/PCSX2.ini")).unwrap();
    let library = load(&world.roots);
    assert!(
        library
            .skipped
            .iter()
            .any(|skipped| skipped.path.ends_with("linked/memcards")),
        "{:?}",
        library.skipped
    );
}

/// The world's own spelling of a path may go through a link to its folder.
fn mounts_spelling(path: &Path, emulators: &Path) -> PathBuf {
    match path
        .components()
        .position(|part| part.as_os_str() == "emulators")
    {
        Some(at) => emulators.join(path.components().skip(at + 1).collect::<PathBuf>()),
        None => path.to_path_buf(),
    }
}

#[test]
fn installs_are_looked_for_on_local_storage_only() {
    let dir = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(dir.path()).unwrap();
    let make = |folder: &str, program: &str, marker: &str| {
        let folder = home.join(folder);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(program), b"").unwrap();
        fs::write(folder.join(marker), b"").unwrap();
        folder
    };
    let duck = make("bin", "duckstation", "portable.txt");
    let image = make("Applications/PCSX2 new", "pcsx2-qt", "portable.ini");
    fs::write(image.join("PCSX2-v2.AppImage"), b"").unwrap();
    let path = make("opt/pcsx2", "pcsx2-qt", "portable.txt");
    let linked = make("away/duck", "DuckStation.AppImage", "portable.txt");
    fs::create_dir_all(home.join("AppImages")).unwrap();
    symlink(
        linked.join("DuckStation.AppImage"),
        home.join("AppImages/DuckStation.AppImage"),
    )
    .unwrap();
    let list = home.join("emulator_profiles.toml");
    crate::patch_manager::remember_emulator_profile_to(
        &list,
        "pcsx2",
        "native",
        &home.join("chosen/PCSX2"),
    )
    .unwrap();
    let around = Surroundings {
        config: home.join(".config"),
        data: home.join(".local/share"),
        programs: vec![home.join("opt/pcsx2")],
        appimage: None,
        remembered: Some(list.clone()),
        home: home.clone(),
    };
    let roots = |guard: Guard| {
        let roots = SearchRoots::around(&around, guard);
        let folders: BTreeSet<PathBuf> = roots
            .profiles
            .iter()
            .map(|profile| profile.root.clone())
            .collect();
        (folders, roots)
    };
    let all = [&duck, &path, &linked];
    let (folders, found) = roots(Guard::default());
    assert!(
        all.iter().all(|folder| folders.contains(*folder)),
        "{folders:?}"
    );
    // A PCSX2 AppImage never reads a marker beside it: that folder holds no
    // saves of its (its pcsx2-qt is not on the program path here).
    assert!(!folders.contains(&image), "{folders:?}");
    assert!(folders.contains(&home.join(".config/duckstation")));
    assert!(found.chosen.contains(&home.join("chosen/PCSX2")));

    // Each in turn on storage that is not local: neither listed nor found.
    for (hung, missing) in [
        (home.join("bin"), &duck),
        (home.join("opt"), &path),
        (home.join("away"), &linked),
    ] {
        for kind in ["fuse FuseMount", "fuse.unheard-of x"] {
            let read = watch(&hung);
            let (folders, _) = roots(with_mount(&hung, kind));
            assert!(!read.touched(), "{}", hung.display());
            for folder in all {
                assert_eq!(folders.contains(folder), folder != missing);
            }
        }
    }
    let read = watch(&list);
    let (_, found) = roots(remote(&list));
    assert!(found.chosen.is_empty() && !read.touched());
    let skipped = load(&found).skipped;
    assert!(skipped.iter().any(|skipped| skipped.path == list));
    // No table, nothing local.
    let (folders, _) = roots(Guard {
        fixed: Some(storage::Mounts::default()),
    });
    assert!(all.iter().all(|folder| !folders.contains(*folder)));
}

#[test]
fn screenshots_are_kept_small_whatever_is_stored() {
    let dir = tempfile::tempdir().unwrap();
    let of = |width: u32, height: u32| {
        let pixels = vec![7u8; (width * height * 4) as usize];
        let stored = zstd::encode_all(&pixels[..], 1).unwrap();
        let path = dir.path().join("a.sav");
        let state = duckstation_state("T", "SLUS-00001", "/g", 2, &stored, (width, height));
        assert!(state.len() < 64 * 1024);
        fs::write(&path, state).unwrap();
        screenshot(StateEmulator::DuckStation, &path).unwrap()
    };
    for (width, height) in [(640, 480), (2048, 2048), (2048, 8)] {
        let shot = of(width, height).unwrap();
        assert!(shot.width.max(shot.height) <= 320);
        assert_eq!(shot.rgba.len() as u32, shot.width * shot.height * 4);
    }
    assert_eq!(of(4096, 4096), None);
    assert_eq!(of(4096, 2048), None);
    let state = dir.path().join("b.p2s");
    pcsx2_state(&state, Some((2000, 1000)));
    let shot = screenshot(StateEmulator::Pcsx2, &state).unwrap().unwrap();
    assert_eq!((shot.width, shot.height), (320, 160));
}

#[test]
fn paths_that_are_not_text_are_remembered_and_backed_up() {
    use std::os::unix::ffi::OsStrExt;
    let world = world();
    let root = real(&world);
    let odd = std::ffi::OsStr::from_bytes(b"caf\xe9 hex:.chd");
    let file = root.join(odd);
    fs::write(&file, b"game").unwrap();
    let plain = root.join("plain.chd");
    let mounts = storage::Mounts::parse(b"1 1 0:1 / / rw - ext4 /dev/a rw\n");
    let library = load(&world.roots);
    let groups = by_game(&library);
    let mut links = Links::default();
    links.choose(game(&groups, "SLES-03784"), &file);
    links.choose(game(&groups, "SLUS-00594"), &plain);
    links.remember(&associate::tests::checked(&file, "SLUS-00001", &mounts));
    let at = root.join("links.json");
    links.save(&at).unwrap();
    let read = Links::load(&at).unwrap();
    assert_eq!(read.chosen(game(&groups, "SLES-03784")), Some(&*file));
    assert_eq!(read.chosen(game(&groups, "SLUS-00594")), Some(&*plain));
    let text = fs::read_to_string(&at).unwrap();
    // An ordinary path is written as it always was.
    assert!(text.contains(&format!("\"{}\"", plain.display())));
    read.save(&at).unwrap();
    assert_eq!(fs::read_to_string(&at).unwrap(), text);

    // Backups: the save's own name, and names inside a folder card, one of
    // which only looks like such a record.
    let guard = Guard::default();
    let state = root.join(std::ffi::OsStr::from_bytes(b"caf\xe9.sav"));
    fs::write(&state, b"state").unwrap();
    let card = world.path("emulators/pcsx2/memcards/Folder.ps2");
    for name in [&b"caf\xe9"[..], b"hex:6162", b"hex:zz"] {
        let path = card
            .join("BASLUS-20915SNAKE")
            .join(std::ffi::OsStr::from_bytes(name));
        fs::write(path, name).unwrap();
    }
    fs::write(card.join("hex:61"), b"x").unwrap();
    let backups = root.join("data/backups");
    for source in [&state, &card] {
        back_up(source, &Describe::default(), &backups, &[], &guard).unwrap();
    }
    let listed = list_backups(&backups);
    assert_eq!(listed.len(), 2);
    for backup in &listed {
        assert!(backup.source == state || backup.source == card);
        assert_eq!(
            check_backup(backup, &guard).unwrap(),
            BackupCheck {
                intact: true,
                original: Original::Unchanged
            }
        );
    }
    let memory_card = root.join(std::ffi::OsStr::from_bytes(b"caf\xe9.mcd"));
    fs::write(&memory_card, ps1_card(&[ps1_save("BASLUS-00777S", 1, "T")])).unwrap();
    let made = back_up_card(&memory_card, &root.join("cards"), &[], &guard).unwrap();
    let check = check_card_backup(&made.record_file(), &guard).unwrap();
    assert!(check.detail.contains("exactly this content"), "{check:?}");
}

#[test]
fn sizes_in_a_damaged_record_do_not_overflow() {
    let record = serde_json::json!({
        "format_version": 1, "source": "/a", "what": "", "emulator": "",
        "product_code": null, "title": null, "created_unix_seconds": 1, "folder": true,
        "files": [
            {"name": "a", "size": u64::MAX, "sha256": ""},
            {"name": "b", "size": 2, "sha256": ""},
        ],
    });
    let backup: SaveBackup = serde_json::from_value(record).unwrap();
    assert_eq!(backup.total_bytes(), u64::MAX);
}

#[test]
fn a_linked_data_folder_is_used_before_anything_is_in_it() {
    let world = world();
    let root = real(&world);
    fs::create_dir_all(root.join("disk/emuwiz")).unwrap();
    symlink("disk/emuwiz", root.join("data")).unwrap();
    let guard = Guard::default();
    let data = root.join("data");
    let at = data.join("save-manager/links.json");
    guard.require_local_destination(&at).unwrap();
    Links::default().save(&at).unwrap();
    let card = root.join("emulators/duck-portable/memcards/Star Racer (Europe)_1.mcd");
    let folders = load(&world.roots).save_folders;
    back_up_card(&card, &data.join("memory-card-backups"), &folders, &guard).unwrap();
    let backups = data.join("save-backups");
    back_up(&card, &Describe::default(), &backups, &folders, &guard).unwrap();
    export_copy(&card, &data.join("save-exports"), &folders, &guard).unwrap();
    // What is not installed is not named, however home is spelt.
    let mut roots = world.roots.clone();
    symlink(root.join("emulators"), root.join("spelt")).unwrap();
    for profile in &mut roots.profiles {
        let rest = profile.root.strip_prefix(world.path("emulators")).unwrap();
        profile.root = root.join("spelt").join(rest);
    }
    assert_eq!(load(&roots).skipped, []);
}

#[test]
fn links_are_saved_only_over_what_was_read() {
    let world = world();
    let library = load(&world.roots);
    let groups = by_game(&library);
    let at = world.path("data/links.json");
    let (empty, mut one, mut two) = (Links::default(), Links::default(), Links::default());
    one.choose(game(&groups, "SLES-03784"), Path::new("/a"));
    two.choose(game(&groups, "SLES-03784"), Path::new("/b"));
    one.save_over(&empty, &at).unwrap();
    let text = fs::read(&at).unwrap();
    assert!(
        two.save_over(&empty, &at)
            .unwrap_err()
            .contains("Look again")
    );
    assert_eq!(fs::read(&at).unwrap(), text);
    two.save_over(&one, &at).unwrap();
    fs::write(&at, b"damaged").unwrap();
    assert!(one.save_over(&two, &at).is_err());
    assert_eq!(fs::read(&at).unwrap(), b"damaged");
}

#[test]
fn settings_behind_a_link_to_nowhere_protect_the_whole_install() {
    let mut world = world();
    let root = real(&world);
    let install = root.join("emulators/pcsx2-linked");
    fs::create_dir_all(&install).unwrap();
    symlink(root.join("not connected"), install.join("inis")).unwrap();
    world.roots.profiles.push(EmulatorProfile {
        emulator: StateEmulator::Pcsx2,
        root: install.clone(),
    });
    let library = load(&world.roots);
    let card = root.join("emulators/duck-portable/memcards/Star Racer (Europe)_1.mcd");
    let named = install.join("named by the settings");
    assert!(export_copy(&card, &named, &library.save_folders, &Guard::default()).is_err());
    assert!(
        library
            .skipped
            .iter()
            .any(|skipped| skipped.path.ends_with("inis/PCSX2.ini"))
    );
}

#[test]
fn a_folder_card_with_other_storage_inside_is_left_alone() {
    let mut world = world();
    let root = real(&world);
    let card = root.join("emulators/pcsx2/memcards/Folder.ps2");
    let inside = card.join("BASLUS-20915SNAKE");
    let backups = root.join("data/backups");
    let backup = back_up(
        &card,
        &Describe::default(),
        &backups,
        &[],
        &Guard::default(),
    )
    .unwrap();
    let guard = remote(&inside);
    let touched = watch(&inside);
    assert!(back_up(&card, &Describe::default(), &backups, &[], &guard).is_err());
    assert!(export_copy(&card, &root.join("data/exports"), &[], &guard).is_err());
    let check = check_backup(&backup, &guard).unwrap();
    assert!(check.intact && matches!(check.original, Original::NotRead(_)));
    assert!(check_backup(&backup, &remote(&backup.location.join("content"))).is_err());
    world.roots.guard = guard;
    let library = load(&world.roots);
    assert!(!touched.touched());
    assert!(library.skipped.iter().any(|skipped| {
        skipped.path.ends_with("Folder.ps2") && skipped.because.contains("mounted inside")
    }));
}

/// Read-only look at real save copies: point `EMUWIZ_SAVE_LIBRARY_SAMPLE` at
/// a folder holding `duckstation/`, `pcsx2/` and `home/` copies.
#[test]
#[ignore = "needs a folder of disposable copies"]
fn real_copies_load() {
    let Some(sample) = std::env::var_os("EMUWIZ_SAVE_LIBRARY_SAMPLE").map(PathBuf::from) else {
        return;
    };
    let library = load(&SearchRoots {
        profiles: vec![
            EmulatorProfile {
                emulator: StateEmulator::DuckStation,
                root: sample.join("duckstation"),
            },
            EmulatorProfile {
                emulator: StateEmulator::Pcsx2,
                root: sample.join("pcsx2"),
            },
        ],
        standard: Some((
            sample.join("home"),
            sample.join("home/.config"),
            sample.join("home/.local/share"),
        )),
        ..SearchRoots::default()
    });
    println!("problems: {:#?}", library.problems);
    for game in by_game(&library) {
        println!("{:?} {}", game.product_code, game.title);
        for at in &game.entries {
            let entry = &library.entries[*at];
            let shot = entry.is_state().then(|| {
                let emulator = if entry.emulator == "PCSX2" {
                    StateEmulator::Pcsx2
                } else {
                    StateEmulator::DuckStation
                };
                screenshot(emulator, &entry.source)
                    .map(|shot| shot.map(|shot| (shot.width, shot.height)))
            });
            println!("   {:?} {:?} {shot:?}", entry.kind, entry.title);
        }
    }
    assert!(!library.entries.is_empty());
}

/// The real header of a PCSX2 v2.6.3 state: method 93 (zstd), 40 compressed bytes.
const PCSX2_V263_FRAME: [u8; 40] = [
    0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x58, 0xfd, 0x00, 0x00, 0xc8, 0x00, 0x00, 0x55, 0x9a, 0x76, 0x32,
    0x2e, 0x36, 0x2e, 0x33, 0x00, 0x90, 0x59, 0x70, 0x00, 0x00, 0x46, 0x5c, 0x3b, 0x6a, 0x00, 0x01,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x0d, 0xc0, 0x04,
];

#[test]
fn a_pcsx2_state_names_the_version_that_made_it_and_the_entry_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("SLUS-20915 (AA31B5BF).01.p2s");
    // A zip whose version record is method 93, as PCSX2 writes it.
    let record = zstd_member_zip(&PCSX2_V263_FRAME, 36);
    fs::write(&path, record).unwrap();
    let info = states::read_state(StateEmulator::Pcsx2, &path).unwrap();
    assert_eq!(info.made_by.as_deref(), Some("2.6.3"));
    // A plain record (the older test shape) names no version: no claim made.
    let plain = dir.path().join("plain.p2s");
    pcsx2_state(&plain, None);
    assert_eq!(
        states::read_state(StateEmulator::Pcsx2, &plain)
            .unwrap()
            .made_by,
        None
    );
}

/// One-member zip with the member's raw bytes as given, method 93.
fn zstd_member_zip(frame: &[u8], uncompressed: u32) -> Vec<u8> {
    let name = b"PCSX2 Savestate Version.id";
    let mut out = Vec::new();
    let crc = 0u32;
    out.extend(0x0403_4b50u32.to_le_bytes());
    out.extend([20u8, 0, 0, 8]);
    out.extend(93u16.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend(crc.to_le_bytes());
    out.extend((frame.len() as u32).to_le_bytes());
    out.extend(uncompressed.to_le_bytes());
    out.extend((name.len() as u16).to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend(name);
    out.extend(frame);
    let central_at = out.len() as u32;
    out.extend(0x0201_4b50u32.to_le_bytes());
    out.extend([20u8, 0, 20, 0, 0, 8]);
    out.extend(93u16.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend(crc.to_le_bytes());
    out.extend((frame.len() as u32).to_le_bytes());
    out.extend(uncompressed.to_le_bytes());
    out.extend((name.len() as u16).to_le_bytes());
    out.extend([0u8; 12]);
    out.extend(0u32.to_le_bytes());
    out.extend(name);
    let central_len = out.len() as u32 - central_at;
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend(1u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(central_len.to_le_bytes());
    out.extend(central_at.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

#[test]
fn found_cards_are_exactly_the_cards_load_reads() {
    let world = world();
    let library = load(&world.roots);
    assert!(!library.cards.is_empty(), "the fixture holds cards");
    let mut read: Vec<PathBuf> = library.cards.iter().map(|card| card.path.clone()).collect();
    read.sort();
    let mut found: Vec<PathBuf> = found_cards(&world.roots)
        .into_iter()
        .map(|card| card.path)
        .collect();
    found.sort();
    assert_eq!(
        found, read,
        "one search feeds both the list and the reading"
    );
}

#[test]
fn dreamcast_saves_are_listed_and_grouped_by_their_file() {
    use crate::memory_card_manager::vmu::tests::test_card;
    let folder = tempfile::tempdir().unwrap();
    let card = folder.path().join("vmu_save_A1.bin");
    std::fs::write(&card, test_card()).unwrap();
    let mut library = SaveLibrary::default();
    let found = discovery::find_cards_in(folder.path(), Some("Flycast"));
    assert_eq!(found.len(), 1);
    read_card(&found[0], &mut library);
    assert_eq!(
        library.cards[0].free_space.as_deref(),
        Some("196 of 200 blocks free")
    );
    assert_eq!(
        library.icons[&(card.clone(), "EMUWIZ__DEMO".to_string())]
            .frames
            .len(),
        3
    );
    let games = by_game(&library);
    assert_eq!(games.len(), 1);
    assert_eq!(games[0].platform, CardPlatform::Dreamcast);
    assert_eq!(games[0].vmu_file.as_deref(), Some("EMUWIZ__DEMO"));
    assert_eq!(games[0].title, "Animated test sv");
}

/// RetroArch's save states are not read: their folders (the usual one and
/// the one its settings name) are listed as not read, and settings that
/// cannot be read are a problem, so neither is ever taken for "no saves".
#[test]
fn retroarch_states_and_unreadable_settings_are_named_not_taken_for_none() {
    let mut world = world();
    world.roots.guard.fixed = Some(storage::Mounts::parse(
        "1 1 0:1 / / rw - ext4 /dev/a rw\n".as_bytes(),
    ));
    let config = world.path("emulators/home/.config/retroarch");
    let usual = config.join("states");
    let elsewhere = world.path("elsewhere/states");
    fs::create_dir_all(&usual).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(
        config.join("retroarch.cfg"),
        format!("savestate_directory = \"{}\"\n", elsewhere.display()),
    )
    .unwrap();
    let library = load(&world.roots);
    for folder in [&usual, &elsewhere] {
        assert!(
            library
                .not_read
                .iter()
                .any(|named| named.path == *folder && named.because == RETROARCH_STATES_NOT_READ),
            "{folder:?} in {:?}",
            library.not_read
        );
    }
    assert!(
        !library
            .problems
            .iter()
            .any(|problem| problem.starts_with("RetroArch settings")),
        "{:?}",
        library.problems
    );

    fs::remove_file(config.join("retroarch.cfg")).unwrap();
    fs::create_dir(config.join("retroarch.cfg")).unwrap();
    let library = load(&world.roots);
    assert!(
        library
            .problems
            .iter()
            .any(|problem| problem.starts_with("RetroArch settings could not be read")),
        "{:?}",
        library.problems
    );
    assert!(library.not_read.iter().any(|named| named.path == usual));
}

/// Review X2: an emulator launcher that is a link onto a drive that does not
/// answer holds up neither the portable-install look nor a folder listing:
/// both go through the check's gate first, and the place is named.
#[test]
fn a_launcher_linked_to_a_silent_drive_holds_up_nothing() {
    use crate::bounded_paths::{PathGate, with_gate};
    use crate::repair::duplicate_storage::StorageMap;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    let home = tempfile::tempdir().unwrap();
    let launcher = home.path().join("pcsx2-qt");
    symlink("/net-x2-test/pcsx2/pcsx2-qt", &launcher).unwrap();
    let gate = Arc::new(PathGate::with(
        StorageMap::from_mountinfo(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:52 / /net-x2-test rw - nfs4 a:/x rw\n",
        ),
        Duration::from_millis(200),
        Duration::MAX,
    ));
    // The drive hangs: its first look never answers.
    let (release, held) = std::sync::mpsc::channel::<()>();
    let _ = gate.ask(Path::new("/net-x2-test/x"), move || held.recv().is_ok());
    let guard = Guard {
        fixed: Some(storage::Mounts::parse(b"1 1 8:1 / / rw - ext4 /dev/a rw\n")),
    };
    let started = Instant::now();
    with_gate(&gate, || {
        assert_eq!(portable_folder(&launcher, "portable.ini", &guard), None);
        assert!(listed(&launcher.join("memcards"), &guard).is_empty());
    });
    assert!(started.elapsed() < Duration::from_secs(2), "held up");
    assert!(
        gate.not_answering()
            .iter()
            .any(|(path, _)| path == &launcher),
        "{:?}",
        gate.not_answering()
    );
    let _ = release.send(());
}

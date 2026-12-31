use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::dat::rom_organisation::playlist_follow::{FollowKind, follow_folder_and_record};

const LIST: &str = "<?xml version=\"1.0\"?>\n<gameList>\n\t<game>\n\t\t<path>./Old &amp; Bold.gg</path>\n\t\t<name>Old &amp; Bold</name>\n\t\t<image>./covers/Old &amp; Bold.png</image>\n\t\t<manual>./manuals/Old &amp; Bold.pdf</manual>\n\t\t<screenshot>assets/screenshots/Old &amp; Bold.jpg</screenshot>\n\t</game>\n\t<game>\n\t\t<path>./Other.gg</path>\n\t\t<image>./covers/Other.png</image>\n\t</game>\n</gameList>\n";

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

struct Folder {
    temp: tempfile::TempDir,
    moves: BTreeMap<PathBuf, PathBuf>,
}

/// The layout after the game itself has been renamed.
fn renamed() -> Folder {
    let temp = tempfile::tempdir().unwrap();
    let games = temp.path().join("gamegear");
    for file in [
        "New.gg",
        "Other.gg",
        "covers/Old & Bold.png",
        "covers/Other.png",
        "manuals/Old & Bold.pdf",
        "assets/screenshots/Old & Bold.jpg",
    ] {
        write(&games.join(file), file);
    }
    write(&games.join("gamelist.xml"), LIST);
    let moves = BTreeMap::from([(games.join("Old & Bold.gg"), games.join("New.gg"))]);
    Folder { temp, moves }
}

fn follow(folder: &Folder, kind: FollowKind, moves: &BTreeMap<PathBuf, PathBuf>) -> String {
    let journal = folder.temp.path().join("journal");
    follow_folder_and_record(false, &journal, &["one"], kind, moves).unwrap_or_default()
}

#[test]
fn artwork_manuals_and_the_gamelist_follow_a_rename_and_its_undo() {
    let folder = renamed();
    let games = folder.temp.path().join("gamegear");
    let line = follow(&folder, FollowKind::Follow, &folder.moves);
    assert!(line.contains("3 artwork or manual files"), "{line}");
    for file in [
        "covers/New.png",
        "manuals/New.pdf",
        "assets/screenshots/New.jpg",
    ] {
        assert!(games.join(file).is_file(), "{file}");
    }
    assert!(games.join("covers/Other.png").is_file());
    let list = std::fs::read_to_string(games.join("gamelist.xml")).unwrap();
    assert_eq!(
        list,
        LIST.replace("<path>./Old &amp; Bold.gg", "<path>./New.gg")
            .replace("covers/Old &amp; Bold.png", "covers/New.png")
            .replace("manuals/Old &amp; Bold.pdf", "manuals/New.pdf")
            .replace("screenshots/Old &amp; Bold.jpg", "screenshots/New.jpg")
    );
    let back = folder
        .moves
        .iter()
        .map(|(old, new)| (new.clone(), old.clone()))
        .collect();
    follow(&folder, FollowKind::Undo, &back);
    assert!(games.join("covers/Old & Bold.png").is_file());
    assert!(games.join("manuals/Old & Bold.pdf").is_file());
    assert!(!games.join("covers/New.png").exists());
    assert_eq!(
        std::fs::read_to_string(games.join("gamelist.xml")).unwrap(),
        LIST
    );
}

#[test]
fn media_that_could_belong_to_another_file_or_would_replace_one_is_left() {
    let folder = renamed();
    let games = folder.temp.path().join("gamegear");
    write(&games.join("Old & Bold.txt"), "another file of this name");
    let line = follow(&folder, FollowKind::Follow, &folder.moves);
    assert!(line.contains("shares the name"), "{line}");
    assert!(games.join("covers/Old & Bold.png").is_file());

    let folder = renamed();
    let games = folder.temp.path().join("gamegear");
    write(&games.join("covers/New.png"), "someone else's");
    follow(&folder, FollowKind::Follow, &folder.moves);
    assert!(games.join("covers/Old & Bold.png").is_file());
    assert!(games.join("manuals/New.pdf").is_file());
    assert_eq!(
        std::fs::read_to_string(games.join("covers/New.png")).unwrap(),
        "someone else's"
    );
    let list = std::fs::read_to_string(games.join("gamelist.xml")).unwrap();
    assert!(list.contains("covers/Old &amp; Bold.png"), "{list}");
}

/// A byte-order mark shifts nothing, and is kept.
#[test]
fn a_gamelist_with_a_byte_order_mark_is_followed() {
    let folder = Path::new("/games");
    let list = "\u{feff}<gameList><game><name>\u{30bc}\u{30eb}\u{30c0}</name><path>./a.gg</path></game></gameList>";
    let renames = BTreeMap::from([(folder.join("a.gg"), folder.join("b.gg"))]);
    let (text, count) = super::gamelist_text(list, folder, &renames)
        .unwrap()
        .unwrap();
    assert_eq!((text, count), (list.replace("./a.gg", "./b.gg"), 1));
    let es_de = crate::es_de_gamelist_relink::relink_text(
        list,
        "gamegear",
        &[PathBuf::from("/roms")],
        &BTreeMap::from([(
            PathBuf::from("/roms/gamegear/a.gg"),
            PathBuf::from("/roms/gamegear/b.gg"),
        )]),
    )
    .unwrap()
    .unwrap();
    assert_eq!(es_de.0, list.replace("./a.gg", "./b.gg"));
}

/// Only the games an Undo put back get their artwork back.
#[test]
fn a_partial_undo_leaves_the_artwork_of_games_still_renamed() {
    let temp = tempfile::tempdir().unwrap();
    let games = temp.path().join("gamegear");
    for file in ["A.gg", "B.gg", "covers/a.png", "covers/b.png"] {
        write(&games.join(file), file);
    }
    let folder = Folder {
        temp,
        moves: BTreeMap::from([
            (games.join("a.gg"), games.join("A.gg")),
            (games.join("b.gg"), games.join("B.gg")),
        ]),
    };
    follow(&folder, FollowKind::Follow, &folder.moves);
    // Only "a" came back.
    let back = BTreeMap::from([(games.join("A.gg"), games.join("a.gg"))]);
    follow(&folder, FollowKind::Undo, &back);
    assert!(games.join("covers/a.png").is_file());
    assert!(games.join("covers/B.png").is_file());
    assert!(!games.join("covers/b.png").exists());
}

/// An Undo whose follow did not happen (the app closed, or ES-DE was open)
/// is finished by a later run, from what is on disk, and only once.
#[test]
fn a_follow_that_did_not_complete_can_be_run_again() {
    use crate::dat::rom_organisation::playlist_follow::mark_follow_pending;
    let folder = renamed();
    let games = folder.temp.path().join("gamegear");
    let journal = folder.temp.path().join("journal");
    // ES-DE open: nothing is changed, and it says so.
    let line =
        follow_folder_and_record(true, &journal, &["one"], FollowKind::Follow, &folder.moves)
            .unwrap();
    assert!(line.contains("ES-DE may be open"), "{line}");
    assert!(games.join("covers/Old & Bold.png").is_file());
    mark_follow_pending(&journal, "one");
    // Running the same follow again, ES-DE closed, finishes it; a third run
    // finds nothing to do.
    follow(&folder, FollowKind::Follow, &folder.moves);
    assert!(games.join("covers/New.png").is_file());
    let list = std::fs::read_to_string(games.join("gamelist.xml")).unwrap();
    follow(&folder, FollowKind::Follow, &folder.moves);
    assert_eq!(
        std::fs::read_to_string(games.join("gamelist.xml")).unwrap(),
        list
    );
}

/// A game renamed inside its own folder while a second copy (or a link) of
/// it with the old name sits in the system folder: the system folder's media
/// is named for that copy and stays with it. It is not reported as left: the
/// hundreds of such pictures and manuals were listed after a rename.
/// Another kind of file with the name still refuses, as before.
#[test]
fn media_named_for_an_unrenamed_copy_stays_with_it_and_is_not_reported() {
    let temp = tempfile::tempdir().unwrap();
    let system = temp.path().join("computer");
    write(
        &system.join("Space Game (Maker)/Space Game (1990).zip"),
        "renamed",
    );
    write(
        &system.join("Space Game [FD].zip"),
        "the copy beside the folder",
    );
    write(&system.join("covers/Space Game [FD].png"), "cover");
    write(&system.join("manuals/Space Game [FD].pdf"), "manual");
    let moves: BTreeMap<PathBuf, PathBuf> = [(
        system.join("Space Game (Maker)/Space Game [FD].zip"),
        system.join("Space Game (Maker)/Space Game (1990).zip"),
    )]
    .into();
    let plan = super::plan(&moves);
    assert!(plan.renames.is_empty(), "{:?}", plan.renames);
    assert!(plan.refused.is_empty(), "{:?}", plan.refused);
    assert_eq!(plan.not_ours, 2);
    assert!(system.join("covers/Space Game [FD].png").is_file());

    // A file of another kind with the old name: still left, with why.
    std::fs::remove_file(system.join("Space Game [FD].zip")).unwrap();
    write(&system.join("Space Game [FD].txt"), "notes");
    let plan = super::plan(&moves);
    assert!(plan.renames.is_empty());
    assert_eq!(plan.not_ours, 0);
    assert!(
        plan.refused
            .iter()
            .all(|(_, why)| why.contains("shares the name")),
        "{:?}",
        plan.refused
    );
    assert_eq!(plan.refused.len(), 2);
}

#[test]
fn a_kept_alternative_picture_follows_its_game() {
    let dir = tempfile::tempdir().unwrap();
    let covers = dir.path().join("covers");
    std::fs::create_dir(&covers).unwrap();
    for name in [
        "Old.png",
        "Old (alternative).png",
        "Old (alternative 2).png",
    ] {
        std::fs::write(covers.join(name), name).unwrap();
    }
    std::fs::write(dir.path().join("New.tap"), "game").unwrap();
    let moves = std::collections::BTreeMap::from([(
        dir.path().join("Old.tap"),
        dir.path().join("New.tap"),
    )]);
    let mut renamed: Vec<_> = super::plan(&moves)
        .renames
        .into_iter()
        .map(|(_, to)| to.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    renamed.sort();
    assert_eq!(
        renamed,
        [
            "New (alternative 2).png",
            "New (alternative).png",
            "New.png"
        ]
    );
}

#[test]
fn the_media_look_tells_its_progress_and_stops_when_cancelled() {
    use std::sync::atomic::AtomicBool;
    let folder = renamed();
    let mut told = Vec::new();
    let all = crate::rom_folder_media::plan_watching(
        &folder.moves,
        &mut |done, of| told.push((done, of)),
        &AtomicBool::new(false),
        false,
    );
    assert_eq!(all.renames.len(), 3, "an uncancelled look finds the media");
    assert!(!told.is_empty(), "progress is told");
    assert!(told.iter().all(|(done, of)| done <= of), "{told:?}");
    let mut after_stop = 0;
    let stopped = crate::rom_folder_media::plan_watching(
        &folder.moves,
        &mut |_, _| after_stop += 1,
        &AtomicBool::new(true),
        false,
    );
    assert!(stopped.renames.is_empty(), "a stopped look finds nothing");
    assert_eq!(after_stop, 0, "a stopped look tells nothing more");
}

#[test]
fn a_kept_alternative_picture_follows_its_game() {
    let dir = tempfile::tempdir().unwrap();
    let covers = dir.path().join("covers");
    std::fs::create_dir(&covers).unwrap();
    for name in [
        "Old.png",
        "Old (alternative).png",
        "Old (alternative 2).png",
    ] {
        std::fs::write(covers.join(name), name).unwrap();
    }
    std::fs::write(dir.path().join("New.tap"), "game").unwrap();
    let moves = std::collections::BTreeMap::from([(
        dir.path().join("Old.tap"),
        dir.path().join("New.tap"),
    )]);
    let mut renamed: Vec<_> = super::plan(&moves)
        .renames
        .into_iter()
        .map(|(_, to)| to.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    renamed.sort();
    assert_eq!(
        renamed,
        [
            "New (alternative 2).png",
            "New (alternative).png",
            "New.png"
        ]
    );
}

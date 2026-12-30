use super::*;
use std::fs;

fn seven_zip(path: &Path, files: &[&str]) {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    let mut writer = ArchiveWriter::new(fs::File::create(path).unwrap()).unwrap();
    for name in files {
        let bytes = name.as_bytes();
        let mut entry = ArchiveEntry::new_file(name);
        entry.size = bytes.len() as u64;
        writer
            .push_archive_entry(entry, Some(std::io::Cursor::new(bytes)))
            .unwrap();
    }
    writer.finish().unwrap();
}

/// What is said of an archive holding `files`, matched by `checked`.
fn said(files: &[&str], checked: Option<&str>) -> Result<(), TitleOnly> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Made Up Game.7z");
    seven_zip(&path, files);
    let before = fs::read(&path).unwrap();
    let said = one_local_game(&path, "SNES", checked, &AtomicBool::new(false));
    assert_eq!(fs::read(&path).unwrap(), before, "only read");
    said
}

#[test]
fn one_game_with_its_papers_may_be_renamed() {
    assert_eq!(said(&["Game.sfc"], Some("Game.sfc")), Ok(()));
    assert_eq!(said(&["Game.sfc"], None), Ok(()));
    assert_eq!(said(&["Game.sfc", "read me.TXT", "box.png"], None), Ok(()));
}

#[test]
fn a_collection_or_an_archive_with_other_files_keeps_its_name() {
    let several = Err(TitleOnly::SeveralGames);
    assert_eq!(said(&["One.sfc", "Two.sfc"], Some("One.sfc")), several);
    // The game is known, but nobody can say what the other file is.
    assert_eq!(said(&["Game.sfc", "other.xyz"], None), several);
    assert_eq!(said(&["other.xyz"], None), several);
}

#[test]
fn an_archive_that_holds_another_game_than_was_checked_keeps_its_name() {
    assert_eq!(
        said(&["New.sfc"], Some("Old.sfc")),
        Err(TitleOnly::ChangedSinceCheck)
    );
}

#[test]
fn parts_of_a_split_archive_keep_their_names() {
    for name in [
        "Game.part1.rar",
        "Game.part02.RAR",
        "Game.r00",
        "Game.7z.001",
    ] {
        assert_eq!(
            named_as_one_archive(Path::new(name)),
            Err(TitleOnly::Split),
            "{name}"
        );
    }
    for name in ["Game.rar", "The part.rar", "Game.part.rar"] {
        assert_eq!(
            named_as_one_archive(Path::new(name)),
            Ok(Format::Rar),
            "{name}"
        );
    }
    assert_eq!(
        named_as_one_archive(Path::new("Game.7Z")),
        Ok(Format::SevenZip)
    );
    // The first file of an old split RAR is named like a whole one.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Game.rar");
    fs::write(&path, b"Rar!\x1a\x07\x01\x00").unwrap();
    fs::write(dir.path().join("Game.r00"), b"x").unwrap();
    assert_eq!(
        one_local_game(&path, "SNES", None, &AtomicBool::new(false)),
        Err(TitleOnly::Split)
    );
}

#[test]
fn a_damaged_or_misnamed_archive_or_a_link_keeps_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let never = AtomicBool::new(false);
    let unreadable = Err(TitleOnly::Unreadable);
    let damaged = dir.path().join("Damaged.7z");
    fs::write(&damaged, [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C, 0, 0]).unwrap();
    assert_eq!(one_local_game(&damaged, "SNES", None, &never), unreadable);
    let whole = dir.path().join("Whole.7z");
    seven_zip(&whole, &["Game.sfc"]);
    let misnamed = dir.path().join("Misnamed.rar");
    fs::copy(&whole, &misnamed).unwrap();
    assert_eq!(one_local_game(&misnamed, "SNES", None, &never), unreadable);
    let link = dir.path().join("Link.7z");
    std::os::unix::fs::symlink(&whole, &link).unwrap();
    assert_eq!(one_local_game(&link, "SNES", None, &never), unreadable);
}

#[test]
fn an_archive_nobody_checked_or_that_is_mounted_keeps_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    let path = root.join("Game.7z");
    seven_zip(&path, &["Game.sfc"]);
    let none = ArchiveMounts::default();
    assert_eq!(
        known(&db, 1, &path, &none).unwrap(),
        Err(TitleOnly::NotIdentified)
    );
    let info = format!("1 2 0:1 / {}/shown rw - fuse ratarmount rw", root.display());
    let program = vec![vec![
        "ratarmount".to_string(),
        path.display().to_string(),
        format!("{}/shown", root.display()),
    ]];
    let mounts = ArchiveMounts::parse_with(&info, &program);
    assert_eq!(
        known(&db, 1, &path, &mounts).unwrap(),
        Err(TitleOnly::Mounted)
    );
    // Which archive a mount serves cannot always be told: then none is moved.
    let unknown = ArchiveMounts::parse_with(&info, &[]);
    assert_eq!(
        known(&db, 1, &path, &unknown).unwrap(),
        Err(TitleOnly::Mounted)
    );
    let inside = root.join("shown/Game.7z");
    assert_eq!(
        known(&db, 1, &inside, &mounts).unwrap(),
        Err(TitleOnly::Mounted)
    );
}

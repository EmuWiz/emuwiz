use super::*;
use std::fs;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

fn put(root: &Path, system: &str, folder: &str, stem: &str, bytes: &[u8]) -> PathBuf {
    let dir = root.join(system).join(folder);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{stem}.png"));
    fs::write(&path, bytes).unwrap();
    path
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| name.to_string()).collect()
}

const SNES: &str = "Nintendo - Super Nintendo Entertainment System";

#[test]
fn a_verified_game_gets_the_pictures_already_on_disk_by_its_catalogue_name() {
    let root = tempfile::tempdir().unwrap();
    let cover = put(
        root.path(),
        SNES,
        "Named_Boxarts",
        "Sonic _ Knuckles_ What_ (USA)",
        PNG,
    );
    let snap = put(
        root.path(),
        SNES,
        "Named_Snaps",
        "Sonic _ Knuckles_ What_ (USA)",
        PNG,
    );
    let thumbnails = LocalThumbnails::index(&[root.path().to_path_buf()]);
    let found = thumbnails.find("SNES", &names(&["Sonic & Knuckles: What? (USA)"]));
    let by_kind: Vec<_> = found.iter().map(|t| (t.kind, t.path.clone())).collect();
    assert_eq!(
        by_kind,
        vec![
            (AssetKind::CoverFront, cover),
            (AssetKind::Screenshot, snap)
        ]
    );
    assert_eq!(
        known_assets(&found),
        BTreeSet::from([AssetKind::CoverFront, AssetKind::Screenshot])
    );
    // Used in place: nothing was added beside the front end's own files.
    assert_eq!(
        fs::read_dir(root.path().join(SNES).join("Named_Boxarts"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn nothing_is_offered_without_a_verified_name_or_on_another_system() {
    let root = tempfile::tempdir().unwrap();
    put(root.path(), SNES, "Named_Boxarts", "Zed (USA)", PNG);
    let thumbnails = LocalThumbnails::index(&[root.path().to_path_buf()]);
    assert!(thumbnails.find("SNES", &[]).is_empty());
    assert!(
        thumbnails
            .find("SNES", &names(&["Zed (Europe)"]))
            .is_empty()
    );
    assert!(
        thumbnails
            .find("MegaDrive", &names(&["Zed (USA)"]))
            .is_empty()
    );
    assert!(
        thumbnails
            .find("No Such Platform", &names(&["Zed (USA)"]))
            .is_empty()
    );
}

#[test]
fn a_link_leaving_its_folder_a_folder_or_a_file_that_is_not_a_png_is_never_offered() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let outside = elsewhere.path().join("private.png");
    fs::write(&outside, PNG).unwrap();
    let dir = root.path().join(SNES).join("Named_Boxarts");
    fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("Linked (USA).png")).unwrap();
    fs::create_dir_all(dir.join("Folder (USA).png")).unwrap();
    put(
        root.path(),
        SNES,
        "Named_Boxarts",
        "Jpeg (USA)",
        b"\xff\xd8\xff\xe0 not a png",
    );
    put(root.path(), SNES, "Named_Boxarts", "Empty (USA)", b"");
    let thumbnails = LocalThumbnails::index(&[root.path().to_path_buf()]);
    for name in ["Linked (USA)", "Folder (USA)", "Jpeg (USA)", "Empty (USA)"] {
        assert!(
            thumbnails.find("SNES", &names(&[name])).is_empty(),
            "{name} was offered"
        );
    }
}

#[test]
fn a_regional_alias_link_to_a_picture_in_the_same_folder_is_followed_to_that_picture() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(SNES).join("Named_Boxarts");
    let target = put(root.path(), SNES, "Named_Boxarts", "Zed (USA)", PNG);
    std::os::unix::fs::symlink("Zed (USA).png", dir.join("Zed (USA, Europe).png")).unwrap();
    // A link into another system's folder is not this folder's picture,
    // and neither is a chain of links that ends outside it.
    put(
        root.path(),
        "Sega - Game Gear",
        "Named_Boxarts",
        "Other (USA)",
        PNG,
    );
    std::os::unix::fs::symlink(
        "../../Sega - Game Gear/Named_Boxarts/Other (USA).png",
        dir.join("Other (USA).png"),
    )
    .unwrap();
    std::os::unix::fs::symlink("Other (USA).png", dir.join("Chain (USA).png")).unwrap();
    let thumbnails = LocalThumbnails::index(&[root.path().to_path_buf()]);
    let found = thumbnails.find("SNES", &names(&["Zed (USA, Europe)"]));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].path, fs::canonicalize(&target).unwrap());
    for name in ["Other (USA)", "Chain (USA)"] {
        assert!(
            thumbnails.find("SNES", &names(&[name])).is_empty(),
            "{name} was offered"
        );
    }
}

#[test]
fn a_linked_system_folder_is_not_followed() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    put(elsewhere.path(), "x", "Named_Boxarts", "Zed (USA)", PNG);
    std::os::unix::fs::symlink(elsewhere.path().join("x"), root.path().join(SNES)).unwrap();
    let thumbnails = LocalThumbnails::index(&[root.path().to_path_buf()]);
    assert!(thumbnails.find("SNES", &names(&["Zed (USA)"])).is_empty());
}

#[test]
fn a_second_folder_fills_what_the_first_lacks_and_the_first_wins_otherwise() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let cover = put(first.path(), SNES, "Named_Boxarts", "Zed (USA)", PNG);
    put(second.path(), SNES, "Named_Boxarts", "Zed (USA)", PNG);
    let title = put(second.path(), SNES, "Named_Titles", "Zed (USA)", PNG);
    let thumbnails =
        LocalThumbnails::index(&[first.path().to_path_buf(), second.path().to_path_buf()]);
    let found = thumbnails.find("SNES", &names(&["Zed (USA)"]));
    let by_kind: Vec<_> = found.iter().map(|t| (t.kind, t.path.clone())).collect();
    assert_eq!(
        by_kind,
        vec![
            (AssetKind::CoverFront, cover),
            (AssetKind::TitleScreen, title)
        ]
    );
}

#[test]
fn a_picture_removed_after_indexing_is_simply_not_offered() {
    let root = tempfile::tempdir().unwrap();
    let cover = put(root.path(), SNES, "Named_Boxarts", "Zed (USA)", PNG);
    let thumbnails = LocalThumbnails::index(&[root.path().to_path_buf()]);
    fs::remove_file(&cover).unwrap();
    assert!(thumbnails.find("SNES", &names(&["Zed (USA)"])).is_empty());
}

#[test]
fn the_engine_is_told_not_to_download_what_is_already_here_for_a_verified_game_only() {
    use crate::metadata_engine::evidence::{GameKey, VerifiedName};
    let root = tempfile::tempdir().unwrap();
    put(root.path(), SNES, "Named_Boxarts", "Zed (USA)", PNG);
    let thumbnails = LocalThumbnails::index(&[root.path().to_path_buf()]);
    let mut evidence = GameEvidence::new(GameKey::from_path(Path::new("/games/zed.sfc")));
    evidence.platform = Some("SNES".into());
    // A title hint, however exact, is not a verified name.
    evidence.title_hint = Some("Zed (USA)".into());
    assert_eq!(thumbnails.known_for(&evidence), KnownFacts::default());
    evidence.verified = Some(VerifiedName {
        name: "Zed (USA)".into(),
        source: "No-Intro".into(),
    });
    assert_eq!(
        thumbnails.known_for(&evidence).assets,
        BTreeSet::from([AssetKind::CoverFront])
    );
}

#[test]
fn missing_folders_give_an_empty_index() {
    let root = tempfile::tempdir().unwrap();
    let thumbnails = LocalThumbnails::index(&[root.path().join("absent")]);
    assert!(thumbnails.is_empty());
    assert!(thumbnails.roots().is_empty());
}

//! Explicit gamelist media tags follow a renamed picture. Scratch folders only.

use super::*;
use crate::es_de_media_follow::{apply_following_tags, plan};
use std::collections::BTreeMap;

struct Scratch {
    _temp: tempfile::TempDir,
    roms: PathBuf,
    media: PathBuf,
    gamelists: PathBuf,
}

fn scratch() -> Scratch {
    let temp = tempfile::tempdir().unwrap();
    let roms = temp.path().join("ROMs");
    let media = temp.path().join("ES-DE/downloaded_media");
    let gamelists = temp.path().join("ES-DE/gamelists");
    std::fs::create_dir_all(roms.join("snes")).unwrap();
    std::fs::create_dir_all(gamelists.join("snes")).unwrap();
    Scratch {
        _temp: temp,
        roms,
        media,
        gamelists,
    }
}

fn put(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn moves(s: &Scratch) -> BTreeMap<PathBuf, PathBuf> {
    BTreeMap::from([(s.roms.join("snes/Old.sfc"), s.roms.join("snes/New.sfc"))])
}

fn run(s: &Scratch) -> (crate::retroarch_playlist_relink::RelinkReport, Vec<String>) {
    let roots = vec![s.roms.clone()];
    let plan = plan(&s.media, &s.gamelists, &roots, &moves(s));
    apply_following_tags(&plan, &s.media, &s.gamelists, &roots, 1)
}

const BEFORE: &str = "<?xml version=\"1.0\"?>\n<gameList>\n  <!-- keep me -->\n  <game>\n    <path>./Old.sfc</path>\n    <image>{TAG}</image>\n    <name>Old &amp; Fun</name>\n  </game>\n</gameList>\n";

fn gamelist(s: &Scratch, tag: &str) -> PathBuf {
    let file = s.gamelists.join("snes/gamelist.xml");
    put(&file, BEFORE.replace("{TAG}", tag).as_bytes());
    file
}

#[test]
fn the_tag_and_the_picture_are_renamed_together_and_the_rest_is_byte_for_byte() {
    let s = scratch();
    put(&s.media.join("snes/covers/Old.png"), b"c");
    let file = gamelist(&s, "./covers/Old.png");
    let before = std::fs::read_to_string(&file).unwrap();
    let (report, notes) = run(&s);
    assert_eq!(report.items, 1, "{report:?} {notes:?}");
    assert!(s.media.join("snes/covers/New.png").exists());
    assert!(!s.media.join("snes/covers/Old.png").exists());
    let after = std::fs::read_to_string(&file).unwrap();
    assert_eq!(after, before.replace("covers/Old.png", "covers/New.png"));
    assert!(notes.iter().any(|n| n.contains("tag")), "{notes:?}");
    let backups: Vec<_> = std::fs::read_dir(file.parent().unwrap())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains("emuwiz-before"))
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(std::fs::read_to_string(backups[0].path()).unwrap(), before);
}

#[test]
fn an_absolute_tag_is_followed_and_keeps_its_folder() {
    let s = scratch();
    put(&s.media.join("snes/covers/Old.png"), b"c");
    let tag = s.media.join("snes/covers/Old.png");
    let file = gamelist(&s, &tag.to_string_lossy());
    let (report, _) = run(&s);
    assert_eq!(report.items, 1);
    assert!(
        std::fs::read_to_string(&file).unwrap().contains(
            &s.media
                .join("snes/covers/New.png")
                .to_string_lossy()
                .into_owned()
        )
    );
}

#[test]
fn a_picture_that_several_tags_name_is_kept_and_nothing_changes() {
    let s = scratch();
    put(&s.media.join("snes/covers/Old.png"), b"c");
    let file = s.gamelists.join("snes/gamelist.xml");
    let tag = "./covers/Old.png";
    put(&file, format!("<gameList><game><path>./Old.sfc</path><image>{tag}</image></game><game><path>./Other.sfc</path><image>{tag}</image></game></gameList>").as_bytes());
    let before = std::fs::read(&file).unwrap();
    let (report, _) = run(&s);
    assert_eq!(report.items, 0);
    assert!(
        report
            .skipped
            .iter()
            .any(|(_, why)| why.contains("several games")),
        "{report:?}"
    );
    assert!(s.media.join("snes/covers/Old.png").exists());
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[test]
fn a_tag_that_leaves_the_media_folder_or_cannot_be_resolved_is_left() {
    let s = scratch();
    put(&s.media.join("snes/covers/Old.png"), b"c");
    let file = gamelist(&s, "../../elsewhere/Old.png");
    let before = std::fs::read(&file).unwrap();
    let (report, _) = run(&s);
    assert_eq!(report.items, 0);
    assert!(s.media.join("snes/covers/Old.png").exists());
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[test]
fn a_taken_new_name_changes_nothing() {
    let s = scratch();
    put(&s.media.join("snes/covers/Old.png"), b"c");
    put(&s.media.join("snes/covers/New.png"), b"mine");
    let file = gamelist(&s, "./covers/Old.png");
    let before = std::fs::read(&file).unwrap();
    let (report, _) = run(&s);
    assert_eq!(report.items, 0);
    assert_eq!(
        std::fs::read(s.media.join("snes/covers/New.png")).unwrap(),
        b"mine"
    );
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[test]
fn a_gamelist_that_is_not_well_formed_leaves_the_picture() {
    let s = scratch();
    put(&s.media.join("snes/covers/Old.png"), b"c");
    let file = s.gamelists.join("snes/gamelist.xml");
    put(
        &file,
        b"<gameList><game><path>./Old.sfc</path><image>Old.png</image></game>",
    );
    let (report, _) = run(&s);
    assert_eq!(report.items, 0);
    assert!(s.media.join("snes/covers/Old.png").exists());
}

#[test]
fn undo_gives_back_both_the_picture_and_the_tag() {
    let s = scratch();
    put(&s.media.join("snes/covers/Old.png"), b"c");
    let file = gamelist(&s, "./covers/Old.png");
    let before = std::fs::read_to_string(&file).unwrap();
    let (report, _) = run(&s);
    assert_eq!(report.items, 1);
    let roots = vec![s.roms.clone()];
    let back = BTreeMap::from([(s.roms.join("snes/New.sfc"), s.roms.join("snes/Old.sfc"))]);
    let undo = plan(&s.media, &s.gamelists, &roots, &back);
    let (report, _) = apply_following_tags(&undo, &s.media, &s.gamelists, &roots, 2);
    assert_eq!(report.items, 1);
    assert!(s.media.join("snes/covers/Old.png").exists());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
}

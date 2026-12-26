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

fn tag_of(s: &Scratch, group: &str, name: &str) -> String {
    s.media
        .join(format!("snes/{group}/{name}"))
        .to_string_lossy()
        .into_owned()
}

/// B1: a picture that also changes folder cannot be followed by its tag, so
/// it stays where it is and so does the tag (subfolder, then another system).
#[test]
fn a_picture_that_changes_folder_is_left_with_its_tag() {
    let s = scratch();
    put(&s.media.join("snes/covers/Old/Old.png"), b"c");
    let file = s.gamelists.join("snes/gamelist.xml");
    put(
        &file,
        format!(
            "<gameList><game><path>./Old/Old.sfc</path><image>{}</image></game></gameList>",
            tag_of(&s, "covers", "Old/Old.png")
        )
        .as_bytes(),
    );
    let before = std::fs::read(&file).unwrap();
    let roots = vec![s.roms.clone()];
    let moves = BTreeMap::from([(
        s.roms.join("snes/Old/Old.sfc"),
        s.roms.join("snes/New/New.sfc"),
    )]);
    let planned = plan(&s.media, &s.gamelists, &roots, &moves);
    let (report, _) = apply_following_tags(&planned, &s.media, &s.gamelists, &roots, 1);
    assert_eq!(report.items, 0, "{report:?}");
    assert!(
        report
            .skipped
            .iter()
            .any(|(_, why)| why.contains("another folder")),
        "{report:?}"
    );
    assert!(s.media.join("snes/covers/Old/Old.png").exists());
    assert_eq!(std::fs::read(&file).unwrap(), before);
    // Another system: the picture would go to nes/covers, the tag cannot.
    let moves = BTreeMap::from([(s.roms.join("snes/Old/Old.sfc"), s.roms.join("nes/Old.nes"))]);
    put(&s.roms.join("nes/Old.nes"), b"rom");
    let planned = plan(&s.media, &s.gamelists, &roots, &moves);
    let (report, _) = apply_following_tags(&planned, &s.media, &s.gamelists, &roots, 2);
    assert_eq!(report.items, 0, "{report:?}");
    assert!(s.media.join("snes/covers/Old/Old.png").exists());
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

/// B2: an Undo never asks `plan`, so the gamelist is checked again: a second
/// tag added after the rename keeps the picture (and both tags) as they are.
#[test]
fn an_undo_leaves_a_picture_that_a_second_tag_now_names() {
    let s = scratch();
    put(&s.media.join("snes/covers/Old.png"), b"c");
    let file = gamelist(&s, "./covers/Old.png");
    let (report, _) = run(&s);
    assert_eq!(report.items, 1);
    // The person (or ES-DE) adds another game using the same picture.
    let added = std::fs::read_to_string(&file).unwrap().replace(
        "</gameList>",
        "<game><path>./Other.sfc</path><image>./covers/New.png</image></game></gameList>",
    );
    std::fs::write(&file, &added).unwrap();
    let roots = vec![s.roms.clone()];
    // An Undo is planned from the journal, never from `plan`.
    let new_picture = s.media.join("snes/covers/New.png");
    let id = crate::es_de_media_follow::identity(&new_picture).unwrap();
    let undo = crate::es_de_media_follow::undo_plan(&[(
        s.media.join("snes/covers/Old.png"),
        new_picture,
        id,
    )]);
    let (report, _) = apply_following_tags(&undo, &s.media, &s.gamelists, &roots, 2);
    assert_eq!(report.items, 0, "{report:?}");
    assert!(s.media.join("snes/covers/New.png").exists());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), added);
}

/// C1: ES-DE uses the same file name for the cover and the marquee. That is
/// the usual case and must follow, each tag with its own picture.
#[test]
fn the_same_name_in_two_media_folders_follows_each_tag() {
    let s = scratch();
    put(&s.media.join("snes/covers/Old.png"), b"c");
    put(&s.media.join("snes/marquees/Old.png"), b"m");
    let file = s.gamelists.join("snes/gamelist.xml");
    put(
        &file,
        format!(
            "<gameList><game><path>./Old.sfc</path><image>{}</image><marquee>{}</marquee></game></gameList>",
            tag_of(&s, "covers", "Old.png"),
            tag_of(&s, "marquees", "Old.png")
        )
        .as_bytes(),
    );
    let (report, _) = run(&s);
    assert_eq!(report.items, 2, "{report:?}");
    assert!(s.media.join("snes/covers/New.png").exists());
    assert!(s.media.join("snes/marquees/New.png").exists());
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(
        text.contains("covers/New.png") && text.contains("marquees/New.png"),
        "{text}"
    );
}

/// B3: one parse per gamelist, one look-up per picture.
#[test]
fn a_thousand_renames_in_a_five_thousand_game_gamelist_take_seconds_not_minutes() {
    let s = scratch();
    let mut xml = String::from("<gameList>");
    let mut moves = BTreeMap::new();
    for n in 0..5000 {
        xml.push_str(&format!(
            "<game><path>./G{n}.sfc</path><image>./covers/G{n}.png</image></game>"
        ));
        if n < 1000 {
            put(&s.media.join(format!("snes/covers/G{n}.png")), b"c");
            moves.insert(
                s.roms.join(format!("snes/G{n}.sfc")),
                s.roms.join(format!("snes/H{n}.sfc")),
            );
        }
    }
    xml.push_str("</gameList>");
    put(&s.gamelists.join("snes/gamelist.xml"), xml.as_bytes());
    let roots = vec![s.roms.clone()];
    let started = std::time::Instant::now();
    let planned = plan(&s.media, &s.gamelists, &roots, &moves);
    let prep =
        crate::es_de_media_follow::prepare_following_tags(&planned, &s.media, &s.gamelists, &roots);
    let took = started.elapsed();
    assert_eq!(
        prep.plan.renames.len(),
        1000,
        "{:?}",
        prep.plan.refused.first()
    );
    assert_eq!(prep.steps.len(), 1);
    // A debug build on a busy machine is slow; this only catches a pass per
    // picture over the whole gamelist (minutes).
    assert!(took.as_secs_f64() < 30.0, "planning took {took:?}");
}

/// N1a: a tag that reaches the picture through a link is still this picture;
/// EmuWiz cannot rewrite that route, so picture and tag stay as they are.
#[test]
fn a_tag_that_reaches_the_picture_through_a_link_keeps_it() {
    let s = scratch();
    put(&s.media.join("snes/covers/Old.png"), b"c");
    std::os::unix::fs::symlink(s.media.join("snes"), s.roms.join("snes/media")).unwrap();
    let file = gamelist(&s, "./media/covers/Old.png");
    let before = std::fs::read(&file).unwrap();
    let (report, _) = run(&s);
    assert_eq!(report.items, 0, "{report:?}");
    assert!(s.media.join("snes/covers/Old.png").exists());
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

/// N1b: a tag written as CDATA cannot be followed, so nothing changes.
#[test]
fn a_tag_written_as_cdata_keeps_the_picture() {
    let s = scratch();
    put(&s.media.join("snes/covers/Old.png"), b"c");
    let file = gamelist(&s, "<![CDATA[./covers/Old.png]]>");
    let before = std::fs::read(&file).unwrap();
    let (report, _) = run(&s);
    assert_eq!(report.items, 0, "{report:?}");
    assert!(s.media.join("snes/covers/Old.png").exists());
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

/// N2: the game moves to another system and its gamelist entry (with the
/// tag still naming the old picture) is already in that system's list.
#[test]
fn a_picture_whose_tag_is_in_the_new_systems_list_stays() {
    let s = scratch();
    put(&s.media.join("snes/covers/Old.png"), b"c");
    put(&s.roms.join("nes/Old.nes"), b"rom");
    let nes_list = s.gamelists.join("nes/gamelist.xml");
    put(
        &nes_list,
        BEFORE
            .replace("{TAG}", "./covers/Old.png")
            .replace("./Old.sfc", "./Old.nes")
            .as_bytes(),
    );
    let before = std::fs::read(&nes_list).unwrap();
    let roots = vec![s.roms.clone()];
    let moves = BTreeMap::from([(s.roms.join("snes/Old.sfc"), s.roms.join("nes/Old.nes"))]);
    let planned = plan(&s.media, &s.gamelists, &roots, &moves);
    let (report, _) = apply_following_tags(&planned, &s.media, &s.gamelists, &roots, 3);
    assert_eq!(report.items, 0, "{report:?} {planned:?}");
    assert!(s.media.join("snes/covers/Old.png").exists());
    assert_eq!(std::fs::read(&nes_list).unwrap(), before);
}

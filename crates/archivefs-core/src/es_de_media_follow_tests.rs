//! ES-DE artwork follow tests. Scratch folders only.

use super::*;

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

fn one(from: &Path, to: &Path) -> BTreeMap<PathBuf, PathBuf> {
    BTreeMap::from([(from.to_path_buf(), to.to_path_buf())])
}

/// Every media type follows a rename (covers, screenshots, videos,
/// manuals), contents untouched, and the reverse moves put each back.
#[test]
fn artwork_follows_a_rename_and_its_undo() {
    let s = scratch();
    let old = s.roms.join("snes/Old (USA).sfc");
    let new = s.roms.join("snes/New (USA).sfc");
    put(&new, b"rom"); // the game has already been renamed
    let cover = s.media.join("snes/covers/Old (USA).png");
    let video = s.media.join("snes/videos/Old (USA).mp4");
    let manual = s.media.join("snes/manuals/Old (USA).pdf");
    let other = s.media.join("snes/covers/Other.png");
    for (file, bytes) in [
        (&cover, b"c"),
        (&video, b"v"),
        (&manual, b"m"),
        (&other, b"o"),
    ] {
        put(file, bytes);
    }
    let roots = vec![s.roms.clone()];

    let plan = plan(&s.media, &s.gamelists, &roots, &one(&old, &new));
    assert!(plan.refused.is_empty(), "{plan:?}");
    assert_eq!(plan.renames.len(), 3);
    let report = apply(&plan);
    assert_eq!(report.items, 3);
    assert_eq!(
        std::fs::read(s.media.join("snes/covers/New (USA).png")).unwrap(),
        b"c"
    );
    assert_eq!(
        std::fs::read(s.media.join("snes/videos/New (USA).mp4")).unwrap(),
        b"v"
    );
    assert!(s.media.join("snes/manuals/New (USA).pdf").exists());
    assert!(!cover.exists());
    assert!(other.exists(), "other games' artwork is untouched");

    // Undo: the game is back at its old name; its artwork follows back.
    std::fs::rename(&new, &old).unwrap();
    let back = apply(&plan_back(&s, &roots, &new, &old));
    assert_eq!(back.items, 3);
    assert_eq!(std::fs::read(&cover).unwrap(), b"c");
    assert!(video.exists() && manual.exists());
}

fn plan_back(s: &Scratch, roots: &[PathBuf], from: &Path, to: &Path) -> MediaPlan {
    plan(&s.media, &s.gamelists, roots, &one(from, to))
}

/// An existing file at the new name is kept and the old artwork left; a
/// file named in the gamelist is left; nothing is overwritten.
#[test]
fn occupied_names_and_gamelist_tags_are_left_alone() {
    let s = scratch();
    let old = s.roms.join("snes/Old.sfc");
    let new = s.roms.join("snes/New.sfc");
    put(&new, b"rom");
    put(&s.media.join("snes/covers/Old.jpg"), b"old cover");
    put(&s.media.join("snes/covers/New.jpg"), b"someone's cover");
    put(&s.media.join("snes/screenshots/Old.png"), b"shot");
    put(
        &s.gamelists.join("snes/gamelist.xml"),
        b"<gameList><game><path>./Old.sfc</path><image>./media/screenshots/Old.png</image></game></gameList>",
    );
    let plan = plan(
        &s.media,
        &s.gamelists,
        std::slice::from_ref(&s.roms),
        &one(&old, &new),
    );
    assert!(plan.renames.is_empty(), "{plan:?}");
    assert_eq!(plan.refused.len(), 2);
    let reasons: Vec<&str> = plan.refused.iter().map(|(_, why)| why.as_str()).collect();
    assert!(
        reasons
            .iter()
            .any(|why| why.contains("already exists and was kept"))
    );
    assert!(
        reasons
            .iter()
            .any(|why| why.contains("gamelist names this file"))
    );
    let report = apply(&plan);
    assert_eq!(report.items, 0);
    assert_eq!(
        std::fs::read(s.media.join("snes/covers/New.jpg")).unwrap(),
        b"someone's cover"
    );
    assert_eq!(
        std::fs::read(s.media.join("snes/covers/Old.jpg")).unwrap(),
        b"old cover"
    );
}

/// Artwork another game file may own (same name, other extension), artwork
/// two moved games share, and a game that left its system folder are all
/// left with the old name.
#[test]
fn ambiguous_artwork_is_refused() {
    let s = scratch();
    put(&s.media.join("snes/covers/Game.png"), b"c");
    let cue = s.roms.join("snes/Game.cue");
    let m3u = s.roms.join("snes/Game.m3u");
    put(&m3u, b"list");
    let roots = vec![s.roms.clone()];

    let kept_owner = plan(
        &s.media,
        &s.gamelists,
        &roots,
        &one(&cue, &s.roms.join("snes/Renamed.cue")),
    );
    assert!(kept_owner.renames.is_empty());
    assert!(kept_owner.refused[0].1.contains("may own this artwork"));

    std::fs::remove_file(&m3u).unwrap();
    let both = BTreeMap::from([
        (cue.clone(), s.roms.join("snes/A.cue")),
        (m3u.clone(), s.roms.join("snes/B.m3u")),
    ]);
    let shared = plan(&s.media, &s.gamelists, &roots, &both);
    assert!(shared.renames.is_empty());
    assert!(shared.refused[0].1.contains("two moved games share"));

    let away = plan(
        &s.media,
        &s.gamelists,
        &roots,
        &one(&cue, &s.roms.join("Nintendo Entertainment System/Game.cue")),
    );
    assert!(away.renames.is_empty());
    assert!(away.refused[0].1.contains("ES-DE does not read games from"));
}

/// A game in a subfolder keeps its artwork's subfolder layout, and an
/// extension-only change moves nothing.
#[test]
fn subfolders_are_kept_and_same_name_moves_nothing() {
    let s = scratch();
    let old = s.roms.join("snes/USA/Old.sfc");
    let new = s.roms.join("snes/Europe/New.sfc");
    put(&new, b"rom");
    put(&s.media.join("snes/covers/USA/Old.png"), b"c");
    let report = apply(&plan(
        &s.media,
        &s.gamelists,
        std::slice::from_ref(&s.roms),
        &one(&old, &new),
    ));
    assert_eq!(report.items, 1);
    assert!(s.media.join("snes/covers/Europe/New.png").exists());

    put(&s.media.join("snes/covers/Same.png"), b"c");
    let same = plan(
        &s.media,
        &s.gamelists,
        std::slice::from_ref(&s.roms),
        &one(&s.roms.join("snes/Same.sfc"), &s.roms.join("snes/Same.smc")),
    );
    assert_eq!(same, MediaPlan::default());
}

/// Through playlist_follow: the planned renames are recorded before any is
/// made, the outcome after; nothing is renamed while ES-DE may be open.
#[test]
fn renames_are_recorded_first_and_never_made_while_es_de_may_be_open() {
    use crate::dat::rom_organisation::playlist_follow::{
        FollowKind, Target, follow_media_and_record, load_record, record_folder,
    };
    let s = scratch();
    let old = s.roms.join("snes/Old.sfc");
    let new = s.roms.join("snes/New.sfc");
    put(&new, b"rom");
    let cover = s.media.join("snes/covers/Old.png");
    put(&cover, b"c");
    let journal = s._temp.path().join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let roots = vec![s.roms.clone()];

    let open = follow_media_and_record(
        &s.media,
        &s.gamelists,
        &roots,
        true,
        &journal,
        &["t1"],
        FollowKind::Follow,
        &one(&old, &new),
    );
    assert!(open.unwrap().contains("ES-DE may be open"));
    assert!(cover.exists());

    let line = follow_media_and_record(
        &s.media,
        &s.gamelists,
        &roots,
        false,
        &journal,
        &["t1"],
        FollowKind::Follow,
        &one(&old, &new),
    );
    assert!(line.unwrap().contains("1 ES-DE artwork file renamed"));
    let record = load_record(&record_folder(&journal), "t1")
        .unwrap()
        .unwrap();
    let artwork: Vec<_> = record
        .events
        .iter()
        .filter(|e| e.target == Target::EsDeMedia)
        .collect();
    assert_eq!(artwork.len(), 3, "open, planned, done");
    assert!(artwork[1].planned && artwork[1].items == 0);
    assert_eq!(artwork[1].rewritten, artwork[2].rewritten);
    assert!(!artwork[2].planned && artwork[2].items == 1);
    assert!(s.media.join("snes/covers/New.png").exists());
}

/// Owner 2026-12-03: artwork moves with a game to another system ES-DE
/// has (same type folders there), never over a file already there, and
/// back on Undo.
#[test]
fn artwork_moves_with_a_game_to_another_system_and_back() {
    // No nes gamelist or covers folder yet: nes is a system ES-DE knows,
    // so its media folders are created.
    let s = scratch();
    let old = s.roms.join("snes/Game.sfc");
    let new = s.roms.join("nes/Game (USA).nes");
    put(&new, b"rom");
    put(&s.media.join("snes/covers/Game.png"), b"c");
    put(&s.media.join("snes/videos/Game.mp4"), b"v");
    put(&s.media.join("nes/videos/Game (USA).mp4"), b"theirs");
    let roots = vec![s.roms.clone()];
    let plan = plan(&s.media, &s.gamelists, &roots, &one(&old, &new));
    assert_eq!(plan.renames.len(), 1, "{plan:?}");
    assert!(plan.refused[0].1.contains("already exists and was kept"));
    let report = apply(&plan);
    assert_eq!(report.items, 1);
    assert_eq!(
        std::fs::read(s.media.join("nes/covers/Game (USA).png")).unwrap(),
        b"c"
    );
    assert_eq!(
        std::fs::read(s.media.join("nes/videos/Game (USA).mp4")).unwrap(),
        b"theirs"
    );
    assert!(s.media.join("snes/videos/Game.mp4").exists());

    std::fs::rename(&new, &old).unwrap();
    let back = apply(&plan_back(&s, &roots, &new, &old));
    assert_eq!(back.items, 1, "{back:?}");
    assert_eq!(
        std::fs::read(s.media.join("snes/covers/Game.png")).unwrap(),
        b"c"
    );
}

/// Codex P1 on #701: an Undo moves back only the renames recorded for the
/// History entry, each only if it is still the very file renamed. Artwork
/// at the new name that EmuWiz did not rename, or that was replaced since,
/// is never moved to the old name.
#[test]
fn undo_moves_back_only_recorded_renames_of_the_same_file() {
    use crate::dat::rom_organisation::playlist_follow::{FollowKind, follow_media_and_record};
    let s = scratch();
    let old = s.roms.join("snes/Old.sfc");
    let new = s.roms.join("snes/New.sfc");
    put(&new, b"rom");
    put(&s.media.join("snes/covers/Old.png"), b"cover");
    put(&s.media.join("snes/screenshots/Old.png"), b"shot");
    // There before the rename, and not EmuWiz's: never moved by the Undo.
    put(&s.media.join("snes/videos/New.mp4"), b"theirs");
    let journal = s._temp.path().join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let roots = vec![s.roms.clone()];
    let run = |kind, from: &Path, to: &Path| {
        follow_media_and_record(
            &s.media,
            &s.gamelists,
            &roots,
            false,
            &journal,
            &["t1"],
            kind,
            &one(from, to),
        )
    };
    run(FollowKind::Follow, &old, &new).unwrap();
    assert!(s.media.join("snes/covers/New.png").exists());
    // Replaced since: a new file at the renamed name.
    let shot = s.media.join("snes/screenshots/New.png");
    std::fs::remove_file(&shot).unwrap();
    put(&shot, b"new shot");
    // Added afterwards, not EmuWiz's.
    put(&s.media.join("snes/marquees/New.png"), b"later");

    std::fs::rename(&new, &old).unwrap();
    let line = run(FollowKind::Undo, &new, &old).unwrap();
    assert!(line.contains("1 ES-DE artwork file renamed"), "{line}");
    assert!(line.contains("changed or replaced since"), "{line}");
    assert_eq!(
        std::fs::read(s.media.join("snes/covers/Old.png")).unwrap(),
        b"cover"
    );
    assert_eq!(std::fs::read(&shot).unwrap(), b"new shot");
    assert!(!s.media.join("snes/screenshots/Old.png").exists());
    assert_eq!(
        std::fs::read(s.media.join("snes/videos/New.mp4")).unwrap(),
        b"theirs"
    );
    assert!(!s.media.join("snes/videos/Old.mp4").exists());
    assert!(s.media.join("snes/marquees/New.png").exists());
    assert!(!s.media.join("snes/marquees/Old.png").exists());
}

/// Codex P2: a gamelist naming the file with a character reference
/// (`Old &amp; Fun.png`) still counts as naming it.
#[test]
fn a_gamelist_naming_the_file_with_an_entity_is_seen() {
    let s = scratch();
    let old = s.roms.join("snes/Old & Fun.sfc");
    let new = s.roms.join("snes/New.sfc");
    put(&new, b"rom");
    put(&s.media.join("snes/covers/Old & Fun.png"), b"c");
    put(
        &s.gamelists.join("snes/gamelist.xml"),
        b"<gameList><game><path>./Old &amp; Fun.sfc</path><image>./media/covers/Old &amp; Fun.png</image></game></gameList>",
    );
    let plan = plan(
        &s.media,
        &s.gamelists,
        std::slice::from_ref(&s.roms),
        &one(&old, &new),
    );
    assert!(plan.renames.is_empty(), "{plan:?}");
    assert!(plan.refused[0].1.contains("gamelist names this file"));
}

/// Codex P2: another game in the destination folder already has the new
/// name (New.smc beside a renamed New.sfc): the artwork would be shared,
/// so it is left.
#[test]
fn a_game_already_named_like_the_new_name_blocks_the_rename() {
    let s = scratch();
    let old = s.roms.join("snes/Old.sfc");
    let new = s.roms.join("snes/New.sfc");
    put(&new, b"rom");
    put(&s.roms.join("snes/New.smc"), b"other rom");
    put(&s.media.join("snes/covers/Old.png"), b"c");
    let plan = plan(
        &s.media,
        &s.gamelists,
        std::slice::from_ref(&s.roms),
        &one(&old, &new),
    );
    assert!(plan.renames.is_empty(), "{plan:?}");
    assert!(plan.refused[0].1.contains("already has the new name"));
}

/// A picture that cannot go back because another file sits at its old name
/// (the other part of a ring is not back yet) is reported as still owed, never
/// as finished; one that is simply gone is not owed.
#[test]
fn an_undo_blocked_by_another_file_is_still_owed() {
    let s = scratch();
    let dir = s.roms.join("snes");
    let (old, new, gone_old, gone_new) = (
        dir.join("old.png"),
        dir.join("new.png"),
        dir.join("gone-old.png"),
        dir.join("gone-new.png"),
    );
    put(&new, b"mine");
    put(&old, b"another file's");
    let mine = identity(&new).unwrap();
    let missing = (0, 0, 0);
    let plan = undo_plan(&[
        (old.clone(), new.clone(), mine),
        (gone_old, gone_new, missing),
    ]);
    assert!(plan.renames.is_empty());
    assert_eq!(plan.blocked, vec![new], "owed: its old name is taken");
    assert_eq!(plan.refused.len(), 2, "both are left as they are");
}

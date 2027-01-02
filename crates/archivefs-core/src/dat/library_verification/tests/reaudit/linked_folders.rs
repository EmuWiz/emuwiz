//! Games below a linked folder: a whole system kept on another drive, with a
//! link in its place. They are ordinary files reached through a link above
//! them, and are checked by the same rules as a link to a game file.
use super::*;
use crate::dat::library_verification::LINK_TO_LISTED_GAME;
use crate::dat::reaudit::reason_is_definitive;
use std::os::unix::fs::symlink;

const SPECTRUM: Option<&str> = Some("ZX Spectrum");

/// Moves the games away and leaves a link to them in their folder's place.
fn link_the_folder(f: &Fixture) -> PathBuf {
    let elsewhere = f.dir.path().join("another-drive");
    std::fs::rename(&f.root, &elsewhere).unwrap();
    symlink(&elsewhere, &f.root).unwrap();
    elsewhere
}

pub(super) fn sevenz(path: &Path, member: &str, body: &[u8]) {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    let mut writer = ArchiveWriter::new(std::fs::File::create(path).unwrap()).unwrap();
    let mut entry = ArchiveEntry::new_file(member);
    entry.size = body.len() as u64;
    writer
        .push_archive_entry(entry, Some(std::io::Cursor::new(body)))
        .unwrap();
    writer.finish().unwrap();
}

/// Loose, in a ZIP, in a 7z and in a RAR: the answer is the one the same game
/// gets in an ordinary folder, and is saved under the library's own path.
#[test]
fn games_below_a_linked_system_folder_are_checked_like_any_other() {
    let f = Fixture::new();
    f.write_games_dat(3, "v1");
    let listed = std::fs::read_to_string(&f.dat).unwrap();
    let packed = "<game name=\"Packed\"><rom name=\"helloworld.txt\" size=\"29\" sha1=\"253aafde5dec9a54ed554bc7f95e6f291c60cbb0\"/></game><game name=\"Kept packed\"><rom name=\"Kept packed.rar\" size=\"5\" sha1=\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"/></game></datafile>";
    std::fs::write(&f.dat, listed.replace("</datafile>", packed)).unwrap();
    f.add(1, "g0000.tap", Some(&body(0)), SPECTRUM);
    f.zip("g0001.zip", "Game 0001.tap", &body(1));
    f.add(2, "g0001.zip", None, SPECTRUM);
    sevenz(&f.root.join("g0002.7z"), "Game 0002.tap", &body(2));
    f.add(3, "g0002.7z", None, SPECTRUM);
    let rar = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/rar/test_read_format_rar5_stored.rar"
    );
    std::fs::copy(rar, f.root.join("packed.rar")).unwrap();
    f.add(4, "packed.rar", None, SPECTRUM);
    let answer = |t: &VerificationTotals| {
        let unchecked: Vec<(PathBuf, String)> = t
            .unchecked
            .iter()
            .map(|one| (one.path.clone(), one.reason.clone()))
            .collect();
        (t.verified, t.no_match, t.errors, t.saved, unchecked)
    };
    let plain = answer(&f.run());
    assert!(plain.0 >= 3, "{plain:?}");

    link_the_folder(&f);
    assert_eq!(answer(&f.run()), plain);
    for id in 1..=3 {
        let saved = f.facts(id).to_string();
        assert!(!saved.contains("another-drive"), "{saved}");
    }
}

/// The background check plans them like all others, and keeps its results.
#[test]
fn a_re_check_reads_games_below_a_linked_system_folder() {
    let f = Fixture::legacy_library(2);
    link_the_folder(&f);
    let plan = plan_reaudit(&f.db, &f.configured()).unwrap();
    assert_eq!(plan.games(), 2, "{:?}", plan.blocked);
    let report = f
        .reaudit_with(&plan, 10, &AtomicBool::new(false), &|_| {})
        .unwrap();
    assert!(report.not_checked.is_empty(), "{:?}", report.not_checked);
    assert_eq!((report.verified, report.saved), (2, 2));
}

/// A disc sheet and its tracks are one disc there too.
#[test]
fn a_disc_sheet_below_a_linked_folder_is_checked_with_its_tracks() {
    let (f, _, _) = cue_fixture(["Track01.bin", "./sub dir/Track02.bin"]);
    link_the_folder(&f);
    assert_eq!(cue_preview(&f).targets.companion_files, 2);
    let t = cue_run(&f);
    assert_eq!((t.verified, t.saved, t.errors), (1, 1, 0), "{t:?}");
    assert_eq!(cue_identity(&f).disc_members.len(), 3);
}

/// The game at `linked/game.tap` is left alone, and nothing is said about it
/// that would keep it from being tried once the link is put right.
fn stays_closed(f: &Fixture, why: &str) {
    let path = f.root.join("linked/game.tap");
    let p = f.preview();
    assert!(!p.eligible_paths().any(|one| *one == path), "{why}");
    let t = f.run();
    assert_eq!((t.verified, t.no_match, t.saved), (1, 0, 1), "{why}: {t:?}");
    let left = t.unchecked.iter().find(|one| one.path == path).unwrap();
    assert!(left.reason.contains(why), "{}", left.reason);
    assert!(!reason_is_definitive(&left.reason), "{}", left.reason);
    assert!(f.dat_rows().iter().all(|row| row.0 == 1));
}

#[test]
fn a_linked_folder_into_a_refused_place_or_to_nothing_stays_closed() {
    let f = Fixture::new();
    f.write_games_dat(2, "v1");
    f.add(1, "g0000.tap", Some(&body(0)), SPECTRUM);
    f.add(2, "linked/game.tap", None, SPECTRUM);
    let link = f.root.join("linked");

    let shared_memory = tempfile::tempdir_in("/dev/shm").unwrap();
    std::fs::write(shared_memory.path().join("game.tap"), body(1)).unwrap();
    symlink(shared_memory.path(), &link).unwrap();
    stays_closed(&f, "a system folder");
    // The same through a second link.
    let second = f.dir.path().join("second");
    symlink(shared_memory.path(), &second).unwrap();
    std::fs::remove_file(&link).unwrap();
    symlink(&second, &link).unwrap();
    stays_closed(&f, "a system folder");

    std::fs::remove_file(&link).unwrap();
    symlink(f.dir.path().join("nothing"), &link).unwrap();
    stays_closed(&f, "cannot be followed");

    std::fs::remove_file(&second).unwrap();
    symlink(&link, &second).unwrap();
    std::fs::remove_file(&link).unwrap();
    symlink(&second, &link).unwrap();
    stays_closed(&f, "cannot be followed");
}

/// The folder the link leads to is a library folder as well: one game, not two.
#[test]
fn a_game_listed_at_its_real_place_too_is_checked_once() {
    let f = Fixture::new();
    f.write_games_dat(1, "v1");
    std::fs::create_dir(f.root.join("real")).unwrap();
    symlink(f.root.join("real"), f.root.join("linked")).unwrap();
    f.add(1, "real/g0000.tap", Some(&body(0)), SPECTRUM);
    f.add(2, "linked/g0000.tap", None, SPECTRUM);
    let t = f.run();
    assert_eq!((t.verified, t.saved), (1, 1), "{t:?}");
    let left = t
        .unchecked
        .iter()
        .find(|one| one.path.starts_with(f.root.join("linked")));
    assert!(left.unwrap().reason.starts_with(LINK_TO_LISTED_GAME));
}

/// The folder link leads elsewhere by the time the results would be saved.
#[test]
fn a_folder_link_changed_after_the_preview_saves_nothing() {
    let f = Fixture::new();
    f.write_games_dat(1, "v1");
    f.add(1, "g0000.tap", Some(&body(0)), SPECTRUM);
    link_the_folder(&f);
    let p = f.preview();
    let other = f.dir.path().join("other-drive");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("g0000.tap"), body(0)).unwrap();
    std::fs::remove_file(&f.root).unwrap();
    symlink(&other, &f.root).unwrap();
    let refused = p
        .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
        .unwrap_err();
    assert!(refused.contains("changed after preview"), "{refused}");
    assert!(f.dat_rows().is_empty());
}

/// A game that is a folder keeps its own answer.
#[test]
fn a_game_folder_below_a_linked_folder_is_still_a_folder() {
    let f = Fixture::new();
    f.write_games_dat(1, "v1");
    std::fs::create_dir(f.root.join("A game")).unwrap();
    f.add(1, "A game", None, SPECTRUM);
    link_the_folder(&f);
    let p = f.preview();
    assert_eq!(p.exclusions[0].reason, super::super::GAME_IS_A_FOLDER);
}

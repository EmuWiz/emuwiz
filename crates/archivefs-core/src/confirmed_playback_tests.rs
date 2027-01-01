use super::*;
use crate::database::combine_records::tests::moved_library;
use crate::save_continuity::ran_with::Program;
use crate::save_continuity::session::{SessionGame, SessionJournal};
use std::sync::atomic::AtomicBool;

fn session(folder: &Path, game: Option<i64>, emulator: &str, core: Option<&str>) -> SessionRecord {
    let journal = SessionJournal::open(&folder.join("save-continuity"), "dev").unwrap();
    let game = SessionGame {
        library_id: game,
        title: "Game".into(),
        ..Default::default()
    };
    let launch = SessionLaunch {
        emulator: emulator.into(),
        profile: "native".into(),
        core: core.map(str::to_owned),
        ..Default::default()
    };
    journal.request(game, launch, Vec::new()).unwrap()
}

#[test]
fn an_answer_is_kept_per_setup_updated_and_taken_back() {
    let (dir, db, pairs, path) = moved_library();
    drop(db);
    let store = ConfirmedPlayback::beside_database(&path);
    assert!(store.by_game().unwrap().is_empty());
    assert!(!store.path.exists(), "looking writes nothing");

    let game = pairs[0].twin;
    let one = session(dir.path(), Some(game), "RetroArch", Some("snes9x"));
    let other = session(dir.path(), Some(game), "RetroArch", Some("bsnes"));
    assert!(store.confirm(&one, 100).unwrap());
    assert!(store.confirm(&other, 200).unwrap());
    let given = store.by_game().unwrap().remove(&game).unwrap();
    let seen: Vec<_> = given
        .iter()
        .map(|one| (one.setup.core.as_deref(), one.confirmed_unix))
        .collect();
    assert_eq!(seen, [(Some("bsnes"), 200), (Some("snes9x"), 100)]);

    // Confirmed again: a later date, not a second answer.
    assert!(store.confirm(&one, 300).unwrap());
    let given = store.by_game().unwrap().remove(&game).unwrap();
    assert_eq!((given.len(), given[0].confirmed_unix), (2, 300));

    assert!(store.withdraw(game, &given[0].setup).unwrap());
    let left = store.by_game().unwrap().remove(&game).unwrap();
    assert_eq!(left, given[1..]);
    assert!(!store.withdraw(game, &given[0].setup).unwrap());
    // A game that is not in the library cannot be found again later.
    let outside = session(dir.path(), None, "RetroArch", None);
    assert!(!store.confirm(&outside, 1).unwrap());
}

/// Nothing on record is "cannot tell", and never a change.
#[test]
fn what_an_answer_does_not_say_is_no_change() {
    let old = Setup {
        emulator: "RetroArch".into(),
        profile: "native".into(),
        ..Default::default()
    };
    assert_eq!(old.standing(), Standing::Unknown);
    let with_core = |core: &str| Setup {
        core: Some(core.into()),
        ..old.clone()
    };
    assert!(!old.differs_from(&with_core("snes9x")));
    assert!(with_core("bsnes").differs_from(&with_core("snes9x")));
    let other = Setup {
        emulator: "SameBoy".into(),
        ..old.clone()
    };
    assert!(other.differs_from(&old));

    // Through a script or directly: whether that is another one is unknown.
    let started_as = |program: Program| Setup {
        ran_with: Some(RanWith {
            program,
            build: "1".into(),
            version: None,
            core: None,
        }),
        ..old.clone()
    };
    let script = started_as(Program::Script { path: "/s".into() });
    let one = started_as(Program::File { path: "/a".into() });
    let two = started_as(Program::File { path: "/b".into() });
    assert!(!script.differs_from(&one) && !one.differs_from(&script));
    assert!(one.differs_from(&two));
}

#[test]
fn an_answer_follows_a_proven_move_and_its_undo() {
    let (dir, mut db, pairs, path) = moved_library();
    let store = ConfirmedPlayback::beside_database(&path);
    let (old, twin) = (pairs[0].old, pairs[0].twin);
    let played = session(dir.path(), Some(old), "SameBoy", None);
    assert!(store.confirm(&played, 100).unwrap());
    let listed = || -> Vec<i64> { store.by_game().unwrap().into_keys().collect() };
    assert_eq!(listed(), [old]);

    let result = db
        .combine_records(
            &pairs,
            Path::new("backup-placeholder"),
            &mut |_, _| {},
            &AtomicBool::new(false),
        )
        .unwrap();
    assert_eq!(result.combined, 3);
    assert_eq!(listed(), [twin]);
    // An older session still names the old record: the same game.
    let again = session(dir.path(), Some(old), "mGBA", None);
    assert!(store.confirm(&again, 200).unwrap());
    assert_eq!(store.by_game().unwrap()[&twin].len(), 2);

    db.undo_combine_records(&result.receipt_path, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(listed(), [old], "the old record is back, with its answers");
}

#[test]
fn a_later_record_with_the_same_id_inherits_nothing() {
    let (dir, db, pairs, path) = moved_library();
    drop(db);
    let store = ConfirmedPlayback::beside_database(&path);
    let game = pairs[0].twin;
    let played = session(dir.path(), Some(game), "SameBoy", None);
    assert!(store.confirm(&played, 100).unwrap());
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute("UPDATE archives SET created_at='later' WHERE id=?1", [game])
        .unwrap();
    drop(connection);
    assert!(store.by_game().unwrap().is_empty());
}

#[test]
fn answers_from_before_the_file_existed_are_taken_over_once() {
    let (dir, db, pairs, path) = moved_library();
    drop(db);
    let store = ConfirmedPlayback::beside_database(&path);
    let game = pairs[0].twin;
    let mut played = session(dir.path(), Some(game), "SameBoy", None);
    store.take_over(std::slice::from_ref(&played)).unwrap();
    assert!(!store.path.exists(), "a launch confirms nothing");
    played.confirmed_working_unix = Some(100);
    let sessions = [played];
    assert_eq!(store.take_over(&sessions).unwrap(), 1);
    let first = std::fs::read(&store.path).unwrap();
    store.take_over(&sessions).unwrap();
    assert_eq!(std::fs::read(&store.path).unwrap(), first);
    let setup = Setup::from(&sessions[0].launch);
    let marked = store.sessions_with(game, &setup, &sessions).unwrap();
    assert_eq!(marked, [sessions[0].session_id.clone()]);
    // Nothing of the history is needed any more.
    assert_eq!(store.by_game().unwrap()[&game][0].confirmed_unix, 100);
}

#[test]
fn a_file_that_cannot_be_understood_is_left_alone() {
    let (dir, db, pairs, path) = moved_library();
    drop(db);
    let store = ConfirmedPlayback::beside_database(&path);
    let played = session(dir.path(), Some(pairs[0].twin), "SameBoy", None);
    for text in ["{\"version\":99,\"games\":[]}", "not json"] {
        std::fs::write(&store.path, text).unwrap();
        assert!(store.by_game().is_err());
        assert!(store.confirm(&played, 1).is_err());
        assert_eq!(std::fs::read_to_string(&store.path).unwrap(), text);
    }
}

#[test]
fn a_library_backup_takes_the_answers_along_and_a_restore_adds_missing_ones() {
    let (dir, db, pairs, path) = moved_library();
    drop(db);
    let store = ConfirmedPlayback::beside_database(&path);
    let (first, second) = (pairs[0].twin, pairs[1].twin);
    let on = |game| session(dir.path(), Some(game), "SameBoy", None);
    assert!(store.confirm(&on(first), 100).unwrap());
    let backup = crate::database::create_verified_library_backup(&path, "test")
        .unwrap()
        .backup_path;
    assert!(sidecar_of(&backup).is_file());

    std::fs::remove_file(&store.path).unwrap();
    assert!(store.confirm(&on(second), 200).unwrap());
    assert_eq!(restore(&path, &backup).unwrap(), 1);
    assert_eq!(store.by_game().unwrap().len(), 2);
    assert_eq!(restore(&path, &backup).unwrap(), 0, "what is there wins");
}

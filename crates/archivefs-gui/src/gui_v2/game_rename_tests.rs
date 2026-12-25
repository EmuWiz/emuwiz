//! Blue rename card state: preview, confirm, refusal; disposable library only.
use super::State;
use std::path::{Path, PathBuf};

fn library(temp: &Path) -> (PathBuf, PathBuf, i64) {
    let root = temp.join("games");
    std::fs::create_dir_all(root.join("nes")).unwrap();
    let game = root.join("nes").join("Old.nes");
    std::fs::write(&game, b"NES\x1a synthetic").unwrap();
    let database = temp.join("library.sqlite3");
    let mut db = archivefs_core::Database::open_or_create(&database).unwrap();
    db.register_source_folders(std::slice::from_ref(&root))
        .unwrap();
    let folder = db.list_source_folders().unwrap()[0].id;
    let archive = archivefs_core::Archive::from_path_in_root(&game, &root).unwrap();
    let id = db
        .upsert_archive(folder, &root, &archive)
        .unwrap()
        .archive_id;
    db.set_manual_platform(id, "nes").unwrap();
    (database, game, id)
}

fn state(temp: &Path, database: PathBuf) -> State {
    State {
        paths: Some((database, temp.join("journal"))),
        saves: Some(Default::default()),
        ..State::default()
    }
}

#[test]
fn preview_then_confirm_renames_and_keeps_the_game() {
    let temp = tempfile::tempdir().unwrap();
    let (database, game, id) = library(temp.path());
    let mut card = state(temp.path(), database.clone());
    card.typed = "New Game (USA)".into();
    assert!(!card.confirm(), "nothing happens without a preview");
    assert!(game.exists());
    card.preview_now(&game);
    assert!(
        matches!(card.preview, Some(Ok(_))),
        "{:?}",
        card.preview.as_ref().map(|r| r.as_ref().err())
    );
    assert!(card.confirm());
    let renamed = game.with_file_name("New Game (USA).nes");
    assert!(renamed.exists() && !game.exists());
    let db = archivefs_core::Database::open_read_only(&database).unwrap();
    assert_eq!(
        db.find_archive_id_by_absolute_path(&renamed).unwrap(),
        Some(id)
    );
    assert!(matches!(&card.outcome, Some(Ok(message)) if message.contains("Undo is in History")));
}

/// The preview is one short sentence first; the long list of consequences
/// stays available as details.
#[test]
fn the_preview_has_a_short_summary_and_the_details_stay_available() {
    let temp = tempfile::tempdir().unwrap();
    let (database, game, _) = library(temp.path());
    let mut card = state(temp.path(), database);
    card.typed = "New Game (USA)".into();
    card.preview_now(&game);
    let Some(Ok(preview)) = &card.preview else {
        panic!("preview failed");
    };
    let summary = super::preview_summary(preview);
    assert_eq!(
        summary,
        "Old.nes becomes New Game (USA).nes. Undo is in History."
    );
    assert!(preview.notes.len() >= 5, "the details keep every note");
}

#[test]
fn a_clash_is_shown_and_nothing_changes() {
    let temp = tempfile::tempdir().unwrap();
    let (database, game, _) = library(temp.path());
    std::fs::write(game.with_file_name("Taken.nes"), b"other").unwrap();
    let mut card = state(temp.path(), database);
    card.typed = "Taken".into();
    card.preview_now(&game);
    assert!(matches!(card.preview, Some(Err(_))));
    assert!(!card.confirm());
    assert!(game.exists());
    assert_eq!(
        std::fs::read(game.with_file_name("Taken.nes")).unwrap(),
        b"other"
    );
}

/// After a rename, the one-game re-check's answer reaches Activity and the
/// card, and a saved result reloads the library so Game Details shows it.
#[test]
fn a_finished_recheck_is_reported_and_reloads_the_library() {
    use archivefs_core::dat::reaudit::{GameRecheck, ReauditPlan, ReauditReport};
    let context = eframe::egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    app.game_rename.open_for = Some(7);
    let job = app.activity.queue(
        "Re-checking the renamed game",
        super::super::Route::Game(7),
        false,
    );
    let (sender, receiver) = std::sync::mpsc::channel();
    app.game_rename.recheck = Some(super::Recheck {
        job,
        archive_id: Some(7),
        receiver,
    });
    app.poll_rename_recheck();
    assert!(app.game_rename.recheck.is_some(), "still running");
    // Another rename meanwhile: its re-check waits, it is not dropped.
    app.start_rename_recheck(super::RecheckTarget::Id(8));
    assert_eq!(app.game_rename.queued.len(), 1);
    sender
        .send(Ok(GameRecheck {
            plan: ReauditPlan {
                saved_rows: 1,
                ..Default::default()
            },
            report: Some(ReauditReport {
                planned: 1,
                verified: 1,
                saved: 1,
                ..Default::default()
            }),
        }))
        .unwrap();
    app.poll_rename_recheck();
    // The waiting request was taken up once the first finished.
    assert!(app.game_rename.queued.is_empty());
    assert!(app.game_rename.recheck.is_none());
    let line = app.game_rename.recheck_line.clone().unwrap();
    assert!(line.contains("still verified"), "{line}");
    assert_eq!(app.activity.jobs[&job].summary, line);
    assert!(app.game_rename.reload_pending);

    // A failed re-check never claims verification and saves nothing.
    let job = app.activity.queue(
        "Re-checking the renamed game",
        super::super::Route::Game(7),
        false,
    );
    let (sender, receiver) = std::sync::mpsc::channel();
    app.game_rename.reload_pending = false;
    app.game_rename.recheck = Some(super::Recheck {
        job,
        archive_id: Some(7),
        receiver,
    });
    sender.send(Err("database is busy".into())).unwrap();
    app.poll_rename_recheck();
    let line = app.game_rename.recheck_line.clone().unwrap();
    assert!(
        line.contains("not verified until you re-check it"),
        "{line}"
    );
    assert!(!app.game_rename.reload_pending);
}

/// The library's games, as the Game Details page holds them.
fn games(database: &Path) -> Vec<super::super::library::Game> {
    archivefs_core::Database::open_read_only(database)
        .unwrap()
        .load_archives()
        .unwrap()
        .into_iter()
        .map(super::super::library::Game::from_archive)
        .collect()
}

fn found(stem: &str) -> Option<super::Suggested> {
    Some(super::Suggested::Name(super::Suggestion {
        stem: stem.into(),
        catalogue: "no-intro-nes".into(),
    }))
}

/// The card opened for `game` with its lookup still running; the returned
/// sender answers it.
fn opened_waiting(
    card: &mut State,
    game: &super::super::library::Game,
) -> std::sync::mpsc::Sender<Option<super::Suggested>> {
    card.open(game);
    let (sender, receiver) = std::sync::mpsc::channel();
    card.suggestion = Some(receiver);
    sender
}

#[test]
fn a_chosen_title_without_a_file_name_says_so_instead_of_staying_silent() {
    let temp = tempfile::tempdir().unwrap();
    let (database, _game, _id) = library(temp.path());
    let mut card = state(temp.path(), database.clone());
    let game = &games(&database)[0];
    let answer = opened_waiting(&mut card, game);
    let why = "you chose this title yourself, and the catalogue's file name for it was not saved. If the catalogue changed, undo your choice and choose again to read it; if the catalogue lists the file more than once, choosing again will not help";
    answer
        .send(Some(super::Suggested::Because(why.into())))
        .unwrap();
    card.poll_suggestion();
    assert_eq!(card.not_suggested_because.as_deref(), Some(why));
    assert!(card.suggested_from.is_none());
}

#[test]
fn the_verified_name_fills_an_untouched_field_and_is_labelled() {
    let temp = tempfile::tempdir().unwrap();
    let (database, _game, _id) = library(temp.path());
    let mut card = state(temp.path(), database.clone());
    let game = &games(&database)[0];
    let answer = opened_waiting(&mut card, game);
    assert_eq!(card.typed, "Old");
    card.poll_suggestion();
    assert_eq!(card.typed, "Old", "nothing changes while the lookup runs");
    answer.send(found("Zelda (USA)")).unwrap();
    card.poll_suggestion();
    assert_eq!(card.typed, "Zelda (USA)");
    assert_eq!(card.suggested_from.as_deref(), Some("no-intro-nes"));
    // The file's own extension stays: the preview names Zelda (USA).nes.
    card.preview_now(&game.archive.absolute_path);
    match &card.preview {
        Some(Ok(preview)) => assert_eq!(
            preview.destination.file_name().unwrap().to_string_lossy(),
            "Zelda (USA).nes"
        ),
        other => panic!("{:?}", other.as_ref().map(|r| r.as_ref().err())),
    }
}

#[test]
fn a_name_typed_while_the_lookup_runs_is_never_replaced() {
    let temp = tempfile::tempdir().unwrap();
    let (database, _game, _id) = library(temp.path());
    let mut card = state(temp.path(), database.clone());
    let answer = opened_waiting(&mut card, &games(&database)[0]);
    card.typed = "My Own Name".into();
    answer.send(found("Zelda (USA)")).unwrap();
    card.poll_suggestion();
    assert_eq!(card.typed, "My Own Name");
    assert_eq!(card.suggested_from, None);
    assert!(
        card.suggestion.is_none(),
        "the answer was taken and dropped"
    );
}

#[test]
fn an_answer_for_a_game_no_longer_open_is_ignored() {
    let temp = tempfile::tempdir().unwrap();
    let (database, game_path, _id) = library(temp.path());
    // A second game in the same library.
    let other = game_path.with_file_name("Second.nes");
    std::fs::write(&other, b"NES\x1a second").unwrap();
    {
        let mut db = archivefs_core::Database::open_or_create(&database).unwrap();
        let root = temp.path().join("games");
        let folder = db.list_source_folders().unwrap()[0].id;
        let archive = archivefs_core::Archive::from_path_in_root(&other, &root).unwrap();
        db.upsert_archive(folder, &root, &archive).unwrap();
    }
    let all = games(&database);
    let first = all
        .iter()
        .find(|g| g.archive.absolute_path == game_path)
        .unwrap();
    let second = all
        .iter()
        .find(|g| g.archive.absolute_path == other)
        .unwrap();
    let mut card = state(temp.path(), database.clone());
    let first_answer = opened_waiting(&mut card, first);
    card.open(second);
    // The first game's lookup finishes after the switch.
    let _ = first_answer.send(found("First Game (USA)"));
    card.poll_suggestion();
    assert_eq!(card.typed, "Second");
    assert_eq!(card.suggested_from, None);
    assert!(card.is_open_for(second.archive.id));
}

#[test]
fn no_trustworthy_name_leaves_the_current_one() {
    let temp = tempfile::tempdir().unwrap();
    let (database, _game, _id) = library(temp.path());
    let mut card = state(temp.path(), database.clone());
    let answer = opened_waiting(&mut card, &games(&database)[0]);
    answer.send(None).unwrap();
    card.poll_suggestion();
    assert_eq!(card.typed, "Old");
    assert_eq!(card.suggested_from, None);
    // A lookup whose worker went away also leaves it.
    let answer = opened_waiting(&mut card, &games(&database)[0]);
    drop(answer);
    card.poll_suggestion();
    assert_eq!(card.typed, "Old");
    assert!(card.suggestion.is_none());
}

/// Owner request 2026-11-26 (Check Games C4): the rename field starts with
/// the verified catalogue name, keeping the file's own extension.
mod verified_name_prefill {
    use super::super::{Suggestion, suggested_stem};
    use archivefs_core::VerifiedDatName as V;
    use std::path::Path;

    fn usable(rom: &str, game: &str, member: bool) -> V {
        V::Usable {
            rom_name: rom.into(),
            game_name: game.into(),
            dat_source_id: "no-intro-gbc".into(),
            through_archive_member: member,
        }
    }

    fn stem(dat: V, source: &str) -> Option<String> {
        suggested_stem(dat, Path::new(source)).map(|s| s.stem)
    }

    #[test]
    fn a_loose_file_takes_the_catalogue_file_name() {
        assert_eq!(
            suggested_stem(
                usable(
                    "Ecco the Dolphin (USA).gbc",
                    "Ecco the Dolphin (USA)",
                    false
                ),
                Path::new("/g/ecco.GBC"),
            ),
            Some(Suggestion {
                stem: "Ecco the Dolphin (USA)".into(),
                catalogue: "no-intro-gbc".into(),
            })
        );
    }

    #[test]
    fn archives_and_other_extensions_follow_bulk_rename_and_keep_their_name() {
        // A ZIP holding one exactly verified game takes the game's name
        // (owner zip rule 2026-11-26), in bulk Rename and here alike.
        assert_eq!(
            stem(
                usable("Ecco Jr. (USA).gbc", "Ecco Jr. (USA)", true),
                "/g/ecco.zip"
            ),
            Some("Ecco Jr. (USA)".into())
        );
        // Other containers keep their name.
        assert_eq!(
            stem(
                usable("Ecco Jr. (USA).gbc", "Ecco Jr. (USA)", true),
                "/g/ecco.7z"
            ),
            None
        );
        // A loose file whose catalogue entry has another extension.
        assert_eq!(
            stem(
                usable("Game (Europe).bin", "Game (Europe)", false),
                "/g/game.md"
            ),
            None
        );
        // Agreement with bulk Rename, case by case.
        for (dat, source) in [
            (
                usable(
                    "Ecco the Dolphin (USA).gbc",
                    "Ecco the Dolphin (USA)",
                    false,
                ),
                "/g/e.gbc",
            ),
            (
                usable("Ecco Jr. (USA).gbc", "Ecco Jr. (USA)", true),
                "/g/e.zip",
            ),
            (
                usable("Ecco Jr. (USA).gbc", "Ecco Jr. (USA)", true),
                "/g/e.7z",
            ),
            (
                usable("Game (Europe).bin", "Game (Europe)", false),
                "/g/game.md",
            ),
        ] {
            let bulk =
                crate::rom_organisation_page::choose_name(dat.clone(), None, Path::new(source))
                    .name
                    .map(|name| {
                        Path::new(&name)
                            .file_stem()
                            .unwrap()
                            .to_string_lossy()
                            .into_owned()
                    });
            assert_eq!(stem(dat, source), bulk, "{source}");
        }
    }

    #[test]
    fn no_verified_name_or_an_unsafe_one_leaves_the_current_name() {
        assert_eq!(stem(V::None, "/g/x.gbc"), None);
        assert_eq!(stem(V::NotUsable("stale".into()), "/g/x.gbc"), None);
        // What core returns when catalogues disagree or name several
        // entries (core test `the_rule_refuses_ambiguity_disagreement_and_missing_names`).
        assert_eq!(
            stem(
                V::NotUsable("the catalogues disagree on this game's name".into()),
                "/g/x.gbc"
            ),
            None
        );
        assert_eq!(
            stem(
                V::NotUsable("a catalogue check found more than one possible match".into()),
                "/g/x.gbc"
            ),
            None
        );
        assert_eq!(stem(usable("a\\b.gbc", "a\\b", false), "/g/x.gbc"), None);
        assert_eq!(
            stem(usable("ctl\u{1b}.gbc", "ctl\u{1b}", false), "/g/x.gbc"),
            None
        );
        assert_eq!(stem(usable(" .gbc", " ", false), "/g/x.gbc"), None);
        assert_eq!(stem(usable("a/b.gbc", "a/b", false), "/g/x.gbc"), None);
        assert_eq!(
            stem(usable(".hidden.gbc", ".hidden", false), "/g/x.gbc"),
            None
        );
    }
}

/// Owner 2026-12-03 (B22): the Rename preview says what RomM is predicted
/// to do with the game's entry, and nothing when RomM does not list it.
#[test]
fn the_rename_preview_predicts_what_rom_m_does() {
    let library = std::path::Path::new("/lib");
    let cache = crate::rom_organisation_page::external::romm_test_cache(
        library,
        &[(1, 10, "snes", "Game.sfc")],
        1,
    );
    let note = super::romm_note(
        &cache,
        &library.join("snes/Game.sfc"),
        &library.join("snes/Game (USA).sfc"),
    )
    .expect("RomM lists the game");
    assert!(
        note.starts_with("RomM (predicted) Game (USA).sfc: keeps its entry"),
        "{note}"
    );
    assert!(note.contains("History confirms it"));
    assert!(
        super::romm_note(
            &cache,
            &library.join("snes/Other.sfc"),
            &library.join("snes/Other (USA).sfc")
        )
        .is_none()
    );
}

/// Preview of a single rename asks ES-DE's folders through the storage gate
/// on the window thread: with ES-DE's ROM folder on a silent drive there is
/// no artwork note, at once, instead of a frozen window.
#[test]
fn the_artwork_note_with_es_de_on_a_silent_drive_is_left_out_without_waiting() {
    use archivefs_core::bounded_paths::{PathGate, with_gate};
    use archivefs_core::repair::duplicate_storage::StorageMap;
    let mounted = "/artwork-note-silent-drive-test";
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let settings = home.join("ES-DE/settings");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(
        settings.join("es_settings.xml"),
        format!(
            "<?xml version=\"1.0\"?>\n<string name=\"ROMDirectory\" value=\"{mounted}/ROMs\" />\n"
        ),
    )
    .unwrap();
    let gate = std::sync::Arc::new(PathGate::with(
        StorageMap::from_mountinfo(&format!(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {mounted} rw - nfs4 server:/x rw\n"
        )),
        std::time::Duration::from_millis(150),
        std::time::Duration::from_secs(30),
    ));
    let (release, held) = std::sync::mpsc::channel::<()>();
    let roms = PathBuf::from(format!("{mounted}/ROMs"));
    assert_eq!(gate.ask(&roms, move || held.recv().is_ok()), None);
    let started = std::time::Instant::now();
    let note = with_gate(&gate, || {
        super::artwork_note(&home, &roms.join("nes/Old.nes"), &roms.join("nes/New.nes"))
    });
    assert_eq!(note, None);
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    release.send(()).unwrap();
}

fn gated(card: &mut State) -> std::sync::Arc<super::TestGate> {
    let gate = std::sync::Arc::new(super::TestGate::default());
    card.gate = Some(gate.clone());
    gate
}

/// Pressing Preview returns at once even when the worker is held (a locked
/// library, a slow drive); the card shows its working state; the second press
/// does nothing; the answer arrives later.
#[test]
fn preview_returns_at_once_and_the_card_shows_working() {
    let temp = tempfile::tempdir().unwrap();
    let (database, game, _) = library(temp.path());
    let mut card = state(temp.path(), database);
    card.typed = "New Game (USA)".into();
    let gate = gated(&mut card);
    card.start_preview(&game);
    assert!(card.is_working(), "the click returned with the worker held");
    assert!(
        card.working_words()
            .is_some_and(|words| words.contains("preview"))
    );
    assert!(card.preview.is_none());
    let generation = card.generation;
    card.start_preview(&game);
    assert_eq!(card.generation, generation, "a second press does nothing");
    gate.release();
    card.wait_for_worker();
    assert!(!card.is_working());
    assert!(matches!(card.preview, Some(Ok(_))));
}

/// Apply returns at once too: nothing is renamed while the worker is held,
/// and the list reload is asked for only when the result arrives.
#[test]
fn apply_returns_at_once_and_renames_when_the_worker_answers() {
    let temp = tempfile::tempdir().unwrap();
    let (database, game, id) = library(temp.path());
    let mut card = state(temp.path(), database);
    card.typed = "New Game (USA)".into();
    card.preview_now(&game);
    assert!(matches!(card.preview, Some(Ok(_))));
    let gate = gated(&mut card);
    card.start_apply(id);
    assert!(card.is_working(), "the click returned with the worker held");
    assert!(
        card.working_words()
            .is_some_and(|words| words.contains("Renaming"))
    );
    assert!(game.exists(), "nothing is renamed before the worker runs");
    assert_eq!(card.poll_working(), None, "no answer yet, no reload");
    gate.release();
    assert_eq!(card.wait_for_worker(), Some(id), "the reload is asked for");
    assert!(!game.exists());
    assert!(matches!(&card.outcome, Some(Ok(message)) if message.contains("Undo is in History")));
}

/// A preview answer that arrives after the card moved on (another game
/// opened, the text changed and Preview pressed again) is dropped.
#[test]
fn a_preview_for_an_older_generation_is_ignored() {
    let temp = tempfile::tempdir().unwrap();
    let (database, game, _) = library(temp.path());
    let mut card = state(temp.path(), database);
    card.typed = "New Game (USA)".into();
    let gate = gated(&mut card);
    card.start_preview(&game);
    card.generation += 1; // what opening another game does
    gate.release();
    card.wait_for_worker();
    assert!(card.preview.is_none(), "the stale answer was dropped");
}

/// A busy library is explained in plain words; the raw text is kept for
/// Technical details, and "Nothing was changed" only where it is known.
#[test]
fn a_locked_library_is_explained_in_plain_words() {
    let raw = "could not write the transaction journal: database is locked";
    let sure = super::plain_failure(raw, true).unwrap();
    assert_eq!(
        sure,
        "EmuWiz is saving something else in your library right now. Try again in a moment. Nothing was changed."
    );
    let unsure = super::plain_failure(raw, false).unwrap();
    assert!(unsure.ends_with("Check History before trying again."));
    assert!(!unsure.contains("database is locked"));
    assert!(super::plain_failure("some other problem", true).is_none());
}

/// Editing the name (or the folder box) while a preview is being worked out
/// drops that answer: Rename never applies a name the person has changed.
#[test]
fn a_name_changed_while_the_preview_is_worked_out_drops_its_answer() {
    let temp = tempfile::tempdir().unwrap();
    let (database, game, _) = library(temp.path());
    let mut card = state(temp.path(), database);
    card.typed = "New Game (USA)".into();
    let gate = gated(&mut card);
    card.start_preview(&game);
    // What the card does when the text or the folder box changes.
    card.typed = "Another Name".into();
    card.generation += 1;
    card.preview = None;
    gate.release();
    card.wait_for_worker();
    assert!(
        card.preview.is_none(),
        "the old name's preview is not shown"
    );
    assert!(
        !matches!(card.preview, Some(Ok(_))),
        "so Rename is not ready"
    );
}

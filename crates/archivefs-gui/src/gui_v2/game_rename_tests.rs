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

/// The card's own path: the preview and the rename run on workers (the
/// window never waits on the game's drive) and arrive through poll_preview / poll_apply; a
/// preview made for a name that was changed meanwhile is not shown.
#[test]
fn the_card_previews_and_renames_on_workers() {
    let temp = tempfile::tempdir().unwrap();
    let (database, game, _) = library(temp.path());
    let mut card = state(temp.path(), database);
    let settle = |card: &mut State| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut renamed = false;
        while card.working() {
            assert!(
                std::time::Instant::now() < deadline,
                "the worker never answered"
            );
            card.poll_preview();
            renamed |= card.poll_apply().is_some();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        renamed
    };

    // A name changed while its preview is made: that preview is dropped.
    card.typed = "First Try".into();
    card.start_preview(&game);
    assert!(card.working() && card.preview.is_none());
    card.typed = "New Game (USA)".into();
    card.forget_preview();
    assert!(!settle(&mut card));
    assert!(card.preview.is_none(), "not shown for the old name");

    card.start_preview(&game);
    assert!(!settle(&mut card));
    assert!(
        matches!(&card.preview, Some(Ok(preview)) if preview.new_file_name == "New Game (USA).nes"),
        "{:?}",
        card.preview.as_ref().map(|r| r.as_ref().err())
    );
    card.start_confirm();
    assert!(card.working(), "renaming on its worker");
    assert!(settle(&mut card), "renamed, so the list is reloaded");
    assert!(game.with_file_name("New Game (USA).nes").exists() && !game.exists());
    assert!(matches!(&card.outcome, Some(Ok(message)) if message.contains("Undo is in History")));
}

/// Review (2026-12-25): while one game's rename runs on its worker, nothing
/// else that changes the library's files starts beside it (Organise, Bulk
/// Rename, a rename or Undo in History, a library load), and its result is
/// taken whichever page is shown, for the game it was started for.
#[test]
fn a_running_single_rename_keeps_other_changes_out_and_its_result_with_its_game() {
    let context = eframe::egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    assert_eq!(app.other_change_reason(), None);
    assert!(!app.catalogue_being_changed());
    let (sender, receiver) = std::sync::mpsc::channel();
    app.game_rename.open_for = Some(7);
    app.game_rename.applying = Some(receiver);
    app.game_rename.applying_for = Some((Some(7), std::time::Instant::now()));
    assert!(app.game_rename.applying());
    assert_eq!(
        app.other_change_reason(),
        Some("a rename"),
        "Organise refuses"
    );
    assert!(app.catalogue_being_changed(), "no library load beside it");
    // Another game opened meanwhile cannot take this rename's result: its
    // card does not open while the rename runs, and the result is still
    // tagged with game 7.
    drop(sender);
    app.game_rename.open_for = Some(8);
    assert_eq!(
        app.game_rename.poll_apply(),
        None,
        "stopped without a result"
    );
    assert!(!app.game_rename.applying());
    assert_eq!(app.other_change_reason(), None);
}

/// Review (2026-12-25): a rename that waits on a silent drive says so after
/// a few seconds, and that nothing is lost.
#[test]
fn a_long_rename_says_it_is_waiting_for_the_drive() {
    assert_eq!(
        super::renaming_line(std::time::Duration::from_secs(1)),
        "Renaming…"
    );
    let long = super::renaming_line(std::time::Duration::from_secs(12));
    assert!(
        long.contains("still waiting for the game's drive to answer (12 s)"),
        "{long}"
    );
    assert!(long.contains("Nothing is lost"), "{long}");
}

/// ORACLE (2026-12-25): "Close anyway" while one game is renamed with its
/// save. The process ends with the journal still Applying (here: written
/// back as a run cut short leaves it). The next start's check finds it and
/// says so, and Undo then puts the game and its save back together, by
/// content.
#[test]
fn a_rename_cut_short_by_close_anyway_is_found_next_start_and_undo_keeps_game_and_save_together() {
    use archivefs_core::dat::rename_apply::model::TransactionState;
    let temp = tempfile::tempdir().unwrap();
    let (database, game, _) = library(temp.path());
    let save = game.with_extension("srm");
    std::fs::write(&save, b"save made before the rename").unwrap();
    let mut card = state(temp.path(), database);
    card.saves = Some(
        archivefs_core::dat::rom_organisation::game_rename::RetroArchSaveLocations {
            directories: vec![game.parent().unwrap().to_path_buf()],
            ..Default::default()
        },
    );
    card.typed = "New Game (USA)".into();
    card.preview_now(&game);
    assert!(
        matches!(&card.preview, Some(Ok(preview)) if !preview.saves.is_empty()),
        "the save goes with the game: {:?}",
        card.preview.as_ref().map(|r| r.as_ref().err())
    );
    assert!(card.confirm());
    let journal = temp.path().join("journal");
    let (read, _) = archivefs_core::dat::rename_apply::journal::list_journals(&journal);
    assert_eq!(read.len(), 1);
    let mut cut_short = read[0].clone();
    // The window closed before the run recorded its end.
    cut_short.state = TransactionState::Applying;
    archivefs_core::dat::rename_apply::journal::write_journal(&journal, &cut_short).unwrap();

    // The next start: History's journals are read and the rename is named.
    let (read, _) = archivefs_core::dat::rename_apply::journal::list_journals(&journal);
    let found = super::super::organise::interrupted_renames(&journal, &read);
    assert_eq!(found.len(), 1, "found at the next start");
    assert_eq!(found[0].transaction_id, cut_short.transaction_id);

    // Undo puts both back, each with its own content.
    let said = archivefs_core::dat::rom_organisation::game_rename::undo_rename_by_id(
        &journal,
        &cut_short.transaction_id,
        &std::sync::atomic::AtomicBool::new(false),
    );
    assert!(said.is_ok(), "{said:?}");
    assert_eq!(std::fs::read(&game).unwrap(), b"NES\x1a synthetic");
    assert_eq!(
        std::fs::read(&save).unwrap(),
        b"save made before the rename"
    );
    assert!(!game.with_file_name("New Game (USA).nes").exists());
    assert!(!game.with_file_name("New Game (USA).srm").exists());
    let (read, _) = archivefs_core::dat::rename_apply::journal::list_journals(&journal);
    assert!(
        super::super::organise::interrupted_renames(&journal, &read).is_empty(),
        "not named again once undone"
    );
}

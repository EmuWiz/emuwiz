//! One-game typed rename: real files and a disposable library database.
use super::game_rename::*;

/// Tests approve what they previewed, as the Rename page's button does.
fn apply_game_rename(
    preview: &GameRenamePreview,
    database: &crate::Database,
    journal_dir: &Path,
    cancel: &AtomicBool,
    save_locations: &RetroArchSaveLocations,
) -> Result<crate::dat::rename_apply::ApplyOutcome, String> {
    let approval = approve_preview(&[preview], ApprovalSurface::RenamePageButton);
    super::game_rename::apply_game_rename(
        preview,
        &approval,
        database,
        journal_dir,
        cancel,
        save_locations,
    )
}
use super::rollback_organisation_transaction;
use crate::dat::rename_apply::{RollbackResult, TransactionState};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

struct Lib {
    temp: tempfile::TempDir,
    db: crate::Database,
    root: PathBuf,
    game: PathBuf,
    id: i64,
}

impl Lib {
    fn new(file: &str, platform: Option<&str>) -> Self {
        Self::try_new(file, platform).unwrap()
    }

    /// `None` for a file name the library does not take in as an archive.
    fn try_new(file: &str, platform: Option<&str>) -> Option<Self> {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        std::fs::create_dir_all(root.join("nes")).unwrap();
        let game = root.join("nes").join(file);
        std::fs::write(&game, b"NES\x1a synthetic rom").unwrap();
        let mut db = crate::Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        let archive = crate::Archive::from_path_in_root(&game, &root)?;
        let id = db
            .upsert_archive(folder, &root, &archive)
            .unwrap()
            .archive_id;
        if let Some(platform) = platform {
            db.set_manual_platform(id, platform).unwrap();
        }
        Some(Self {
            temp,
            db,
            root,
            game,
            id,
        })
    }
    fn journal(&self) -> PathBuf {
        self.temp.path().join("journal")
    }
    fn id_at(&self, path: &Path) -> Option<i64> {
        self.db.find_archive_id_by_absolute_path(path).unwrap()
    }
}

fn none() -> RetroArchSaveLocations {
    RetroArchSaveLocations::default()
}

fn no_cancel() -> AtomicBool {
    AtomicBool::new(false)
}

#[test]
fn typed_name_keeps_the_extension() {
    let source = Path::new("/g/nes/Old.nes");
    assert_eq!(
        normalise_new_file_name(source, " Super Game ").unwrap(),
        "Super Game.nes"
    );
    assert_eq!(
        normalise_new_file_name(source, "Super Game.NES").unwrap(),
        "Super Game.nes"
    );
    assert_eq!(
        normalise_new_file_name(source, "Super Game (USA, Rev. 1)").unwrap(),
        "Super Game (USA, Rev. 1).nes"
    );
    assert!(
        normalise_new_file_name(source, "Game.zip")
            .unwrap_err()
            .contains(".nes")
    );
    for bad in ["", "  ", "a/b", "a\\b", ".hidden", "..", "bad\nname"] {
        assert!(normalise_new_file_name(source, bad).is_err(), "{bad:?}");
    }
    assert!(normalise_new_file_name(source, &"x".repeat(300)).is_err());
}

#[test]
fn rename_applies_rebinds_the_same_game_and_undoes() {
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name (USA)", 1, &none()).unwrap();
    let wanted = lib.root.join("nes").join("New Name (USA).nes");
    assert_eq!(preview.destination, wanted);
    assert!(lib.game.exists(), "a preview changes nothing");
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    assert_eq!(outcome.transaction.state, TransactionState::Applied);
    assert!(!lib.game.exists());
    assert_eq!(std::fs::read(&wanted).unwrap(), b"NES\x1a synthetic rom");
    assert_eq!(
        lib.id_at(&wanted),
        Some(lib.id),
        "same library entry, new path"
    );
    assert_eq!(lib.id_at(&lib.game), None);

    let mut transaction = outcome.transaction;
    let undo = rollback_organisation_transaction(
        &mut transaction,
        &lib.journal(),
        &no_cancel(),
        &preview.source_root,
    )
    .unwrap();
    assert_eq!(undo.rollback.result, RollbackResult::FullyRolledBack);
    assert!(lib.game.exists());
    assert!(!wanted.exists());
    assert_eq!(lib.id_at(&lib.game), Some(lib.id));
}

fn titles_of(lib: &Lib) -> (String, String) {
    rusqlite::Connection::open(lib.temp.path().join("library.sqlite3"))
        .unwrap()
        .query_row(
            "SELECT display_name, normalized_name FROM archives WHERE id=?1",
            [lib.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

fn set_title(lib: &Lib, title: &str) {
    rusqlite::Connection::open(lib.temp.path().join("library.sqlite3"))
        .unwrap()
        .execute(
            "UPDATE archives SET display_name=?1 WHERE id=?2",
            rusqlite::params![title, lib.id],
        )
        .unwrap();
}

#[test]
fn the_shown_title_follows_a_rename_of_its_file_and_undo_restores_it() {
    let lib = Lib::new("zelda_link_past_FINAL v2.nes", Some("nes"));
    assert_eq!(titles_of(&lib).0, "zelda_link_past_FINAL v2");
    let preview = preview_game_rename(
        &lib.db,
        &lib.game,
        "The Legend of Zelda - A Link to the Past (USA)",
        1,
        &none(),
    )
    .unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let (title, search) = titles_of(&lib);
    assert_eq!(title, "The Legend of Zelda - A Link to the Past (USA)");
    assert!(search.starts_with("the_legend_of_zelda"), "{search}");
    let mut transaction = outcome.transaction;
    rollback_organisation_transaction(
        &mut transaction,
        &lib.journal(),
        &no_cancel(),
        &preview.source_root,
    )
    .unwrap();
    assert_eq!(titles_of(&lib).0, "zelda_link_past_FINAL v2");
}

#[test]
fn a_title_the_person_chose_is_not_overwritten_by_a_rename() {
    let lib = Lib::new("Old Name.nes", Some("nes"));
    set_title(&lib, "My Favourite Game");
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    assert_eq!(titles_of(&lib).0, "My Favourite Game");
    let mut transaction = outcome.transaction;
    rollback_organisation_transaction(
        &mut transaction,
        &lib.journal(),
        &no_cancel(),
        &preview.source_root,
    )
    .unwrap();
    assert_eq!(titles_of(&lib).0, "My Favourite Game");
}

#[test]
fn existing_destination_is_refused_at_preview_and_at_apply() {
    let _insensitive = crate::dat::rename_apply::preflight::ForcedCase::insensitive();
    let lib = Lib::new("Old.nes", Some("nes"));
    let taken = lib.root.join("nes").join("Taken.nes");
    std::fs::write(&taken, b"someone else").unwrap();
    assert!(preview_game_rename(&lib.db, &lib.game, "Taken", 1, &none()).is_err());
    // On a drive that ignores capital letters, those alone are a clash too.
    assert!(preview_game_rename(&lib.db, &lib.game, "taken", 1, &none()).is_err());

    // Created after the preview: apply refuses and nothing moves.
    let preview = preview_game_rename(&lib.db, &lib.game, "Later", 1, &none()).unwrap();
    let later = lib.root.join("nes").join("Later.nes");
    std::fs::write(&later, b"arrived late").unwrap();
    let refused =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap_err();
    assert!(refused.contains("appeared after the preview"), "{refused}");
    assert!(refused.contains("nothing is overwritten"), "{refused}");
    assert!(lib.game.exists());
    assert_eq!(std::fs::read(&later).unwrap(), b"arrived late");
    assert_eq!(std::fs::read(&taken).unwrap(), b"someone else");
    assert_eq!(lib.id_at(&lib.game), Some(lib.id));
}

#[test]
fn a_file_changed_after_preview_is_not_renamed() {
    let lib = Lib::new("Old.nes", Some("nes"));
    let preview = preview_game_rename(&lib.db, &lib.game, "New", 1, &none()).unwrap();
    std::fs::write(&lib.game, b"different content, different size").unwrap();
    assert!(apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).is_err());
    assert!(lib.game.exists());
    assert!(!lib.root.join("nes").join("New.nes").exists());
}

#[test]
fn a_file_named_by_a_playlist_or_cue_sheet_is_refused() {
    for (sheet, text) in [
        ("Game.m3u", "Game (Disc 1).nes\nGame (Disc 2).nes\n"),
        ("Game.cue", "FILE \"Game (Disc 1).nes\" BINARY\n"),
    ] {
        let lib = Lib::new("Game (Disc 1).nes", Some("nes"));
        std::fs::write(lib.root.join("nes").join(sheet), text).unwrap();
        let error = preview_game_rename(&lib.db, &lib.game, "Renamed", 1, &none()).unwrap_err();
        assert!(error.contains(sheet), "{error}");
        assert!(lib.game.exists());
    }
}

#[test]
fn same_name_unknown_platform_and_missing_rows_are_refused() {
    let lib = Lib::new("Old.nes", Some("nes"));
    assert!(
        preview_game_rename(&lib.db, &lib.game, "Old", 1, &none())
            .unwrap_err()
            .contains("already")
    );
    let unknown = Lib::new("Old.nes", None);
    assert!(preview_game_rename(&unknown.db, &unknown.game, "New", 1, &none()).is_err());
    assert!(unknown.game.exists());
    let stray = lib.root.join("nes").join("Stray.nes");
    std::fs::write(&stray, b"x").unwrap();
    assert!(
        preview_game_rename(&lib.db, &stray, "New", 1, &none())
            .unwrap_err()
            .contains("not in the library")
    );
}

#[test]
fn version_numbers_and_unicode_are_handled() {
    let source = Path::new("/g/nes/Old.nes");
    assert_eq!(
        normalise_new_file_name(source, "Game v1.2").unwrap(),
        "Game v1.2.nes"
    );
    assert_eq!(
        normalise_new_file_name(source, "Vol.2").unwrap(),
        "Vol.2.nes"
    );
    assert_eq!(
        normalise_new_file_name(source, "Dr. Mario").unwrap(),
        "Dr. Mario.nes"
    );
    // A multi-byte letter where the extension would be must not panic or
    // produce a mangled name (U+212A KELVIN SIGN lowercases to ASCII 'k').
    let k7 = Path::new("/g/to7/Old.k7");
    assert_eq!(
        normalise_new_file_name(k7, "Game\u{212A}7").unwrap(),
        "Game\u{212A}7.k7"
    );
    assert_eq!(
        normalise_new_file_name(Path::new("/g/cpc/Old.dsk"), "Ga.\u{212A}").unwrap(),
        "Ga.\u{212A}.dsk"
    );
    assert_eq!(
        normalise_new_file_name(source, "Jeux é").unwrap(),
        "Jeux é.nes"
    );
}

#[test]
fn arcade_sets_keep_their_names() {
    let lib = Lib::new("pacman.nes", Some("Arcade"));
    let error = preview_game_rename(&lib.db, &lib.game, "Pac-Man", 1, &none()).unwrap_err();
    assert!(error.contains("Arcade"), "{error}");
    let mut by_role = Lib::new("galaga.nes", Some("nes"));
    by_role
        .db
        .set_source_role(&by_role.root, crate::SourceRole::ArcadeRomset)
        .unwrap();
    assert!(preview_game_rename(&by_role.db, &by_role.game, "Galaga", 1, &none()).is_err());
    assert!(lib.game.exists() && by_role.game.exists());
}

#[test]
fn every_arcade_machine_system_keeps_its_file_names_wherever_the_file_sits() {
    // By the game's system, never by its folder: a file with an unusual name
    // in an ordinary folder is held as well as a tidy one, and nothing moves.
    for system in ["Arcade", "NeoGeo", "NeoGeo64", "Daphne"] {
        for file in ["cliffhgr.zip", "Cliff Hanger (copy).zip", "neogeo.zip"] {
            let lib = Lib::new(file, Some(system));
            let error =
                preview_game_rename(&lib.db, &lib.game, "Friendly", 1, &none()).expect_err(system);
            assert!(
                error.contains("must keep their set name"),
                "{system}: {error}"
            );
            assert!(lib.game.exists(), "{system} {file}: nothing moved");
        }
    }
}

#[test]
fn neo_geo_cd_is_a_disc_system_and_can_still_be_renamed() {
    let lib = Lib::new("Game.nes", Some("Neo Geo CD"));
    let preview = preview_game_rename(&lib.db, &lib.game, "Friendly", 1, &none()).unwrap();
    assert_eq!(
        preview.name_policy(),
        crate::dat::rename_policy::NamePolicy::MayRename
    );
}

#[test]
fn a_preview_for_an_arcade_machine_game_keeps_its_name_at_apply_too() {
    // An old preview or saved approval must not rename after an update: the
    // apply side asks the same question with the game's system.
    let lib = Lib::new("Old.nes", Some("nes"));
    let mut preview = preview_game_rename(&lib.db, &lib.game, "New", 1, &none()).unwrap();
    for entry in &mut preview.plan.entries {
        entry.platform = Some("Daphne".into());
    }
    assert_eq!(
        preview.name_policy(),
        crate::dat::rename_policy::NamePolicy::KeepsItsName
    );
    assert!(preview.keeps_its_name().is_some());
}

#[test]
fn a_library_folder_removed_after_preview_refuses_the_apply() {
    let lib = Lib::new("Old.nes", Some("nes"));
    let preview = preview_game_rename(&lib.db, &lib.game, "New", 1, &none()).unwrap();
    rusqlite::Connection::open(lib.db.path())
        .unwrap()
        .execute(
            "UPDATE source_folders SET removed_from_config_at = '2026-11-19T00:00:00Z'",
            [],
        )
        .unwrap();
    assert!(apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).is_err());
    assert!(lib.game.exists());
}

#[test]
fn history_can_open_the_rename_for_undo() {
    let lib = Lib::new("Old.nes", Some("nes"));
    let preview = preview_game_rename(&lib.db, &lib.game, "New", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    assert!(super::is_organisation_transaction(&outcome.transaction));
    let mut reopened =
        super::open_history_transaction_for_undo(&lib.journal(), &outcome.transaction).unwrap();
    let undo = rollback_organisation_transaction(
        &mut reopened,
        &lib.journal(),
        &no_cancel(),
        &preview.source_root,
    )
    .unwrap();
    assert_eq!(undo.rollback.result, RollbackResult::FullyRolledBack);
    assert!(lib.game.exists());
    assert_eq!(lib.id_at(&lib.game), Some(lib.id));
}

fn saves_in(dir: &Path) -> RetroArchSaveLocations {
    RetroArchSaveLocations {
        directories: vec![dir.to_path_buf()],
        ..Default::default()
    }
}

#[test]
fn a_game_is_renamed_with_its_retroarch_saves_and_one_undo_puts_all_back() {
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let saves = lib.temp.path().join("ra-saves");
    // Beside the game (RetroArch's default) and in a configured folder,
    // sorted by core and by content folder.
    let mut files = vec![(lib.root.join("nes").join("Zelda.srm"), "Zelda (USA).srm")];
    for (relative, renamed) in [
        ("Zelda.state", "Zelda (USA).state"),
        ("Nestopia/Zelda.state1", "Zelda (USA).state1"),
        ("Nestopia/nes/Zelda.state.auto", "Zelda (USA).state.auto"),
        ("Zelda.state.png", "Zelda (USA).state.png"),
    ] {
        files.push((saves.join(relative), renamed));
    }
    for (index, (file, _)) in files.iter().enumerate() {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, format!("save {index}")).unwrap();
    }
    let preview =
        preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &saves_in(&saves)).unwrap();
    assert_eq!(preview.saves.len(), 5);
    assert!(
        preview
            .notes
            .iter()
            .any(|note| note.contains("Zelda.srm") && note.contains("Zelda (USA).srm")),
        "{:?}",
        preview.notes
    );
    let outcome = apply_game_rename(
        &preview,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &saves_in(&saves),
    )
    .unwrap();
    assert_eq!(outcome.transaction.state, TransactionState::Applied);
    assert_eq!(outcome.transaction.entries.len(), 6);
    let renamed_game = lib.root.join("nes").join("Zelda (USA).nes");
    assert_eq!(lib.id_at(&renamed_game), Some(lib.id));
    for (index, (file, renamed)) in files.iter().enumerate() {
        let moved = file.with_file_name(renamed);
        assert!(!file.exists(), "{}", file.display());
        assert_eq!(
            std::fs::read(&moved).unwrap(),
            format!("save {index}").as_bytes()
        );
    }

    // One History Undo puts the game and every save back.
    assert!(super::is_organisation_transaction(&outcome.transaction));
    let mut reopened =
        super::open_history_transaction_for_undo(&lib.journal(), &outcome.transaction).unwrap();
    let undo = rollback_organisation_transaction(
        &mut reopened,
        &lib.journal(),
        &no_cancel(),
        &preview.source_root,
    )
    .unwrap();
    assert_eq!(undo.rollback.result, RollbackResult::FullyRolledBack);
    assert_eq!(lib.id_at(&lib.game), Some(lib.id));
    for (index, (file, renamed)) in files.iter().enumerate() {
        assert_eq!(
            std::fs::read(file).unwrap(),
            format!("save {index}").as_bytes()
        );
        assert!(!file.with_file_name(renamed).exists());
    }
}

#[test]
fn saves_that_cannot_be_renamed_safely_refuse_and_nothing_changes() {
    // The new save name is taken: never overwritten.
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let folder = lib.root.join("nes");
    std::fs::write(folder.join("Zelda.srm"), b"mine").unwrap();
    std::fs::write(folder.join("Zelda (USA).srm"), b"someone else's").unwrap();
    let error = preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &none()).unwrap_err();
    assert!(error.contains("would overwrite"), "{error}");
    assert_eq!(
        std::fs::read(folder.join("Zelda (USA).srm")).unwrap(),
        b"someone else's"
    );

    // Another library game with the same name could own the save.
    let lib = Lib::new("Zelda.nes", Some("nes"));
    std::fs::write(lib.root.join("nes").join("Zelda.srm"), b"save").unwrap();
    std::fs::create_dir_all(lib.root.join("famicom")).unwrap();
    let twin = lib.root.join("famicom").join("Zelda.fds");
    std::fs::write(&twin, b"FDS synthetic").unwrap();
    let mut db = crate::Database::open_or_create(lib.temp.path().join("library.sqlite3")).unwrap();
    let folder_id = db.list_source_folders().unwrap()[0].id;
    let archive = crate::Archive::from_path_in_root(&twin, &lib.root).unwrap();
    db.upsert_archive(folder_id, &lib.root, &archive).unwrap();
    let error = preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &none()).unwrap_err();
    assert!(error.contains("cannot be told apart"), "{error}");

    // Genuinely ambiguous: "Gradius Vol.2.srm" is both Gradius Vol's second
    // memory card name and Gradius Vol.2's save.
    let lib = Lib::new("Gradius Vol.nes", Some("nes"));
    let folder = lib.root.join("nes");
    std::fs::write(folder.join("Gradius Vol.2.srm"), b"whose?").unwrap();
    let vol2 = folder.join("Gradius Vol.2.nes");
    std::fs::write(&vol2, b"NES synthetic vol2").unwrap();
    let mut db = crate::Database::open_or_create(lib.temp.path().join("library.sqlite3")).unwrap();
    let folder_id = db.list_source_folders().unwrap()[0].id;
    let archive = crate::Archive::from_path_in_root(&vol2, &lib.root).unwrap();
    db.upsert_archive(folder_id, &lib.root, &archive).unwrap();
    let error =
        preview_game_rename(&lib.db, &lib.game, "Gradius Vol (USA)", 1, &none()).unwrap_err();
    assert!(error.contains("cannot be told apart"), "{error}");
    assert_eq!(
        std::fs::read(folder.join("Gradius Vol.2.srm")).unwrap(),
        b"whose?"
    );

    // A save folder file with another name part before a save type.
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let ra = lib.temp.path().join("ra-saves");
    std::fs::create_dir_all(&ra).unwrap();
    std::fs::write(ra.join("Zelda.Quest.srm"), b"whose?").unwrap();
    let error =
        preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &saves_in(&ra)).unwrap_err();
    assert!(error.contains("could belong to another game"), "{error}");
    assert!(lib.game.exists());
    // An unindexed game file in a save folder is not a save either.
    std::fs::remove_file(ra.join("Zelda.Quest.srm")).unwrap();
    std::fs::write(ra.join("Zelda.zip"), b"PK synthetic").unwrap();
    let error =
        preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &saves_in(&ra)).unwrap_err();
    assert!(error.contains("could belong to another game"), "{error}");
    assert_eq!(
        std::fs::read(ra.join("Zelda.zip")).unwrap(),
        b"PK synthetic"
    );

    // The new name is another game's: the renamed save would be shared.
    let lib = Lib::new("Zelda.nes", Some("nes"));
    std::fs::write(lib.root.join("nes").join("Zelda.srm"), b"save").unwrap();
    let other = lib.root.join("nes").join("Other.zip");
    std::fs::write(&other, b"another game").unwrap();
    let mut db = crate::Database::open_or_create(lib.temp.path().join("library.sqlite3")).unwrap();
    let folder_id = db.list_source_folders().unwrap()[0].id;
    let archive = crate::Archive::from_path_in_root(&other, &lib.root).unwrap();
    db.upsert_archive(folder_id, &lib.root, &archive).unwrap();
    let error = preview_game_rename(&lib.db, &lib.game, "Other", 1, &none()).unwrap_err();
    assert!(error.contains("would be shared"), "{error}");
    assert!(!lib.root.join("nes").join("Other.srm").exists());
    assert_eq!(
        std::fs::read(lib.root.join("nes").join("Zelda.srm")).unwrap(),
        b"save"
    );

    // RetroArch is running: it could write the save under the old name.
    let lib = Lib::new("Zelda.nes", Some("nes"));
    std::fs::write(lib.root.join("nes").join("Zelda.srm"), b"save").unwrap();
    let running = RetroArchSaveLocations {
        retroarch_running: true,
        ..none()
    };
    let error = preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &running).unwrap_err();
    assert!(error.contains("RetroArch is running"), "{error}");
    // Without saves a running RetroArch does not matter.
    std::fs::remove_file(lib.root.join("nes").join("Zelda.srm")).unwrap();
    preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &running).unwrap();

    // A linked save is not a plain file.
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let elsewhere = lib.temp.path().join("elsewhere.srm");
    std::fs::write(&elsewhere, b"save").unwrap();
    std::os::unix::fs::symlink(&elsewhere, lib.root.join("nes").join("Zelda.srm")).unwrap();
    let error = preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &none()).unwrap_err();
    assert!(error.contains("not a plain file"), "{error}");
    assert!(lib.game.exists());
}

#[test]
fn a_longer_name_that_starts_the_same_is_another_game_and_is_left_alone() {
    // (game, the other game whose name starts the same, new name)
    for (game, other, new_name) in [
        (
            "Super Mario Bros",
            "Super Mario Bros. 3",
            "Super Mario Bros (USA)",
        ),
        (
            "Donkey Kong Jr",
            "Donkey Kong Jr. Math",
            "Donkey Kong Jr (USA)",
        ),
        ("Dr", "Dr. Mario", "Dr (USA)"),
        ("Gradius Vol", "Gradius Vol. 2", "Gradius Vol (Japan)"),
        // Names that themselves end in "Dr.", "Jr." and "Vol.".
        ("Mario Jr.", "Mario Jr. Deluxe", "Mario Jr. (USA)"),
        ("Doctor Dr.", "Doctor Dr. 2", "Doctor Dr. (USA)"),
        ("Pac-Man Vol.", "Pac-Man Vol. 2", "Pac-Man Vol. (USA)"),
    ] {
        let lib = Lib::new(&format!("{game}.nes"), Some("nes"));
        let folder = lib.root.join("nes");
        let ra = lib.temp.path().join("ra-saves");
        let core = ra.join("Nestopia");
        std::fs::create_dir_all(&core).unwrap();
        // The other game is in the library, with saves of its own beside it
        // and in the save folder.
        let other_game = folder.join(format!("{other}.nes"));
        std::fs::write(&other_game, b"NES synthetic other").unwrap();
        let mut db =
            crate::Database::open_or_create(lib.temp.path().join("library.sqlite3")).unwrap();
        let folder_id = db.list_source_folders().unwrap()[0].id;
        let archive = crate::Archive::from_path_in_root(&other_game, &lib.root).unwrap();
        db.upsert_archive(folder_id, &lib.root, &archive).unwrap();
        let theirs = [
            folder.join(format!("{other}.srm")),
            core.join(format!("{other}.srm")),
            core.join(format!("{other}.state1")),
            core.join(format!("{other}.state.auto")),
        ];
        // This game's saves: battery save, numbered and automatic states,
        // their thumbnails and a numbered memory card.
        let mine = [
            (folder.join(format!("{game}.srm")), "srm"),
            (core.join(format!("{game}.state")), "state"),
            (core.join(format!("{game}.state1")), "state1"),
            (core.join(format!("{game}.state12")), "state12"),
            (core.join(format!("{game}.state.auto")), "state.auto"),
            (core.join(format!("{game}.state1.png")), "state1.png"),
            (core.join(format!("{game}.1.mcr")), "1.mcr"),
        ];
        for (index, file) in theirs.iter().enumerate() {
            std::fs::write(file, format!("theirs {index}")).unwrap();
        }
        for (index, (file, _)) in mine.iter().enumerate() {
            std::fs::write(file, format!("mine {index}")).unwrap();
        }

        let preview = preview_game_rename(&lib.db, &lib.game, new_name, 1, &saves_in(&ra)).unwrap();
        assert_eq!(
            preview.saves.len(),
            mine.len(),
            "{game}: {:?}",
            preview.saves
        );
        let outcome = apply_game_rename(
            &preview,
            &lib.db,
            &lib.journal(),
            &no_cancel(),
            &saves_in(&ra),
        )
        .unwrap();
        assert_eq!(
            outcome.transaction.state,
            TransactionState::Applied,
            "{game}"
        );
        for (index, (file, rest)) in mine.iter().enumerate() {
            let moved = file.with_file_name(format!("{new_name}.{rest}"));
            assert!(!file.exists(), "{}", file.display());
            assert_eq!(
                std::fs::read(&moved).unwrap(),
                format!("mine {index}").as_bytes()
            );
        }
        for (index, file) in theirs.iter().enumerate() {
            assert_eq!(
                std::fs::read(file).unwrap(),
                format!("theirs {index}").as_bytes(),
                "{}",
                file.display()
            );
        }

        // Undo puts exactly this game's files back; the other game's stay.
        let mut reopened =
            super::open_history_transaction_for_undo(&lib.journal(), &outcome.transaction).unwrap();
        let undo = rollback_organisation_transaction(
            &mut reopened,
            &lib.journal(),
            &no_cancel(),
            &preview.source_root,
        )
        .unwrap();
        assert_eq!(
            undo.rollback.result,
            RollbackResult::FullyRolledBack,
            "{game}"
        );
        assert_eq!(lib.id_at(&lib.game), Some(lib.id));
        assert!(other_game.exists());
        for (index, (file, rest)) in mine.iter().enumerate() {
            assert_eq!(
                std::fs::read(file).unwrap(),
                format!("mine {index}").as_bytes()
            );
            assert!(!file.with_file_name(format!("{new_name}.{rest}")).exists());
        }
        for (index, file) in theirs.iter().enumerate() {
            assert_eq!(
                std::fs::read(file).unwrap(),
                format!("theirs {index}").as_bytes()
            );
        }
    }
}

/// #575 review: a library that cannot follow the game's Undo, or that another
/// program holds, never leaves the saves at the other name.
#[test]
fn a_library_refusal_keeps_the_game_and_saves_together_on_undo() {
    for locked in [false, true] {
        let lib = Lib::new("Zelda.nes", Some("nes"));
        let folder = lib.root.join("nes");
        std::fs::write(folder.join("Zelda.srm"), b"save").unwrap();
        std::fs::write(folder.join("Zelda.state"), b"state").unwrap();
        let preview = preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &none()).unwrap();
        let outcome =
            apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
        let sql = rusqlite::Connection::open(lib.db.path()).unwrap();
        let missing = |at: Option<&str>| {
            sql.execute(
                "UPDATE archives SET last_verified_missing_at=?1 WHERE id=?2",
                rusqlite::params![at, lib.id],
            )
            .unwrap();
        };
        if locked {
            sql.execute_batch("BEGIN IMMEDIATE").unwrap();
        } else {
            missing(Some("2026-01-01T00:00:00Z"));
        }
        let undo = || {
            // As History lists it now: an earlier Undo may have changed it.
            let path = crate::dat::rename_apply::journal_path(
                &lib.journal(),
                &outcome.transaction.transaction_id,
            )
            .unwrap();
            let listed = crate::dat::rename_apply::read_journal(&path).unwrap();
            let mut reopened =
                super::open_history_transaction_for_undo(&lib.journal(), &listed).unwrap();
            rollback_organisation_transaction(
                &mut reopened,
                &lib.journal(),
                &no_cancel(),
                &preview.source_root,
            )
            .map(|undo| undo.rollback.result)
        };
        let names = ["nes", "srm", "state"];
        let result = undo();
        assert!(
            !matches!(result, Ok(RollbackResult::FullyRolledBack)),
            "{result:?}"
        );
        for name in names {
            assert!(
                folder.join(format!("Zelda (USA).{name}")).exists(),
                "locked={locked} {name}: {result:?}"
            );
            assert!(!folder.join(format!("Zelda.{name}")).exists());
        }
        if locked {
            sql.execute_batch("ROLLBACK").unwrap();
        } else {
            missing(None);
        }
        assert_eq!(undo().unwrap(), RollbackResult::FullyRolledBack);
        for name in names {
            assert!(folder.join(format!("Zelda.{name}")).exists());
        }
    }
}

/// #591 thread: a file goes back but its folder cannot be confirmed on disk
/// (once, or for the rest of the Undo), whichever of the files it is.
#[test]
fn an_unconfirmed_file_never_parts_the_game_from_its_saves_on_undo() {
    use crate::dat::rename_apply::dirsync::{DirSyncEvent, set_test_hook};
    let names = ["nes", "srm", "state"];
    for failing in names {
        for lasting in [false, true] {
            let case = format!("{failing} lasting={lasting}");
            let lib = Lib::new("Zelda.nes", Some("nes"));
            let folder = lib.root.join("nes");
            std::fs::write(folder.join("Zelda.srm"), b"save").unwrap();
            std::fs::write(folder.join("Zelda.state"), b"state").unwrap();
            let preview =
                preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &none()).unwrap();
            let outcome =
                apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
                    .unwrap();
            let undo = || {
                let path = crate::dat::rename_apply::journal_path(
                    &lib.journal(),
                    &outcome.transaction.transaction_id,
                )
                .unwrap();
                let listed = crate::dat::rename_apply::read_journal(&path).unwrap();
                let mut reopened =
                    super::open_history_transaction_for_undo(&lib.journal(), &listed).unwrap();
                rollback_organisation_transaction(
                    &mut reopened,
                    &lib.journal(),
                    &no_cancel(),
                    &preview.source_root,
                )
                .map(|undo| undo.rollback.result)
            };
            let fired = std::rc::Rc::new(std::cell::Cell::new(false));
            let (fire, old) = (fired.clone(), folder.join(format!("Zelda.{failing}")));
            set_test_hook(Some(Box::new(move |event| {
                let first = !fire.get() && old.exists();
                fire.set(fire.get() || first);
                if matches!(event, DirSyncEvent::Before(_)) && (first || (lasting && fire.get())) {
                    return Err(std::io::Error::other("injected"));
                }
                Ok(())
            })));
            let result = undo();
            set_test_hook(None);
            assert!(fired.get(), "{case}: the failure was injected");
            assert!(
                !matches!(result, Ok(RollbackResult::FullyRolledBack)),
                "{case}: {result:?}"
            );
            for name in names {
                assert!(
                    folder.join(format!("Zelda (USA).{name}")).exists(),
                    "{case} {name}: {result:?}"
                );
                assert!(!folder.join(format!("Zelda.{name}")).exists(), "{case}");
            }
            assert_eq!(undo().unwrap(), RollbackResult::FullyRolledBack, "{case}");
            for name in names {
                assert!(folder.join(format!("Zelda.{name}")).exists(), "{case}");
            }
            assert_eq!(lib.id_at(&lib.game), Some(lib.id), "{case}");
        }
    }
}

#[test]
fn a_save_played_after_the_rename_goes_back_with_the_game_on_undo() {
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let folder = lib.root.join("nes");
    std::fs::write(folder.join("Zelda.srm"), b"before").unwrap();
    std::fs::write(folder.join("Zelda.state"), b"state").unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let renamed_game = folder.join("Zelda (USA).nes");
    // Played under the new name: RetroArch rewrote the save.
    let played = folder.join("Zelda (USA).srm");
    std::fs::remove_file(&played).unwrap();
    std::fs::write(&played, b"after playing, longer").unwrap();

    let mut reopened =
        super::open_history_transaction_for_undo(&lib.journal(), &outcome.transaction).unwrap();
    // History still offers Undo.
    assert_eq!(super::disc_sets_not_ready_to_undo(&reopened), None);
    // Owner 2026-12-22: RetroArch closed and the save only this game's, the
    // played save goes back with the game, as it is now.
    let undo = rollback_organisation_transaction(
        &mut reopened,
        &lib.journal(),
        &no_cancel(),
        &preview.source_root,
    )
    .unwrap();
    assert_eq!(undo.rollback.result, RollbackResult::FullyRolledBack);
    assert!(lib.game.exists() && !renamed_game.exists());
    assert_eq!(lib.id_at(&lib.game), Some(lib.id));
    assert_eq!(
        std::fs::read(folder.join("Zelda.srm")).unwrap(),
        b"after playing, longer"
    );
    assert_eq!(std::fs::read(folder.join("Zelda.state")).unwrap(), b"state");
    assert!(!played.exists());
}

#[test]
fn a_save_changed_after_the_preview_refuses_and_nothing_is_renamed() {
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let save = lib.root.join("nes").join("Zelda.srm");
    std::fs::write(&save, b"before").unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &none()).unwrap();
    // Played since: the save was rewritten (a new file, new identity).
    std::fs::remove_file(&save).unwrap();
    std::fs::write(&save, b"after, longer").unwrap();
    let result = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none());
    assert!(result.is_err(), "{result:?}");
    assert!(lib.game.exists());
    assert_eq!(std::fs::read(&save).unwrap(), b"after, longer");
    assert!(!lib.root.join("nes").join("Zelda (USA).nes").exists());
    assert!(!lib.root.join("nes").join("Zelda (USA).srm").exists());
}

#[test]
fn other_games_saves_do_not_block_and_a_late_save_refuses_the_apply() {
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let saves = lib.temp.path().join("ra-saves");
    std::fs::create_dir_all(&saves).unwrap();
    // Similar names that are not this game's saves.
    std::fs::write(saves.join("Zelda (USA).srm"), b"other").unwrap();
    std::fs::write(saves.join("Zelda II.state"), b"other").unwrap();
    std::fs::write(lib.root.join("nes").join("Zelda.txt"), b"notes").unwrap();
    let preview =
        preview_game_rename(&lib.db, &lib.game, "Zelda (USA) [!]", 1, &saves_in(&saves)).unwrap();
    // A save appears between preview and confirm: the apply refuses.
    std::fs::write(saves.join("Zelda.srm"), b"new save").unwrap();
    let error = apply_game_rename(
        &preview,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &saves_in(&saves),
    )
    .unwrap_err();
    assert!(error.contains("changed since the preview"), "{error}");
    assert!(lib.game.exists());
    assert_eq!(std::fs::read(saves.join("Zelda.srm")).unwrap(), b"new save");
}

#[test]
fn an_uncheckable_save_folder_refuses() {
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let locations = RetroArchSaveLocations {
        uncheckable: vec!["/somewhere (savefile_directory)".into()],
        ..Default::default()
    };
    let error = preview_game_rename(&lib.db, &lib.game, "New", 1, &locations).unwrap_err();
    assert!(error.contains("could not be checked"), "{error}");
}

#[test]
fn m3u8_and_parent_folder_playlists_are_refused() {
    let lib = Lib::new("Game (Disc 1).nes", Some("nes"));
    std::fs::write(
        lib.root.join("nes").join("Game.m3u8"),
        "Game (Disc 1).nes\n",
    )
    .unwrap();
    assert!(
        preview_game_rename(&lib.db, &lib.game, "Renamed", 1, &none())
            .unwrap_err()
            .contains("Game.m3u8")
    );

    // orbit.m3u in nes/ names disc1/game.nes.
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("games");
    let disc = root.join("nes").join("disc1");
    std::fs::create_dir_all(&disc).unwrap();
    let game = disc.join("game.nes");
    std::fs::write(&game, b"NES\x1a disc").unwrap();
    std::fs::write(root.join("nes").join("orbit.m3u"), "disc1/game.nes\n").unwrap();
    let mut db = crate::Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
    db.register_source_folders(std::slice::from_ref(&root))
        .unwrap();
    let folder = db.list_source_folders().unwrap()[0].id;
    let archive = crate::Archive::from_path_in_root(&game, &root).unwrap();
    let id = db
        .upsert_archive(folder, &root, &archive)
        .unwrap()
        .archive_id;
    db.set_manual_platform(id, "nes").unwrap();
    let error = preview_game_rename(&db, &game, "Renamed", 1, &none()).unwrap_err();
    assert!(error.contains("orbit.m3u"), "{error}");
    assert!(game.exists());
}

#[test]
fn a_rename_the_filesystem_refuses_is_reported_as_failed() {
    use std::os::unix::fs::PermissionsExt;
    let lib = Lib::new("Old.nes", Some("nes"));
    let preview = preview_game_rename(&lib.db, &lib.game, "New", 1, &none()).unwrap();
    let folder = lib.root.join("nes");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    let result = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none());
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    if nix_is_root() {
        return; // root ignores directory permissions
    }
    assert!(result.is_err(), "a refused rename must not report success");
    assert!(lib.game.exists());
    assert!(!folder.join("New.nes").exists());
    assert_eq!(lib.id_at(&lib.game), Some(lib.id));
}

fn nix_is_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find(|l| l.starts_with("Uid:"))
                .map(|l| l.split_whitespace().nth(1) == Some("0"))
        })
        .unwrap_or(false)
}

fn retroarch_home(
    cfg: &str,
) -> (
    tempfile::TempDir,
    crate::emulator_environment::retroarch::DiscoveryEnvironment,
) {
    let home = tempfile::tempdir().unwrap();
    let xdg = home.path().join("xdg");
    std::fs::create_dir_all(xdg.join("retroarch")).unwrap();
    std::fs::write(xdg.join("retroarch/retroarch.cfg"), cfg).unwrap();
    let environment = crate::emulator_environment::retroarch::DiscoveryEnvironment {
        home: Some(home.path().as_os_str().to_owned()),
        xdg_config_home: Some(xdg.into_os_string()),
        path: None,
        explicit_executables: Vec::new(),
        user_flatpak_root: PathBuf::from("/nonexistent"),
        system_flatpak_root: PathBuf::from("/nonexistent"),
        app_image_search_roots: Vec::new(),
        desktop_file_roots: Vec::new(),
    };
    (home, environment)
}

#[test]
fn discovered_save_settings_that_cannot_be_resolved_refuse() {
    // A real configured folder is searched.
    let (home, env) = retroarch_home("savefile_directory = \"~/saves\"\n");
    std::fs::create_dir_all(home.path().join("saves")).unwrap();
    let found = RetroArchSaveLocations::discover_in(&env);
    assert_eq!(found.directories, vec![home.path().join("saves")]);
    assert!(found.uncheckable.is_empty(), "{found:?}");

    // "default" means beside the game: nothing extra to search, no refusal.
    let (_home, env) =
        retroarch_home("savefile_directory = \"default\"\nsavestate_directory = \"\"\n");
    let found = RetroArchSaveLocations::discover_in(&env);
    assert!(
        found.directories.is_empty() && found.uncheckable.is_empty(),
        "{found:?}"
    );

    // A portable `:` alias or a relative value cannot be resolved: refuse.
    for value in [":/saves", "saves"] {
        let (_home, env) = retroarch_home(&format!("savefile_directory = \"{value}\"\n"));
        let found = RetroArchSaveLocations::discover_in(&env);
        assert!(!found.uncheckable.is_empty(), "{value}: {found:?}");
    }

    // Settings that are not valid text cannot be read fully: refuse.
    let (_home, env) = retroarch_home("");
    let cfg = PathBuf::from(env.xdg_config_home.clone().unwrap()).join("retroarch/retroarch.cfg");
    std::fs::write(&cfg, b"savefile_directory = \"\xff\xfe\"\n").unwrap();
    let found = RetroArchSaveLocations::discover_in(&env);
    assert!(!found.uncheckable.is_empty(), "{found:?}");
}

#[test]
fn saves_sorted_beside_the_game_and_any_file_in_a_save_folder_are_found() {
    // savefiles_in_content_dir + sort by core: <game folder>/<core>/<stem>.srm
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let sorted = lib.root.join("nes").join("Mesen");
    std::fs::create_dir_all(&sorted).unwrap();
    std::fs::write(sorted.join("Zelda.srm"), b"save").unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "Renamed", 1, &none()).unwrap();
    let planned: Vec<_> = preview
        .saves
        .iter()
        .map(|save| (save.source.clone(), save.destination.clone()))
        .collect();
    assert_eq!(
        planned,
        [(sorted.join("Zelda.srm"), sorted.join("Renamed.srm"))]
    );

    // A core-specific save name in a configured save folder.
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let saves = lib.temp.path().join("ra-saves");
    std::fs::create_dir_all(&saves).unwrap();
    std::fs::write(saves.join("Zelda.1.mcr"), b"card").unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "Renamed", 1, &saves_in(&saves)).unwrap();
    assert_eq!(preview.saves[0].destination, saves.join("Renamed.1.mcr"));

    // A linked by-core folder cannot be checked without following it.
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let saves = lib.temp.path().join("ra-saves");
    let elsewhere = lib.temp.path().join("elsewhere");
    std::fs::create_dir_all(&saves).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, saves.join("Mesen")).unwrap();
    let error =
        preview_game_rename(&lib.db, &lib.game, "Renamed", 1, &saves_in(&saves)).unwrap_err();
    assert!(error.contains("linked folder"), "{error}");
    assert!(lib.game.exists());
}

/// Before the game's rename the hook rewrites its save, so the save's own
/// identity re-check fails after the game was renamed: everything this run
/// renamed is put back.
fn rewrite_the_save(game: &Path) {
    std::fs::write(game.with_extension("srm"), b"changed while renaming").unwrap();
}

#[test]
fn a_save_that_fails_after_the_game_was_renamed_puts_the_game_back() {
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let save = lib.root.join("nes").join("Zelda.srm");
    std::fs::write(&save, b"battery").unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &none()).unwrap();
    crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(rewrite_the_save));
    let error =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap_err();
    crate::dat::rename_apply::executor::set_test_before_rename_hook(None);
    assert!(error.contains("did not complete"), "{error}");
    // The game is back under its old name with its library row; the save was
    // never renamed and nothing was overwritten or deleted.
    assert!(lib.game.exists());
    assert_eq!(lib.id_at(&lib.game), Some(lib.id));
    assert!(!lib.root.join("nes").join("Zelda (USA).nes").exists());
    assert_eq!(std::fs::read(&save).unwrap(), b"changed while renaming");
    assert!(!lib.root.join("nes").join("Zelda (USA).srm").exists());
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    assert_eq!(journals.len(), 1);
    assert_eq!(journals[0].applied_count(), 0, "{:?}", journals[0].state);
}

/// The process dies after the game was renamed and before its save was:
/// the first rename arms a second hook that panics, as a crash would.
fn arm_crash_before_the_save(_game: &Path) {
    crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(crash));
}
fn crash(_save: &Path) {
    panic!("simulated crash between the game and its save");
}

#[test]
fn a_crash_after_the_game_was_renamed_is_found_after_restart_and_undone() {
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let folder = lib.root.join("nes");
    let save = folder.join("Zelda.srm");
    std::fs::write(&save, b"battery").unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &none()).unwrap();
    crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(
        arm_crash_before_the_save,
    ));
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
    }));
    crate::dat::rename_apply::executor::set_test_before_rename_hook(None);
    assert!(crashed.is_err(), "the simulated crash happened");
    // The split state a crash leaves: game renamed, save not.
    let renamed = folder.join("Zelda (USA).nes");
    assert!(renamed.exists() && !lib.game.exists());
    assert!(save.exists() && !folder.join("Zelda (USA).srm").exists());

    // "Restart": only what is on disk. The durable journal names the
    // unfinished rename with every entry (game and save) Undo needs.
    let journal = lib.journal();
    let (mut interrupted, problems) =
        crate::dat::rename_apply::journal::find_recovery_transactions(&journal);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(interrupted.len(), 1);
    let mut found = interrupted.remove(0);
    assert_eq!(found.entries.len(), 2);
    assert_eq!(found.entries[0].source_path, lib.game);
    assert_eq!(found.entries[1].source_path, save);
    // History reconciles it from the filesystem (the game proved renamed).
    crate::dat::rename_apply::reconcile::reconcile_recovery(&mut found, &journal).unwrap();
    assert_eq!(found.applied_count(), 1);
    // The save's rename never ran: the game is renamed, the save is not.
    assert!(is_unfinished_rename(&found));

    // Renaming that game again is refused until it is undone.
    let db = crate::Database::open_existing(lib.temp.path().join("library.sqlite3")).unwrap();
    let again = preview_game_rename(&db, &renamed, "Zelda (Europe)", 2, &none()).unwrap();
    let error = apply_game_rename(&again, &db, &journal, &no_cancel(), &none()).unwrap_err();
    assert!(error.contains("did not finish"), "{error}");
    assert!(renamed.exists());

    // Undo, opened the way History opens it, puts everything back; nothing is
    // overwritten or deleted.
    assert!(super::is_organisation_transaction(&found));
    let mut reopened = super::open_history_transaction_for_undo(&journal, &found).unwrap();
    let undo = rollback_organisation_transaction(
        &mut reopened,
        &journal,
        &no_cancel(),
        &preview.source_root,
    )
    .unwrap();
    assert_eq!(undo.rollback.result, RollbackResult::FullyRolledBack);
    assert!(lib.game.exists() && !renamed.exists());
    assert_eq!(lib.id_at(&lib.game), Some(lib.id));
    assert_eq!(std::fs::read(&save).unwrap(), b"battery");
    assert!(!folder.join("Zelda (USA).srm").exists());
    // Settled: the game can be renamed again.
    let fresh = preview_game_rename(&db, &lib.game, "Zelda (USA)", 3, &none()).unwrap();
    apply_game_rename(&fresh, &db, &journal, &no_cancel(), &none()).unwrap();
    assert!(folder.join("Zelda (USA).srm").exists());
}

#[test]
fn history_proves_a_games_earlier_names_and_refuses_when_it_cannot() {
    let lib = Lib::new("Zelda (USA).nes", Some("nes"));
    let folder = lib.root.join("nes");
    let rename_to = |from: &std::path::Path, name: &str| {
        let preview = preview_game_rename(&lib.db, from, name, 1, &none()).unwrap();
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap()
    };
    // An older rename, then a newer one.
    let first = rename_to(&lib.game, "Zelda Classic (USA)");
    let classic = folder.join("Zelda Classic (USA).nes");
    rename_to(&classic, "Legend of Zelda (USA)");
    let legend = folder.join("Legend of Zelda (USA).nes");
    assert_eq!(
        super::game_rename::earlier_paths_from_history(&lib.journal(), &legend).unwrap(),
        vec![classic.clone(), lib.game.clone()]
    );
    // From the middle of the chain, only what came before it.
    assert_eq!(
        super::game_rename::earlier_paths_from_history(&lib.journal(), &classic).unwrap(),
        vec![lib.game.clone()]
    );
    // An undone rename proves nothing: undo the newer one through History.
    let (transactions, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let newer = transactions
        .iter()
        .find(|transaction| {
            transaction
                .entries
                .iter()
                .any(|entry| entry.destination_path == legend)
        })
        .unwrap();
    let mut reopened = super::open_history_transaction_for_undo(&lib.journal(), newer).unwrap();
    let undo =
        rollback_organisation_transaction(&mut reopened, &lib.journal(), &no_cancel(), &lib.root)
            .unwrap();
    assert_eq!(undo.rollback.result, RollbackResult::FullyRolledBack);
    assert!(
        super::game_rename::earlier_paths_from_history(&lib.journal(), &legend)
            .unwrap()
            .is_empty()
    );
    let _ = first;

    // Two History entries that both produced the same path: not settled.
    let other = tempfile::tempdir().unwrap();
    let journal = other.path().join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let (transactions, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let mut twin = transactions
        .into_iter()
        .find(|transaction| {
            transaction
                .entries
                .iter()
                .any(|entry| entry.destination_path == classic)
        })
        .unwrap();
    crate::dat::rename_apply::journal::write_journal(&journal, &twin).unwrap();
    twin.transaction_id = format!("{}-twin", twin.transaction_id);
    twin.entries[0].source_path = folder.join("Zelda Remix (USA).nes");
    crate::dat::rename_apply::journal::write_journal(&journal, &twin).unwrap();
    let error = super::game_rename::earlier_paths_from_history(&journal, &classic).unwrap_err();
    assert!(error.contains("more than one rename"), "{error}");
}

fn playlist(dir: &Path, name: &str, paths: &[&Path]) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let items: Vec<serde_json::Value> = paths
        .iter()
        .map(|path| serde_json::json!({"path": path.to_string_lossy(), "label": "Game"}))
        .collect();
    let file = dir.join(name);
    std::fs::write(
        &file,
        serde_json::to_string_pretty(&serde_json::json!({"version": "1.5", "items": items}))
            .unwrap(),
    )
    .unwrap();
    file
}

fn listed(file: &Path) -> Vec<String> {
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    value["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["path"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn retroarch_playlists_follow_a_rename_and_its_undo() {
    use super::playlist_follow::{applied_moves, undone_moves};
    use crate::retroarch_playlist_relink::relink_playlists_with;
    let lib = Lib::new("Old Name.nes", Some("nes"));
    // A scratch playlist folder, never the person's own.
    let dirs = vec![lib.temp.path().join("playlists")];
    let other = lib.root.join("nes").join("Other.nes");
    let file = playlist(&dirs[0], "Nintendo - NES.lpl", &[&lib.game, &other]);
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let wanted = preview.destination.clone();

    let forward = relink_playlists_with(&dirs, &applied_moves(&outcome.transaction), false);
    assert_eq!(forward.items, 1);
    assert_eq!(forward.rewritten.len(), 1);
    assert!(forward.rewritten[0].1.exists(), "a backup is kept");
    assert_eq!(
        listed(&file),
        vec![
            wanted.to_string_lossy().to_string(),
            other.to_string_lossy().to_string()
        ]
    );

    // Undo: only items at the new path of a file the Undo put back follow.
    let before = outcome.transaction.clone();
    let mut transaction = outcome.transaction;
    rollback_organisation_transaction(
        &mut transaction,
        &lib.journal(),
        &no_cancel(),
        &preview.source_root,
    )
    .unwrap();
    let back = undone_moves(&before, &transaction);
    assert_eq!(back.get(&wanted), Some(&lib.game));
    let reverse = relink_playlists_with(&dirs, &back, false);
    assert_eq!(reverse.items, 1);
    assert_eq!(
        listed(&file),
        vec![
            lib.game.to_string_lossy().to_string(),
            other.to_string_lossy().to_string()
        ],
        "the other game's entry is never touched"
    );
}

#[test]
fn an_undo_that_did_not_restore_the_file_points_nothing_back() {
    use super::playlist_follow::undone_moves;
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    // Nothing was undone: no entry is rolled back, so nothing points back.
    assert!(undone_moves(&outcome.transaction, &outcome.transaction).is_empty());
    // A rolled-back state whose file is not back at its old path is not
    // trusted either.
    let mut claimed = outcome.transaction.clone();
    for entry in &mut claimed.entries {
        entry.state = crate::dat::rename_apply::model::EntryState::RolledBack;
    }
    assert!(undone_moves(&outcome.transaction, &claimed).is_empty());
}

#[test]
fn nothing_is_written_while_retroarch_is_open() {
    use super::playlist_follow::{applied_moves, summary_line};
    use crate::retroarch_playlist_relink::relink_playlists_with;
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let dirs = vec![lib.temp.path().join("playlists")];
    let file = playlist(&dirs[0], "Nintendo - NES.lpl", &[&lib.game]);
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let report = relink_playlists_with(&dirs, &applied_moves(&outcome.transaction), true);
    assert!(report.retroarch_running);
    assert_eq!(listed(&file), vec![lib.game.to_string_lossy().to_string()]);
    assert!(summary_line(&report).unwrap().contains("RetroArch is open"));
}

#[test]
fn playlist_changes_are_recorded_for_history_and_never_touch_the_journal() {
    use super::playlist_follow::{
        FollowKind, applied_moves, follow_and_record, load_record, record_folder, undone_moves,
    };
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let dirs = vec![lib.temp.path().join("playlists")];
    let file = playlist(&dirs[0], "Nintendo - NES.lpl", &[&lib.game]);
    // A legacy playlist that names the game is reported, never rewritten.
    let legacy = dirs[0].join("Legacy.lpl");
    std::fs::write(&legacy, format!("{}\nGame\n", lib.game.display())).unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let id = outcome.transaction.transaction_id.clone();
    let journal_before: Vec<_> = std::fs::read_dir(lib.journal())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();

    let line = follow_and_record(
        &dirs,
        false,
        &lib.journal(),
        &[id.as_str()],
        FollowKind::Follow,
        &applied_moves(&outcome.transaction),
    )
    .unwrap();
    assert!(
        line.contains("1 RetroArch playlist entry updated"),
        "{line}"
    );
    assert!(
        line.contains("not updated"),
        "the legacy file is named: {line}"
    );

    let before = outcome.transaction.clone();
    let mut transaction = outcome.transaction;
    rollback_organisation_transaction(
        &mut transaction,
        &lib.journal(),
        &no_cancel(),
        &preview.source_root,
    )
    .unwrap();
    follow_and_record(
        &dirs,
        false,
        &lib.journal(),
        &[id.as_str()],
        FollowKind::Undo,
        &undone_moves(&before, &transaction),
    );
    assert_eq!(listed(&file), vec![lib.game.to_string_lossy().to_string()]);

    let record = load_record(&record_folder(&lib.journal()), &id)
        .unwrap()
        .expect("a History record");
    assert_eq!(record.history_id, id);
    let kinds: Vec<FollowKind> = record.events.iter().map(|event| event.kind).collect();
    assert_eq!(kinds, vec![FollowKind::Follow, FollowKind::Undo]);
    let follow = &record.events[0];
    assert_eq!(follow.items, 1);
    assert_eq!(follow.rewritten[0].0, file);
    assert!(
        follow.rewritten[0].1.exists(),
        "the backup it names is kept"
    );
    assert_eq!(follow.skipped[0].0, legacy);
    assert_eq!(
        follow.moves,
        vec![(lib.game.clone(), preview.destination.clone())]
    );
    assert_eq!(record.events[1].items, 1);
    assert_eq!(
        record.events[1].moves,
        vec![(preview.destination.clone(), lib.game.clone())]
    );
    // The record lives beside the journal folder, not in it.
    assert!(!record_folder(&lib.journal()).starts_with(lib.journal()));
    let journal_names: Vec<_> = std::fs::read_dir(lib.journal())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(
        journal_names
            .iter()
            .all(|name| !name.to_string_lossy().contains("playlist")),
        "nothing playlist-related is written into the journal folder: {journal_before:?} -> {journal_names:?}"
    );
}

fn add_game(lib: &mut Lib, file: &str) -> PathBuf {
    let path = lib.root.join("nes").join(file);
    std::fs::write(&path, b"NES\x1a synthetic rom two").unwrap();
    let folder = lib.db.list_source_folders().unwrap()[0].id;
    let archive = crate::Archive::from_path_in_root(&path, &lib.root).unwrap();
    let id = lib
        .db
        .upsert_archive(folder, &lib.root, &archive)
        .unwrap()
        .archive_id;
    lib.db.set_manual_platform(id, "nes").unwrap();
    path
}

/// Find-and-replace and templates rename games that have no verified
/// catalogue identity at all, with saves, titles and Undo as for one game.
#[test]
fn rename_by_rule_works_without_a_catalogue_identity_and_undoes() {
    use super::name_sources::{NameSource, RuleGame, preview_by_rule};
    let mut lib = Lib::new("game_one_FINAL.nes", Some("nes"));
    let second = add_game(&mut lib, "game_two_FINAL.nes");
    let games: Vec<RuleGame> = [lib.game.clone(), second.clone()]
        .into_iter()
        .map(|path| RuleGame {
            title: path.file_stem().unwrap().to_string_lossy().into_owned(),
            path,
            platform: "NES".into(),
        })
        .collect();
    let rule = NameSource::FindReplace {
        find: "_FINAL".into(),
        replace: "".into(),
        case_sensitive: false,
    };
    let rows = preview_by_rule(
        &lib.db,
        &games,
        &rule,
        &Default::default(),
        &Default::default(),
        1,
        &none(),
        false,
    );
    assert!(rows.iter().all(|row| row.preview.is_ok()), "{rows:?}");
    assert!(lib.game.exists(), "a preview changes nothing");
    let done = apply_by_rule_ok(&rows, &lib, &none(), false);
    assert!(done.iter().all(|(_, result)| result.is_ok()), "{done:?}");
    assert!(lib.root.join("nes").join("game_one.nes").exists());
    assert!(lib.root.join("nes").join("game_two.nes").exists());
    assert_eq!(titles_of(&lib).0, "game_one", "the title follows the file");

    // Two games that would get one name: the second is refused.
    let same = NameSource::Typed("Same".into());
    let games: Vec<RuleGame> = [
        lib.root.join("nes").join("game_one.nes"),
        lib.root.join("nes").join("game_two.nes"),
    ]
    .into_iter()
    .map(|path| RuleGame {
        title: "t".into(),
        path,
        platform: "NES".into(),
    })
    .collect();
    let rows = preview_by_rule(
        &lib.db,
        &games,
        &same,
        &Default::default(),
        &Default::default(),
        2,
        &none(),
        false,
    );
    assert!(rows[0].preview.is_ok());
    assert!(
        rows[1]
            .preview
            .as_ref()
            .unwrap_err()
            .contains("also be named")
    );
}

fn history_count(lib: &Lib) -> usize {
    crate::dat::rename_apply::journal::list_journals(&lib.journal())
        .0
        .len()
}

/// One find/replace over three games is ONE journalled transaction: exactly
/// one History entry, and one Undo puts all three names, titles and saves
/// back.
#[test]
fn rename_by_rule_is_one_history_entry_and_one_undo_restores_names_titles_and_saves() {
    use super::name_sources::{NameSource, RuleGame, preview_by_rule};
    let mut lib = Lib::new("a_FINAL.nes", Some("nes"));
    let b = add_game(&mut lib, "b_FINAL.nes");
    let c = add_game(&mut lib, "c_FINAL.nes");
    let saves_dir = lib.temp.path().join("saves");
    std::fs::create_dir_all(&saves_dir).unwrap();
    std::fs::write(saves_dir.join("b_FINAL.srm"), b"progress").unwrap();
    let locations = RetroArchSaveLocations {
        directories: vec![saves_dir.clone()],
        ..Default::default()
    };
    let games: Vec<RuleGame> = [lib.game.clone(), b.clone(), c.clone()]
        .into_iter()
        .map(|path| RuleGame {
            title: path.file_stem().unwrap().to_string_lossy().into_owned(),
            path,
            platform: "NES".into(),
        })
        .collect();
    let rule = NameSource::FindReplace {
        find: "_FINAL".into(),
        replace: "".into(),
        case_sensitive: true,
    };
    let rows = preview_by_rule(
        &lib.db,
        &games,
        &rule,
        &Default::default(),
        &Default::default(),
        1,
        &locations,
        false,
    );
    assert!(rows.iter().all(|row| row.preview.is_ok()), "{rows:?}");
    let done = apply_by_rule_ok(&rows, &lib, &locations, false);
    assert!(done.iter().all(|(_, r)| r.is_ok()), "{done:?}");
    assert_eq!(history_count(&lib), 1, "exactly one History entry");
    let dir = lib.root.join("nes");
    for name in ["a.nes", "b.nes", "c.nes"] {
        assert!(dir.join(name).exists(), "{name}");
    }
    assert!(saves_dir.join("b.srm").exists() && !saves_dir.join("b_FINAL.srm").exists());
    assert_eq!(titles_of(&lib).0, "a");

    let (mut journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let mut transaction = journals.remove(0);
    let undo = rollback_organisation_transaction(
        &mut transaction,
        &lib.journal(),
        &no_cancel(),
        &lib.root,
    )
    .unwrap();
    assert_eq!(undo.rollback.result, RollbackResult::FullyRolledBack);
    for name in ["a_FINAL.nes", "b_FINAL.nes", "c_FINAL.nes"] {
        assert!(dir.join(name).exists(), "{name} back");
    }
    assert_eq!(
        std::fs::read(saves_dir.join("b_FINAL.srm")).unwrap(),
        b"progress"
    );
    assert_eq!(titles_of(&lib).0, "a_FINAL");
}

/// "Keep the library title as it is" leaves the title alone, on rename and on
/// Undo; the default follows the file name.
#[test]
fn keep_the_library_title_leaves_it_alone_and_undo_restores_either_choice() {
    use super::name_sources::{NameSource, RuleGame, preview_by_rule};
    for keep in [false, true] {
        let lib = Lib::new("zelda_FINAL.nes", Some("nes"));
        let games = vec![RuleGame {
            path: lib.game.clone(),
            title: "zelda_FINAL".into(),
            platform: "NES".into(),
        }];
        let rule = NameSource::Typed("Zelda (USA)".into());
        let rows = preview_by_rule(
            &lib.db,
            &games,
            &rule,
            &Default::default(),
            &Default::default(),
            1,
            &none(),
            false,
        );
        let done = apply_by_rule_ok(&rows, &lib, &none(), keep);
        assert!(done[0].1.is_ok(), "{done:?}");
        let expected = if keep { "zelda_FINAL" } else { "Zelda (USA)" };
        assert_eq!(titles_of(&lib).0, expected, "keep={keep}");
        let (mut journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
        let mut transaction = journals.remove(0);
        rollback_organisation_transaction(
            &mut transaction,
            &lib.journal(),
            &no_cancel(),
            &lib.root,
        )
        .unwrap();
        assert_eq!(titles_of(&lib).0, "zelda_FINAL", "undo, keep={keep}");
    }
}

fn add_game_in_folder(lib: &mut Lib, folder: &str, file: &str) -> PathBuf {
    let dir = lib.root.join("nes").join(folder);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(file);
    std::fs::write(&path, b"NES\x1a synthetic rom in its own folder").unwrap();
    let source_folder = lib.db.list_source_folders().unwrap()[0].id;
    let archive = crate::Archive::from_path_in_root(&path, &lib.root).unwrap();
    let id = lib
        .db
        .upsert_archive(source_folder, &lib.root, &archive)
        .unwrap()
        .archive_id;
    lib.db.set_manual_platform(id, "nes").unwrap();
    path
}

/// A game that lives alone in its own folder is renamed together with that
/// folder, with its save, in one transaction; one Undo puts the folder, file,
/// title and save back.
#[test]
fn a_game_is_renamed_with_its_own_folder_and_one_undo_puts_everything_back() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let game = add_game_in_folder(&mut lib, "Old Game", "Old Game.nes");
    let saves_dir = lib.temp.path().join("saves");
    std::fs::create_dir_all(&saves_dir).unwrap();
    std::fs::write(saves_dir.join("Old Game.srm"), b"progress").unwrap();
    let locations = RetroArchSaveLocations {
        directories: vec![saves_dir.clone()],
        ..Default::default()
    };
    let preview = preview_game_folder_rename(&lib.db, &game, "New Game", 1, &locations).unwrap();
    assert_eq!(
        preview.folder.as_ref().unwrap().new_dir,
        lib.root.join("nes").join("New Game")
    );
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &locations).unwrap();
    let nes = lib.root.join("nes");
    assert!(nes.join("New Game").join("New Game.nes").exists());
    assert!(
        !nes.join("Old Game").exists(),
        "the empty old folder is gone"
    );
    assert!(saves_dir.join("New Game.srm").exists());
    assert_eq!(history_count(&lib), 1);
    assert!(
        lib.id_at(&nes.join("New Game").join("New Game.nes"))
            .is_some()
    );

    let mut transaction = outcome.transaction;
    let undo = rollback_organisation_transaction(
        &mut transaction,
        &lib.journal(),
        &no_cancel(),
        &lib.root,
    )
    .unwrap();
    assert_eq!(undo.rollback.result, RollbackResult::FullyRolledBack);
    assert!(game.exists(), "the file is back in its old folder");
    assert!(!nes.join("New Game").exists(), "the new folder is removed");
    assert_eq!(
        std::fs::read(saves_dir.join("Old Game.srm")).unwrap(),
        b"progress"
    );
    assert!(lib.id_at(&game).is_some());
}

/// A folder holding anything else (another game, a manual, a save) is not
/// renamed; the refusal names what is in it, and nothing changes.
#[test]
fn a_folder_that_holds_anything_else_is_not_renamed() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let game = add_game_in_folder(&mut lib, "Old Game", "Old Game.nes");
    std::fs::write(game.with_file_name("manual.pdf"), b"pdf").unwrap();
    let refused = preview_game_folder_rename(&lib.db, &game, "New Game", 1, &none()).unwrap_err();
    assert!(
        refused.contains("manual.pdf") && refused.contains("Nothing was changed"),
        "{refused}"
    );
    assert!(game.exists());
    // A game directly in the platform folder has no folder of its own.
    let refused =
        preview_game_folder_rename(&lib.db, &lib.game, "Another", 1, &none()).unwrap_err();
    assert!(
        refused.contains("no folder of its own") || refused.contains("also holds"),
        "{refused}"
    );
}

fn add_disc_file(lib: &mut Lib, name: &str, text: &str, platform: Option<&str>) -> PathBuf {
    let path = lib.root.join("nes").join(name);
    std::fs::write(&path, text).unwrap();
    let folder = lib.db.list_source_folders().unwrap()[0].id;
    // A loose sheet is catalogued only after strict disc inspection; these
    // synthetic files are stored as plain game images (as disc_set_tests do).
    let archive = crate::Archive::from_path_in_root(&path, &lib.root).unwrap_or_else(|| {
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        crate::Archive {
            path: path.clone(),
            kind: crate::ArchiveKind::DirectGameImage,
            identity: crate::ArchiveIdentity::from_path(&path, &lib.root, Some(&metadata)),
            health: crate::ArchiveHealth::Pending,
        }
    });
    let id = lib
        .db
        .upsert_archive(folder, &lib.root, &archive)
        .unwrap()
        .archive_id;
    if let Some(platform) = platform {
        lib.db.set_manual_platform(id, platform).unwrap();
    }
    path
}

/// A multi-disc set (playlist, two cue sheets, two tracks) renames by its top
/// sheet: the playlist is renamed with its saves in one transaction and one
/// Undo, and every disc and track keeps its name, so every reference in the
/// sheets still resolves. A disc the playlist names is refused in words.
#[test]
fn a_multi_disc_set_renames_by_its_top_sheet_and_a_referenced_disc_is_refused() {
    use super::disc_sets::{SheetKind, read_references};
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = add_disc_file(
        &mut lib,
        "Final.m3u",
        "Final (Disc 1).cue\nFinal (Disc 2).cue\n",
        Some("psx"),
    );
    let cue1 = add_disc_file(
        &mut lib,
        "Final (Disc 1).cue",
        "FILE \"Final (Disc 1).bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n",
        Some("psx"),
    );
    add_disc_file(
        &mut lib,
        "Final (Disc 2).cue",
        "FILE \"Final (Disc 2).bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n",
        Some("psx"),
    );
    for bin in ["Final (Disc 1).bin", "Final (Disc 2).bin"] {
        std::fs::write(lib.root.join("nes").join(bin), b"track data").unwrap();
    }
    let saves_dir = lib.temp.path().join("saves");
    std::fs::create_dir_all(&saves_dir).unwrap();
    std::fs::write(saves_dir.join("Final.srm"), b"progress").unwrap();
    let locations = RetroArchSaveLocations {
        directories: vec![saves_dir.clone()],
        ..Default::default()
    };
    // A disc the playlist names cannot be renamed on its own.
    let refused = preview_game_rename(&lib.db, &cue1, "Disc One", 1, &locations).unwrap_err();
    assert!(
        refused.contains("Final.m3u") && refused.contains("Nothing was changed"),
        "{refused}"
    );

    let preview = preview_game_rename(&lib.db, &m3u, "Final Fantasy", 1, &locations).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &locations).unwrap();
    let dir = lib.root.join("nes");
    let renamed = dir.join("Final Fantasy.m3u");
    assert!(renamed.exists() && !m3u.exists());
    assert!(saves_dir.join("Final Fantasy.srm").exists());
    assert_eq!(history_count(&lib), 1);
    for reference in read_references(&renamed, SheetKind::Playlist).unwrap() {
        assert!(dir.join(&reference).exists(), "{reference} still resolves");
    }
    let mut transaction = outcome.transaction;
    let undo = rollback_organisation_transaction(
        &mut transaction,
        &lib.journal(),
        &no_cancel(),
        &lib.root,
    )
    .unwrap();
    assert_eq!(undo.rollback.result, RollbackResult::FullyRolledBack);
    assert!(m3u.exists() && saves_dir.join("Final.srm").exists());
}

/// Rows of a rule applied the way the Rename page's button does: preview what
/// the person sees, approve exactly that, apply once.
fn apply_by_rule_ok(
    rows: &[super::name_sources::RuleRow],
    lib: &Lib,
    locations: &RetroArchSaveLocations,
    keep_title: bool,
) -> Vec<(PathBuf, Result<String, String>)> {
    use super::name_sources::{apply_by_rule, rule_previews};
    let previews = rule_previews(rows, keep_title);
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    let result = apply_by_rule(
        &previews,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        locations,
    );
    rows.iter()
        .map(|row| (row.source.clone(), result.clone()))
        .collect()
}

/// An approval is for exactly one preview, once, while it is fresh: a replay,
/// another preview's approval, or one made stale by a changed file is refused
/// and nothing is renamed. The surface is written into History.
#[test]
fn an_approval_binds_one_exact_fresh_preview_and_is_used_once() {
    let mut lib = Lib::new("a.nes", Some("nes"));
    let other = add_game(&mut lib, "b.nes");
    let preview_a = preview_game_rename(&lib.db, &lib.game, "A2", 1, &none()).unwrap();
    let preview_b = preview_game_rename(&lib.db, &other, "B2", 1, &none()).unwrap();
    // The approval for one preview cannot apply a different one.
    let approval_b = approve_preview(&[&preview_b], ApprovalSurface::RenamePageButton);
    let refused = super::game_rename::apply_game_rename(
        &preview_a,
        &approval_b,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
    )
    .unwrap_err();
    assert!(refused.contains("different preview"), "{refused}");
    assert!(lib.game.exists(), "nothing was renamed");
    // A file that changed after the approval is refused (stale), and the
    // approval is not used up by a mismatch.
    let approval_a = approve_preview(&[&preview_a], ApprovalSurface::AssistantConversation);
    std::fs::write(&lib.game, b"NES\x1a changed since the preview!!").unwrap();
    let stale = super::game_rename::apply_game_rename(
        &preview_a,
        &approval_a,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
    )
    .unwrap_err();
    assert!(!stale.is_empty() && lib.game.exists(), "{stale}");
    // A fresh preview and approval apply; the journal records who approved.
    let approval = approve_preview(&[&preview_b], ApprovalSurface::AssistantConversation);
    let outcome = super::game_rename::apply_game_rename(
        &preview_b,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
    )
    .unwrap();
    assert!(outcome.transaction.entries.iter().all(|entry| {
        entry
            .unknown
            .get(APPROVAL_SURFACE_KEY)
            .and_then(|v| v.as_str())
            == Some("assistant_chat")
    }));
    assert_eq!(approval.surface().plain(), "approved in Mr Wizzy's chat");
    // The same approval cannot be replayed.
    let replay = super::game_rename::apply_game_rename(
        &preview_b,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
    )
    .unwrap_err();
    assert!(replay.contains("already used"), "{replay}");
    // Nothing can be undone when History cannot be written: refused first.
    let third = add_game(&mut lib, "c.nes");
    let preview_c = preview_game_rename(&lib.db, &third, "C2", 1, &none()).unwrap();
    let blocked = lib.temp.path().join("not_a_folder");
    std::fs::write(&blocked, b"x").unwrap();
    let approval_c = approve_preview(&[&preview_c], ApprovalSurface::RenamePageButton);
    let refused = super::game_rename::apply_game_rename(
        &preview_c,
        &approval_c,
        &lib.db,
        &blocked,
        &no_cancel(),
        &none(),
    )
    .unwrap_err();
    assert!(refused.contains("History cannot be written"), "{refused}");
    assert!(third.exists());
}

/// A multi-disc set (playlist, two cue sheets, two tracks) as the library
/// holds it: returns the playlist's path.
fn multi_disc_set(lib: &mut Lib) -> PathBuf {
    let m3u = add_disc_file(
        lib,
        "Final.m3u",
        "#EXTM3U\nFinal (Disc 1).cue\nFinal (Disc 2).cue\n",
        Some("psx"),
    );
    for disc in [1, 2] {
        add_disc_file(
            lib,
            &format!("Final (Disc {disc}).cue"),
            &format!(
                "FILE \"Final (Disc {disc}).bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n"
            ),
            Some("psx"),
        );
        std::fs::write(
            lib.root
                .join("nes")
                .join(format!("Final (Disc {disc}).bin")),
            format!("track data {disc}"),
        )
        .unwrap();
    }
    m3u
}

fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read(entry.path()).unwrap(),
            )
        })
        .collect();
    files.sort();
    files
}

/// The whole set is renamed consistently (playlist, cues, tracks), every
/// sheet's text names the new files, the saves follow, and ONE Undo puts
/// every name and every sheet's bytes back exactly.
#[test]
fn a_multi_disc_set_is_renamed_whole_with_its_sheets_rewritten_and_one_undo_restores_every_byte() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let saves_dir = lib.temp.path().join("saves");
    std::fs::create_dir_all(&saves_dir).unwrap();
    std::fs::write(saves_dir.join("Final.srm"), b"progress").unwrap();
    std::fs::write(saves_dir.join("Final (Disc 2).srm"), b"disc two").unwrap();
    let locations = RetroArchSaveLocations {
        directories: vec![saves_dir.clone()],
        ..Default::default()
    };
    let dir = lib.root.join("nes");
    let before = snapshot(&dir);
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &locations).unwrap();
    assert_eq!(preview.disc_set.as_ref().unwrap().members.len(), 4);
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &locations).unwrap();
    for name in [
        "Final Fantasy.m3u",
        "Final Fantasy (Disc 1).cue",
        "Final Fantasy (Disc 2).cue",
        "Final Fantasy (Disc 1).bin",
        "Final Fantasy (Disc 2).bin",
    ] {
        assert!(dir.join(name).exists(), "{name}");
    }
    assert!(!dir.join("Final.m3u").exists() && !dir.join("Final (Disc 1).bin").exists());
    assert_eq!(
        std::fs::read_to_string(dir.join("Final Fantasy.m3u")).unwrap(),
        "#EXTM3U\nFinal Fantasy (Disc 1).cue\nFinal Fantasy (Disc 2).cue\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("Final Fantasy (Disc 2).cue")).unwrap(),
        "FILE \"Final Fantasy (Disc 2).bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n"
    );
    assert!(saves_dir.join("Final Fantasy.srm").exists());
    assert!(saves_dir.join("Final Fantasy (Disc 2).srm").exists());
    assert_eq!(
        history_count(&lib),
        1,
        "one History entry for the whole set"
    );
    assert!(lib.id_at(&dir.join("Final Fantasy.m3u")).is_some());

    let mut transaction = outcome.transaction;
    let undo = rollback_organisation_transaction(
        &mut transaction,
        &lib.journal(),
        &no_cancel(),
        &lib.root,
    )
    .unwrap();
    assert_eq!(
        undo.rollback.result,
        RollbackResult::FullyRolledBack,
        "{undo:?}"
    );
    assert_eq!(snapshot(&dir), before, "every name and every byte is back");
    assert_eq!(
        std::fs::read(saves_dir.join("Final.srm")).unwrap(),
        b"progress"
    );
    assert!(lib.id_at(&m3u).is_some());
}

/// A sheet changed after the preview is refused (nothing is renamed); a set
/// whose file does not carry the game's name, or that another sheet names,
/// is refused in words.
#[test]
fn a_changed_or_unmatched_set_is_refused_in_words() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let dir = lib.root.join("nes");
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &none()).unwrap();
    std::fs::write(
        &m3u,
        "#EXTM3U\nFinal (Disc 1).cue\nFinal (Disc 2).cue\n# edited\n",
    )
    .unwrap();
    let refused =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap_err();
    assert!(
        !refused.is_empty() && dir.join("Final (Disc 1).bin").exists(),
        "{refused}"
    );
    // A track that does not start with the game's name.
    std::fs::write(&m3u, "#EXTM3U\nFinal (Disc 1).cue\nBonus.cue\n").unwrap();
    std::fs::write(
        dir.join("Bonus.cue"),
        "FILE \"Final (Disc 1).bin\" BINARY\n",
    )
    .unwrap();
    let refused = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &none()).unwrap_err();
    assert!(
        refused.contains("Bonus.cue") && refused.contains("Nothing was changed"),
        "{refused}"
    );
}

/// If a sheet cannot be rewritten after the files were renamed, everything is
/// put back and the set is exactly as it was.
#[test]
fn a_failed_sheet_rewrite_puts_the_whole_set_back() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let dir = lib.root.join("nes");
    let before = snapshot(&dir);
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &none()).unwrap();
    // The rewrite goes through a temporary file; a directory in its place
    // makes the second step fail after every file was renamed.
    let new_cue = dir.join("Final Fantasy (Disc 1).cue");
    std::fs::create_dir(crate::dat::rename_apply::sheet_text::temporary_for(
        &new_cue,
    ))
    .unwrap();
    let failed =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap_err();
    assert!(failed.contains("everything was put back"), "{failed}");
    std::fs::remove_dir(crate::dat::rename_apply::sheet_text::temporary_for(
        &new_cue,
    ))
    .unwrap();
    assert_eq!(snapshot(&dir), before);
}

/// History's own Undo path (the journal re-opened from disk the way History
/// does, then the shared rollback) puts a renamed game folder back.
#[test]
fn history_undo_of_a_folder_rename_recreates_the_old_folder() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let game = add_game_in_folder(&mut lib, "Old Game", "Old Game.nes");
    let preview = preview_game_folder_rename(&lib.db, &game, "New Game", 1, &none()).unwrap();
    apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    assert!(!game.parent().unwrap().exists());
    // As History does: read the journal from disk, open it for Undo, roll back.
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let mut transaction =
        super::transaction::open_history_transaction_for_undo(&lib.journal(), &journals[0])
            .unwrap();
    let undo = rollback_organisation_transaction(
        &mut transaction,
        &lib.journal(),
        &no_cancel(),
        &lib.root,
    )
    .unwrap();
    assert_eq!(
        undo.rollback.result,
        RollbackResult::FullyRolledBack,
        "{undo:?}"
    );
    assert!(game.exists());
    assert!(!lib.root.join("nes").join("New Game").exists());
}

/// Games in two library folders are renamed together as ONE transaction with
/// ONE Undo, not refused.
#[test]
fn games_in_two_library_folders_apply_as_one_transaction_with_one_undo() {
    use super::name_sources::{NameSource, RuleGame, preview_by_rule};
    let mut lib = Lib::new("a_FINAL.nes", Some("nes"));
    let second_root = lib.temp.path().join("games2");
    std::fs::create_dir_all(second_root.join("nes")).unwrap();
    lib.db
        .register_source_folders(&[lib.root.clone(), second_root.clone()])
        .unwrap();
    let other = second_root.join("nes").join("b_FINAL.nes");
    std::fs::write(&other, b"NES\x1a synthetic rom two").unwrap();
    let folder = lib
        .db
        .list_source_folders()
        .unwrap()
        .into_iter()
        .find(|f| f.path == second_root)
        .unwrap()
        .id;
    let archive = crate::Archive::from_path_in_root(&other, &second_root).unwrap();
    let id = lib
        .db
        .upsert_archive(folder, &second_root, &archive)
        .unwrap()
        .archive_id;
    lib.db.set_manual_platform(id, "nes").unwrap();
    let games: Vec<RuleGame> = [lib.game.clone(), other.clone()]
        .into_iter()
        .map(|path| RuleGame {
            title: path.file_stem().unwrap().to_string_lossy().into_owned(),
            path,
            platform: "NES".into(),
        })
        .collect();
    let rule = NameSource::FindReplace {
        find: "_FINAL".into(),
        replace: "".into(),
        case_sensitive: true,
    };
    let rows = preview_by_rule(
        &lib.db,
        &games,
        &rule,
        &Default::default(),
        &Default::default(),
        1,
        &none(),
        false,
    );
    assert!(rows.iter().all(|row| row.preview.is_ok()), "{rows:?}");
    let done = apply_by_rule_ok(&rows, &lib, &none(), false);
    assert!(done.iter().all(|(_, r)| r.is_ok()), "{done:?}");
    assert_eq!(history_count(&lib), 1);
    assert!(lib.root.join("nes").join("a.nes").exists());
    assert!(second_root.join("nes").join("b.nes").exists());
    let (mut journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let mut transaction = journals.remove(0);
    let undo = rollback_organisation_transaction(
        &mut transaction,
        &lib.journal(),
        &no_cancel(),
        &lib.root,
    )
    .unwrap();
    assert_eq!(
        undo.rollback.result,
        RollbackResult::FullyRolledBack,
        "{undo:?}"
    );
    assert!(lib.game.exists() && other.exists());
}

/// The process dies in the middle of renaming a set (the playlist moved, the
/// rest not, no sheet rewritten): after a restart the existing recovery finds
/// the unfinished rename and its Undo puts every file back, byte for byte.
#[test]
fn an_interrupted_set_rename_is_recovered_and_undone_byte_for_byte() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let dir = lib.root.join("nes");
    let before = snapshot(&dir);
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &none()).unwrap();
    crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(
        arm_crash_before_the_save,
    ));
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
    }));
    crate::dat::rename_apply::executor::set_test_before_rename_hook(None);
    assert!(crashed.is_err(), "the simulated crash happened");
    assert_ne!(snapshot(&dir), before, "the set is left split");

    let journal = lib.journal();
    let (mut interrupted, problems) =
        crate::dat::rename_apply::journal::find_recovery_transactions(&journal);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(interrupted.len(), 1);
    let mut found = interrupted.remove(0);
    crate::dat::rename_apply::reconcile::reconcile_recovery(&mut found, &journal).unwrap();
    assert!(super::is_organisation_transaction(&found));
    let mut reopened = super::open_history_transaction_for_undo(&journal, &found).unwrap();
    let undo = rollback_organisation_transaction(
        &mut reopened,
        &journal,
        &no_cancel(),
        &preview.source_root,
    )
    .unwrap();
    assert_eq!(
        undo.rollback.result,
        RollbackResult::FullyRolledBack,
        "{undo:?}"
    );
    assert_eq!(snapshot(&dir), before);
}

/// The crash window between a sheet's rewrite and the journal update: the
/// journal still holds the sheets' identities from before the rewrite. Undo
/// still recovers the set, byte for byte, because a sheet holding exactly the
/// recorded original or rewritten text is the recorded sheet.
#[test]
fn a_crash_between_the_sheet_rewrite_and_the_journal_update_is_still_undone() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let dir = lib.root.join("nes");
    let before = snapshot(&dir);
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    // The state a crash leaves: sheets rewritten on disk, journal identities
    // still those of the files before the rewrite.
    let mut stale = outcome.transaction;
    for entry in &mut stale.entries {
        if entry
            .unknown
            .contains_key(crate::dat::rename_apply::sheet_text::SHEET_REWRITE_KEY)
        {
            entry.identity.ino += 1;
            entry.identity.freshness = None;
        }
    }
    crate::dat::rename_apply::journal::write_journal(&lib.journal(), &stale).unwrap();
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let mut reopened =
        super::open_history_transaction_for_undo(&lib.journal(), &journals[0]).unwrap();
    let undo =
        rollback_organisation_transaction(&mut reopened, &lib.journal(), &no_cancel(), &lib.root)
            .unwrap();
    assert_eq!(
        undo.rollback.result,
        RollbackResult::FullyRolledBack,
        "{undo:?}"
    );
    assert_eq!(snapshot(&dir), before);
}

/// Runs a set rename that "crashes" once `after` sheets were rewritten (the
/// journal, written before any rename or rewrite, holds each sheet's original
/// bytes and hashes). Returns the library and the set's original snapshot.
fn set_crashed_after(after: usize) -> (Lib, PathBuf, Vec<(String, Vec<u8>)>) {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let dir = lib.root.join("nes");
    let before = snapshot(&dir);
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &none()).unwrap();
    super::game_rename::CRASH_AFTER_SHEETS.with(|c| c.set(Some(after)));
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
    }));
    super::game_rename::CRASH_AFTER_SHEETS.with(|c| c.set(None));
    assert!(crashed.is_err(), "the simulated crash happened");
    (lib, dir, before)
}

fn journal_after_restart(lib: &Lib) -> crate::dat::rename_apply::RenameTransaction {
    let (journals, problems) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(journals.len(), 1);
    journals.into_iter().next().unwrap()
}

/// Crash after the journal (with every sheet's original bytes and hashes) was
/// written and before any sheet was rewritten, and crash after the first
/// sheet was rewritten and before the journal knew: Undo from the journal
/// alone returns the set byte for byte, with no partial change left.
#[test]
fn a_crash_at_every_point_of_the_sheet_rewrites_undoes_to_the_original_bytes() {
    for after in [0, 1, 2] {
        let (lib, dir, before) = set_crashed_after(after);
        let found = journal_after_restart(&lib);
        let mut reopened =
            super::open_history_transaction_for_undo(&lib.journal(), &found).unwrap();
        let undo = rollback_organisation_transaction(
            &mut reopened,
            &lib.journal(),
            &no_cancel(),
            &lib.root,
        )
        .unwrap();
        assert_eq!(
            undo.rollback.result,
            RollbackResult::FullyRolledBack,
            "after {after}: {undo:?}"
        );
        assert_eq!(snapshot(&dir), before, "after {after}");
    }
}

/// The same crash points, completed forward: every sheet ends with the new
/// text, exactly as an uninterrupted rename leaves the set, and Undo of the
/// completed set is still byte-identical.
#[test]
fn a_crash_during_the_sheet_rewrites_can_be_completed_forward_consistently() {
    let mut clean = Lib::new("other.nes", Some("nes"));
    let clean_m3u = multi_disc_set(&mut clean);
    let clean_preview =
        preview_disc_set_rename(&clean.db, &clean_m3u, "Final Fantasy", 1, &none()).unwrap();
    apply_game_rename(
        &clean_preview,
        &clean.db,
        &clean.journal(),
        &no_cancel(),
        &none(),
    )
    .unwrap();
    let expected = snapshot(&clean.root.join("nes"));
    for after in [0, 1, 2] {
        let (lib, dir, before) = set_crashed_after(after);
        let mut found = journal_after_restart(&lib);
        super::game_rename::finish_sheet_rewrites(&mut found, &lib.journal(), &lib.db).unwrap();
        assert_eq!(snapshot(&dir), expected, "forward after {after}");
        let mut reopened =
            super::open_history_transaction_for_undo(&lib.journal(), &found).unwrap();
        let undo = rollback_organisation_transaction(
            &mut reopened,
            &lib.journal(),
            &no_cancel(),
            &lib.root,
        )
        .unwrap();
        assert_eq!(
            undo.rollback.result,
            RollbackResult::FullyRolledBack,
            "{undo:?}"
        );
        assert_eq!(snapshot(&dir), before, "undo after forward {after}");
    }
}

/// A crash between the renames and the sheet rewrite leaves an Applied
/// record whose sheets still name the old files: it counts as unfinished,
/// renaming the set again is refused in words, and History's Undo recovers.
#[test]
fn a_set_renamed_but_not_yet_rewritten_is_flagged_unfinished_and_a_second_rename_is_refused() {
    let (lib, dir, before) = set_crashed_after(0);
    let found = journal_after_restart(&lib);
    assert!(is_unfinished_rename(&found), "flagged as unfinished");
    // The playlist still names the old files: a second rename of the set is
    // refused in words (at the preview), and the earlier record is unfinished.
    let refused = preview_disc_set_rename(
        &lib.db,
        &dir.join("Final Fantasy.m3u"),
        "Final Fantasy 2",
        2,
        &none(),
    )
    .unwrap_err();
    assert!(refused.contains("Nothing was changed"), "{refused}");
    let mut reopened = super::open_history_transaction_for_undo(&lib.journal(), &found).unwrap();
    let undo =
        rollback_organisation_transaction(&mut reopened, &lib.journal(), &no_cancel(), &lib.root)
            .unwrap();
    assert_eq!(
        undo.rollback.result,
        RollbackResult::FullyRolledBack,
        "{undo:?}"
    );
    assert_eq!(snapshot(&dir), before);
    assert!(!is_unfinished_rename(&journal_after_restart(&lib)));
}

/// An Undo that refuses after the game's old folder was due to be put back
/// leaves no recreated folder behind and the entry still Applied.
#[test]
fn a_refused_undo_leaves_no_recreated_folder_behind() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let game = add_game_in_folder(&mut lib, "Old Game", "Old Game.nes");
    let preview = preview_game_folder_rename(&lib.db, &game, "New Game", 1, &none()).unwrap();
    apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let old_dir = game.parent().unwrap().to_path_buf();
    let moved = lib.root.join("nes").join("New Game").join("New Game.nes");
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let mut reopened =
        super::open_history_transaction_for_undo(&lib.journal(), &journals[0]).unwrap();
    // Just before the reverse rename the game file vanishes: the rename fails
    // after the old folder was recreated.
    let away = moved.clone();
    crate::dat::rename_apply::rollback::BEFORE_REVERSE_RENAME.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            let _ = std::fs::rename(&away, away.with_extension("gone"));
        }));
    });
    let undo =
        rollback_organisation_transaction(&mut reopened, &lib.journal(), &no_cancel(), &lib.root);
    assert!(
        !matches!(&undo, Ok(done) if done.rollback.result == RollbackResult::FullyRolledBack),
        "{undo:?}"
    );
    assert!(
        !old_dir.exists(),
        "no empty recreated folder is left behind"
    );
}

/// A new name that is already another file in the folder is refused in words,
/// and nothing changes.
#[test]
fn a_new_name_that_an_existing_file_already_has_is_refused() {
    let mut lib = Lib::new("one.nes", Some("nes"));
    let other = add_game(&mut lib, "two.nes");
    let refused = preview_game_rename(&lib.db, &lib.game, "two", 1, &none()).unwrap_err();
    assert!(refused.contains("Nothing was changed"), "{refused}");
    assert!(lib.game.exists() && other.exists());
}

/// A batch scoping a playlist AND its own member cue is refused for the
/// pair: the cue would be renamed twice (once with the set, once alone).
#[test]
fn a_batch_scoping_a_playlist_and_its_own_member_cue_is_refused() {
    use super::name_sources::{NameSource, RuleGame, preview_by_rule};
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let cue = lib.root.join("nes").join("Final (Disc 1).cue");
    let games: Vec<RuleGame> = [m3u, cue]
        .into_iter()
        .map(|path| RuleGame {
            title: "t".into(),
            path,
            platform: "PSX".into(),
        })
        .collect();
    let rows = preview_by_rule(
        &lib.db,
        &games,
        &NameSource::FindReplace {
            find: "Final".into(),
            replace: "Fantasy".into(),
            case_sensitive: true,
        },
        &Default::default(),
        &Default::default(),
        1,
        &none(),
        false,
    );
    let ok = rows.iter().filter(|row| row.preview.is_ok()).count();
    assert!(
        ok <= 1,
        "the set and its own cue are not both renamed: {rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.preview.is_err()),
        "one of the pair is refused in words"
    );
}

/// A big rule preview is streamed in bounded chunks and nothing is capped.
#[test]
fn a_preview_is_streamed_in_bounded_chunks_without_a_cap() {
    use super::name_sources::{NameSource, PREVIEW_CHUNK, RuleGame, preview_by_rule_streaming};
    let lib = Lib::new("a.nes", Some("nes"));
    let games: Vec<RuleGame> = (0..2 * PREVIEW_CHUNK + 5)
        .map(|n| RuleGame {
            path: lib.root.join("nes").join(format!("g{n}.nes")),
            title: format!("g{n}"),
            platform: "NES".into(),
        })
        .collect();
    let mut sizes = Vec::new();
    preview_by_rule_streaming(
        &lib.db,
        &games,
        &NameSource::Cleanup,
        &Default::default(),
        &Default::default(),
        1,
        &none(),
        false,
        None,
        &mut |chunk| sizes.push(chunk.len()),
    );
    assert_eq!(sizes, vec![PREVIEW_CHUNK, PREVIEW_CHUNK, 5]);
}

/// Undo says in words that the old folder was put back.
#[test]
fn undo_says_when_the_old_folder_was_put_back() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let game = add_game_in_folder(&mut lib, "Old Game", "Old Game.nes");
    let preview = preview_game_folder_rename(&lib.db, &game, "New Game", 1, &none()).unwrap();
    fn tree(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            out.push(path.to_string_lossy().into_owned());
            if path.is_dir() {
                out.extend(tree(&path));
            }
        }
        out.sort();
        out
    }
    let before = tree(&lib.root);
    let applied =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    assert!(
        preview.folder.as_ref().is_some_and(|f| f.new_dir.is_dir()),
        "the renamed folder exists after Apply"
    );
    let new_dir = preview.folder.as_ref().unwrap().new_dir.clone();
    let message = super::game_rename::undo_rename_by_id(
        &lib.journal(),
        &applied.transaction.transaction_id,
        &no_cancel(),
    )
    .unwrap();
    assert!(message.contains("old folder was put back"), "{message}");
    assert!(
        message.contains("folder it left empty was removed"),
        "{message}"
    );
    assert!(game.exists());
    assert!(
        !new_dir.exists(),
        "Undo removes the empty folder it created"
    );
    let journal = lib.journal();
    let after: Vec<String> = tree(&lib.root)
        .into_iter()
        .filter(|path| !Path::new(path).starts_with(&journal))
        .collect();
    let before: Vec<String> = before
        .into_iter()
        .filter(|path| !Path::new(path).starts_with(&journal))
        .collect();
    assert_eq!(after, before, "the library tree is identical after Undo");
}

/// Three games applied as three steps of one bulk rename (batch size 1).
fn three_step_bulk(lib: &mut Lib) -> Vec<(String, Vec<u8>)> {
    use super::game_rename::RenameGroup;
    use super::name_sources::{
        NameSource, RuleGame, apply_by_rule_in_group, preview_by_rule, rule_previews,
    };
    let second = add_game(lib, "two_X.nes");
    let third = add_game(lib, "three_X.nes");
    let before = snapshot(&lib.root.join("nes"));
    let games: Vec<RuleGame> = [lib.game.clone(), second, third]
        .into_iter()
        .map(|path| RuleGame {
            title: "t".into(),
            path,
            platform: "NES".into(),
        })
        .collect();
    let rows = preview_by_rule(
        &lib.db,
        &games,
        &NameSource::FindReplace {
            find: "_X".into(),
            replace: "".into(),
            case_sensitive: true,
        },
        &Default::default(),
        &Default::default(),
        1,
        &none(),
        false,
    );
    let previews = rule_previews(&rows, false);
    assert_eq!(previews.len(), 3);
    for (step, batch) in previews.chunks(1).enumerate() {
        let refs: Vec<&GameRenamePreview> = batch.iter().collect();
        let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
        let group = RenameGroup {
            id: "bulk-test".into(),
            step: step + 1,
            of: 3,
            games: 3,
            parent: None,
        };
        apply_by_rule_in_group(
            batch,
            &approval,
            &lib.db,
            &lib.journal(),
            &no_cancel(),
            &none(),
            Some(&group),
        )
        .unwrap();
    }
    before
}

/// A bulk rename split into three steps is undone by ONE History Undo on any
/// step of a reopened journal, last step first, byte for byte.
#[test]
fn one_history_undo_restores_every_step_of_a_bulk_rename_after_a_restart() {
    let mut lib = Lib::new("one_X.nes", Some("nes"));
    let before = three_step_bulk(&mut lib);
    assert_ne!(snapshot(&lib.root.join("nes")), before);
    // Restart: only the journal folder on disk is left. Undo from the FIRST step.
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    assert_eq!(journals.len(), 3, "one journal per step");
    let first = journals
        .iter()
        .find(|j| super::game_rename::rename_group_of(j).is_some_and(|g| g.step == 1))
        .unwrap();
    let message =
        super::game_rename::undo_rename_group(&lib.journal(), &first.transaction_id, &no_cancel())
            .unwrap();
    assert!(
        message.contains("Undone: all 3 parts of this rename are back as they were."),
        "{message}"
    );
    assert_eq!(snapshot(&lib.root.join("nes")), before);
}

/// A step that cannot be undone does not hold back the others, and the Undo
/// says which step it was and how much is back.
#[test]
fn a_group_undo_carries_on_past_a_step_that_cannot_be_undone_and_says_so() {
    let mut lib = Lib::new("one_X.nes", Some("nes"));
    let _ = three_step_bulk(&mut lib);
    let dir = lib.root.join("nes");
    // Step 2's renamed file is changed by someone after the rename.
    std::fs::write(dir.join("two.nes"), b"someone edited this").unwrap();
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let last = journals
        .iter()
        .find(|j| super::game_rename::rename_group_of(j).is_some_and(|g| g.step == 3))
        .unwrap();
    let refused =
        super::game_rename::undo_rename_group(&lib.journal(), &last.transaction_id, &no_cancel())
            .unwrap_err();
    assert!(refused.contains("Step 2 of 3: "), "{refused}");
    // The summary and the next step come first; the step-by-step account
    // stays after the "Technical details" mark.
    let (summary, _details) = refused
        .split_once(" Technical details: ")
        .expect("the long account is folded away");
    assert!(!summary.contains("Step 2 of 3"), "{summary}");
    assert!(summary.contains("Press Undo again"), "{summary}");
    assert!(refused.contains("Partly undone: 2 of 3 games"), "{refused}");
    assert!(
        refused.contains("1 game still has its new name"),
        "{refused}"
    );
    assert!(dir.join("three_X.nes").exists(), "the later step is back");
    assert!(dir.join("one_X.nes").exists(), "the earlier step is back");
    assert!(
        dir.join("two.nes").exists(),
        "the refused step is untouched"
    );
}

/// A refused step is retryable: once the cause is put right a second Undo
/// restores the rest and does not repeat the steps already undone.
#[test]
fn a_group_undo_retry_skips_what_was_already_undone() {
    let mut lib = Lib::new("one_X.nes", Some("nes"));
    let before = three_step_bulk(&mut lib);
    let dir = lib.root.join("nes");
    // Something now sits where step 2's game has to go back to.
    let blocker = dir.join("two_X.nes");
    std::fs::write(&blocker, b"in the way").unwrap();
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let last = journals
        .iter()
        .find(|j| super::game_rename::rename_group_of(j).is_some_and(|g| g.step == 3))
        .unwrap()
        .transaction_id
        .clone();
    assert!(super::game_rename::undo_rename_group(&lib.journal(), &last, &no_cancel()).is_err());
    // Put the file right, then retry from the same row (the newest step,
    // already undone: it is skipped, not undone twice).
    std::fs::remove_file(&blocker).unwrap();
    let message =
        super::game_rename::undo_rename_group(&lib.journal(), &last, &no_cancel()).unwrap();
    assert!(message.contains("parts of this rename"), "{message}");
    assert_eq!(snapshot(&dir), before);
}

/// A middle step left mid-rename by a crash does not stop the finished
/// steps either side of it going back.
#[test]
fn a_group_undo_puts_finished_steps_back_around_a_crashed_one() {
    use crate::dat::rename_apply::model::{EntryState, TransactionState};
    let mut lib = Lib::new("one_X.nes", Some("nes"));
    let _ = three_step_bulk(&mut lib);
    let dir = lib.root.join("nes");
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let step = |n| {
        journals
            .iter()
            .find(|j| super::game_rename::rename_group_of(j).is_some_and(|g| g.step == n))
            .unwrap()
            .clone()
    };
    let mut crashed = step(2);
    crashed.state = TransactionState::Applying;
    crashed.entries[0].state = EntryState::Applying;
    crate::dat::rename_apply::journal::write_journal(&lib.journal(), &crashed).unwrap();
    let result = super::game_rename::undo_rename_group(
        &lib.journal(),
        &step(3).transaction_id,
        &no_cancel(),
    );
    assert!(dir.join("one_X.nes").exists(), "{result:?}");
    assert!(dir.join("three_X.nes").exists(), "{result:?}");
}

/// A bulk rename cancelled after its first batch (of three) leaves that
/// batch grouped and undoable after a restart, with one Undo.
#[test]
fn a_cancelled_bulk_rename_keeps_its_applied_batches_undoable_after_restart() {
    use super::game_rename::RenameGroup;
    use super::name_sources::{
        NameSource, RuleGame, apply_by_rule_in_group, preview_by_rule, rule_previews,
    };
    let mut lib = Lib::new("one_X.nes", Some("nes"));
    let second = add_game(&mut lib, "two_X.nes");
    let third = add_game(&mut lib, "three_X.nes");
    let dir = lib.root.join("nes");
    let before = snapshot(&dir);
    let games: Vec<RuleGame> = [lib.game.clone(), second, third]
        .into_iter()
        .map(|path| RuleGame {
            title: "t".into(),
            path,
            platform: "NES".into(),
        })
        .collect();
    let rows = preview_by_rule(
        &lib.db,
        &games,
        &NameSource::FindReplace {
            find: "_X".into(),
            replace: "".into(),
            case_sensitive: true,
        },
        &Default::default(),
        &Default::default(),
        1,
        &none(),
        false,
    );
    let previews = rule_previews(&rows, false);
    // Only batch 1 of 3 ran before the cancel.
    let refs: Vec<&GameRenamePreview> = previews[..1].iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    let group = RenameGroup {
        id: "bulk-cancelled".into(),
        step: 1,
        of: 3,
        games: 3,
        parent: None,
    };
    apply_by_rule_in_group(
        &previews[..1],
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
        Some(&group),
    )
    .unwrap();
    assert_ne!(snapshot(&dir), before);
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    assert_eq!(journals.len(), 1);
    let message = super::game_rename::undo_rename_group(
        &lib.journal(),
        &journals[0].transaction_id,
        &no_cancel(),
    )
    .unwrap();
    assert!(message.contains("stopped before"), "{message}");
    assert_eq!(snapshot(&dir), before);
}

/// A playlist that names disc IMAGES (.chd) directly: the saves of every
/// referenced disc follow the rename, and Undo returns them.
#[test]
fn saves_of_disc_images_named_by_a_playlist_follow_the_set_and_undo_returns_them() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = add_disc_file(
        &mut lib,
        "Final.m3u",
        "#EXTM3U\nFinal (Disc 1).chd\nFinal (Disc 2).chd\n",
        Some("psx"),
    );
    for disc in [1, 2] {
        add_disc_file(
            &mut lib,
            &format!("Final (Disc {disc}).chd"),
            &format!("chd bytes {disc}"),
            Some("psx"),
        );
    }
    let dir = lib.root.join("nes");
    for disc in [1, 2] {
        std::fs::write(
            dir.join(format!("Final (Disc {disc}).srm")),
            format!("save {disc}"),
        )
        .unwrap();
    }
    let before = snapshot(&dir);
    let locations = saves_in(&dir);
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &locations).unwrap();
    assert!(
        preview.saves.len() >= 2,
        "both discs' saves are in the preview"
    );
    let applied =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &locations).unwrap();
    for disc in [1, 2] {
        assert!(!dir.join(format!("Final (Disc {disc}).srm")).exists());
        assert_eq!(
            std::fs::read(dir.join(format!("Final Fantasy (Disc {disc}).srm"))).unwrap(),
            format!("save {disc}").into_bytes(),
            "the disc {disc} save followed its image"
        );
    }
    super::game_rename::undo_rename_by_id(
        &lib.journal(),
        &applied.transaction.transaction_id,
        &no_cancel(),
    )
    .unwrap();
    assert_eq!(snapshot(&dir), before);
}

/// A crash after the Undo put a sheet's ORIGINAL text back and before the
/// journal knew: recovery sees the sheet as consistent, and Undo completes.
#[test]
fn a_sheet_restored_before_the_journal_update_is_recovered_and_undone() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let dir = lib.root.join("nes");
    let before = snapshot(&dir);
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &none()).unwrap();
    apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    // The crashed state: sheets already hold their original text again, the
    // journal still says RollingBack.
    let mut found = journal_after_restart(&lib);
    for entry in &mut found.entries {
        if let Some(recorded) = entry
            .unknown
            .get(crate::dat::rename_apply::sheet_text::SHEET_REWRITE_KEY)
            .cloned()
        {
            crate::dat::rename_apply::sheet_text::restore_original(
                &entry.destination_path,
                &recorded,
            )
            .unwrap();
        }
        entry.state = crate::dat::rename_apply::model::EntryState::RollingBack;
    }
    found.state = crate::dat::rename_apply::model::TransactionState::RollingBack;
    crate::dat::rename_apply::journal::write_journal(&lib.journal(), &found).unwrap();
    // Restart: recovery reads the journal from disk.
    let mut reopened = journal_after_restart(&lib);
    let issues =
        crate::dat::rename_apply::reconcile::reconcile_recovery(&mut reopened, &lib.journal())
            .unwrap();
    assert!(
        issues.iter().all(|issue| issue.kind
            == crate::dat::rename_apply::reconcile::RecoveryIssueKind::RenameConfirmed),
        "{issues:?}"
    );
    // The preview does not hold what this Undo finishes.
    let outlook = super::game_rename::undo_save_outlook(&reopened).unwrap();
    assert_eq!((outlook.games.len(), outlook.held.len()), (1, 0));
    super::game_rename::undo_rename_by_id(&lib.journal(), &reopened.transaction_id, &no_cancel())
        .unwrap();
    assert_eq!(snapshot(&dir), before);
}

/// A playlist added after the preview that names a member of the set is
/// caught at Apply, in words, and nothing changes.
#[test]
fn a_playlist_added_after_the_preview_that_names_a_member_refuses_the_apply() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let dir = lib.root.join("nes");
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &none()).unwrap();
    std::fs::write(dir.join("Favourites.m3u"), "Final (Disc 2).cue\n").unwrap();
    let before = snapshot(&dir);
    let refused =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap_err();
    assert!(refused.contains("Favourites.m3u"), "{refused}");
    assert!(refused.contains("Nothing was changed"), "{refused}");
    assert_eq!(snapshot(&dir), before);
}

/// A playlist-led set whose playlist the scan never registered (a scan lists
/// only the discs): selecting EVERY disc renames the whole set by its
/// playlist, with one Undo; selecting only one disc is still refused in words.
#[test]
fn selecting_every_disc_of_a_playlist_led_set_renames_the_set_and_one_disc_is_refused() {
    use super::name_sources::{
        NameSource, RuleGame, apply_by_rule, preview_by_rule, rule_previews,
    };
    let mut lib = Lib::new("other.nes", Some("nes"));
    // The library holds only the two cue discs; the playlist is not registered.
    let m3u = lib.root.join("nes").join("Final.m3u");
    std::fs::write(&m3u, "#EXTM3U\nFinal (Disc 1).cue\nFinal (Disc 2).cue\n").unwrap();
    for disc in [1, 2] {
        add_disc_file(
            &mut lib,
            &format!("Final (Disc {disc}).cue"),
            &format!(
                "FILE \"Final (Disc {disc}).bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n"
            ),
            Some("psx"),
        );
        std::fs::write(
            lib.root
                .join("nes")
                .join(format!("Final (Disc {disc}).bin")),
            format!("track data {disc}"),
        )
        .unwrap();
    }
    let before = snapshot(&lib.root.join("nes"));
    let discs: Vec<RuleGame> = [1, 2]
        .iter()
        .map(|n| RuleGame {
            path: lib.root.join("nes").join(format!("Final (Disc {n}).cue")),
            title: "Final".into(),
            platform: "PlayStation".into(),
        })
        .collect();
    let rule = NameSource::FindReplace {
        find: "Final".into(),
        replace: "Done".into(),
        case_sensitive: true,
    };
    let preview = |games: &[RuleGame]| {
        preview_by_rule(
            &lib.db,
            games,
            &rule,
            &Default::default(),
            &Default::default(),
            1,
            &none(),
            false,
        )
    };
    let partial = preview(&discs[..1]);
    let Err(reason) = partial[0].preview.as_ref() else {
        panic!("one disc alone is refused");
    };
    assert!(reason.contains("names this file"), "{reason}");

    let rows = preview(&discs);
    assert_eq!(rows.len(), 1, "the whole set is one game: {rows:?}");
    assert_eq!(rows[0].source, m3u);
    let previews = rule_previews(&rows, false);
    assert_eq!(previews.len(), 1, "{:?}", rows[0].preview.as_ref().err());
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    let id = apply_by_rule(
        &previews,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
    )
    .unwrap();
    assert!(!m3u.exists() && m3u.with_file_name("Done.m3u").exists());
    super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap();
    assert_eq!(
        snapshot(&lib.root.join("nes")),
        before,
        "Undo restores every byte"
    );
}

/// One renamed file that has since been moved away does not keep the other
/// files of the SAME batch from going back; putting it back lets a second Undo
/// finish.
#[test]
fn one_missing_file_does_not_hold_back_the_rest_of_its_batch() {
    use super::game_rename::RenameGroup;
    use super::name_sources::{
        NameSource, RuleGame, apply_by_rule_in_group, preview_by_rule, rule_previews,
    };
    let mut lib = Lib::new("one_X.nes", Some("nes"));
    let second = add_game(&mut lib, "two_X.nes");
    let third = add_game(&mut lib, "three_X.nes");
    let dir = lib.root.join("nes");
    let before = snapshot(&dir);
    let games: Vec<RuleGame> = [lib.game.clone(), second, third]
        .into_iter()
        .map(|path| RuleGame {
            title: "t".into(),
            path,
            platform: "NES".into(),
        })
        .collect();
    let rows = preview_by_rule(
        &lib.db,
        &games,
        &NameSource::FindReplace {
            find: "_X".into(),
            replace: "".into(),
            case_sensitive: true,
        },
        &Default::default(),
        &Default::default(),
        1,
        &none(),
        false,
    );
    let previews = rule_previews(&rows, false);
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    let group = RenameGroup {
        id: "bulk-one".into(),
        step: 1,
        of: 2,
        games: 6,
        parent: None,
    };
    let id = apply_by_rule_in_group(
        &previews,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
        Some(&group),
    )
    .unwrap();
    let elsewhere = lib.root.join("moved-away.nes");
    std::fs::rename(dir.join("two.nes"), &elsewhere).unwrap();
    let result = super::game_rename::undo_rename_group(&lib.journal(), &id, &no_cancel());
    assert!(dir.join("one_X.nes").exists(), "{result:?}");
    assert!(dir.join("three_X.nes").exists(), "{result:?}");
    let why = result.unwrap_err();
    assert!(why.contains("Partly undone: 2 of 3 games"), "{why}");
    assert!(why.contains("1 file(s) could not be put back"), "{why}");
    assert!(why.contains("two.nes: it was moved or deleted"), "{why}");
    assert!(!why.contains("RolledBack {"), "{why}");
    std::fs::rename(&elsewhere, dir.join("two.nes")).unwrap();
    super::game_rename::undo_rename_group(&lib.journal(), &id, &no_cancel()).unwrap();
    assert_eq!(snapshot(&dir), before);
}

/// Three games in one folder, previewed for a plain rename.
fn three_games() -> (Lib, Vec<(PathBuf, PathBuf, i64)>, Vec<GameRenamePreview>) {
    let mut lib = Lib::new("A.nes", Some("nes"));
    let folder = lib.db.list_source_folders().unwrap()[0].id;
    let mut games = vec![(lib.game.clone(), lib.root.join("nes/A new.nes"), lib.id)];
    for name in ["B", "C"] {
        let path = lib.root.join(format!("nes/{name}.nes"));
        std::fs::write(&path, format!("NES\x1a game {name}")).unwrap();
        let archive = crate::Archive::from_path_in_root(&path, &lib.root).unwrap();
        let id = lib
            .db
            .upsert_archive(folder, &lib.root, &archive)
            .unwrap()
            .archive_id;
        lib.db.set_manual_platform(id, "nes").unwrap();
        games.push((path, lib.root.join(format!("nes/{name} new.nes")), id));
    }
    let previews = games
        .iter()
        .map(|(old, new, _)| {
            let stem = new.file_stem().unwrap().to_str().unwrap();
            preview_game_rename(&lib.db, old, stem, 1, &none()).unwrap()
        })
        .collect();
    (lib, games, previews)
}

/// After a stop: recovery settles the journal from the disk, then Undo puts
/// every file and its library entry back.
fn recover_and_undo(lib: &Lib, games: &[(PathBuf, PathBuf, i64)], at: &str) {
    let journal = lib.journal();
    let root = lib.root.clone();
    let (journals, problems) = crate::dat::rename_apply::journal::list_journals(&journal);
    assert!(problems.is_empty(), "{at}: {problems:?}");
    let moved = games.iter().any(|(old, _, _)| !old.exists());
    if let Some(mut found) = journals.into_iter().next() {
        crate::dat::rename_apply::reconcile::reconcile_recovery(&mut found, &journal).unwrap();
        // The journal now agrees with the disk for every entry.
        for (entry, (old, new, _)) in found.entries.iter().zip(games) {
            let applied = entry.state == crate::dat::rename_apply::EntryState::Applied;
            assert_eq!(applied, new.exists(), "{at}: {entry:?}");
            assert_eq!(!applied, old.exists(), "{at}: {entry:?}");
        }
        if moved {
            let mut open = super::open_history_transaction_for_undo(&journal, &found).unwrap();
            let undo = rollback_organisation_transaction(&mut open, &journal, &no_cancel(), &root)
                .unwrap();
            assert_eq!(
                undo.rollback.result,
                RollbackResult::FullyRolledBack,
                "{at}"
            );
        }
    } else {
        assert!(!moved, "{at}: a file moved with no journal");
    }
    let db = crate::Database::open_existing(lib.temp.path().join("library.sqlite3")).unwrap();
    for (old, new, id) in games {
        assert!(old.exists() && !new.exists(), "{at}: {}", old.display());
        assert_eq!(
            db.find_archive_id_by_absolute_path(old).unwrap(),
            Some(*id),
            "{at}"
        );
    }
}

/// EmuWiz stops dead before each journal write of a plain batch rename, and of
/// its Undo. Because one write now covers two entries, each stop must still be
/// recoverable from the disk.
#[test]
fn a_batch_stopped_before_any_journal_write_recovers_and_undoes() {
    let _windows = crate::dat::rename_apply::executor::WindowGuard::enter();
    use crate::dat::rename_apply::seal::{no_stop_at_journal_write, stop_dead_at_journal_write};
    let apply = |lib: &Lib, previews: &[GameRenamePreview]| {
        let refs: Vec<_> = previews.iter().collect();
        let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
        apply_game_rename_batch(
            &refs,
            &approval,
            &lib.db,
            &lib.journal(),
            &no_cancel(),
            &none(),
        )
    };
    for undoing in [false, true] {
        let mut stops = 0;
        for write in 1..=20 {
            let at = format!("undoing={undoing} write={write}");
            let (lib, games, previews) = three_games();
            let stopped = if undoing {
                let mut tx = apply(&lib, &previews).unwrap().transaction;
                stop_dead_at_journal_write(write);
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = rollback_organisation_transaction(
                        &mut tx,
                        &lib.journal(),
                        &no_cancel(),
                        &lib.root,
                    );
                }))
                .is_err()
            } else {
                stop_dead_at_journal_write(write);
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = apply(&lib, &previews);
                }))
                .is_err()
            };
            no_stop_at_journal_write();
            if !stopped {
                break;
            }
            stops += 1;
            recover_and_undo(&lib, &games, &at);
        }
        eprintln!("undoing={undoing}: {stops} journal writes for three files");
        // One write for a whole window of small files, plus the ends: Apply
        // was 8 writes for three files and Undo 6.
        assert_eq!(stops, if undoing { 4 } else { 6 }, "undoing={undoing}");
    }
}

/// A big next file is hashed before the shared write could happen, so the file
/// just moved is recorded on its own: one more write than with three small ones.
#[test]
fn a_big_next_file_does_not_delay_the_record_of_the_one_before() {
    use crate::dat::rename_apply::seal::{no_stop_at_journal_write, stop_dead_at_journal_write};
    let mut writes = 0;
    for write in 1..=20 {
        let (lib, games, _) = three_games();
        let mut big = b"NES\x1a".to_vec();
        big.resize(5 * 1024 * 1024, 7);
        std::fs::write(&games[1].0, big).unwrap();
        let mut db =
            crate::Database::open_existing(lib.temp.path().join("library.sqlite3")).unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        let archive = crate::Archive::from_path_in_root(&games[1].0, &lib.root).unwrap();
        db.upsert_archive(folder, &lib.root, &archive).unwrap();
        let previews: Vec<_> = games
            .iter()
            .map(|(old, new, _)| {
                let stem = new.file_stem().unwrap().to_str().unwrap();
                preview_game_rename(&db, old, stem, 1, &none()).unwrap()
            })
            .collect();
        let refs: Vec<_> = previews.iter().collect();
        let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
        stop_dead_at_journal_write(write);
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            apply_game_rename_batch(&refs, &approval, &db, &lib.journal(), &no_cancel(), &none())
                .unwrap();
        }))
        .is_err();
        no_stop_at_journal_write();
        if !stopped {
            break;
        }
        writes += 1;
        recover_and_undo(&lib, &games, &format!("big write={write}"));
    }
    assert_eq!(writes, 9);
}

/// A preview lists a folder once for all its games; a name that differs only by
/// case is still refused for every one of them, and a fresh preview sees the
/// folder as it then is.
#[test]
fn a_shared_folder_listing_still_refuses_a_case_only_clash() {
    let (lib, games, _) = three_games();
    let _insensitive = crate::dat::rename_apply::preflight::ForcedCase::insensitive();
    let taken = lib.root.join("nes/TAKEN.nes");
    std::fs::write(&taken, b"other").unwrap();
    super::run_cache::scoped(|| {
        for (old, _, _) in &games {
            let refused = preview_game_rename(&lib.db, old, "taken", 1, &none()).unwrap_err();
            assert!(
                refused.contains("\"TAKEN.nes\"") && refused.contains("only in capital letters"),
                "{refused}"
            );
        }
    });
    std::fs::remove_file(&taken).unwrap();
    super::run_cache::scoped(|| {
        preview_game_rename(&lib.db, &games[0].0, "taken", 1, &none()).unwrap();
    });
}

/// One rename reads each file once and so does its Undo; nothing is carried
/// from one operation to the next.
#[test]
fn a_rename_and_its_undo_each_read_every_file_once() {
    use crate::dat::rename_apply::identity::full_reads;
    let (lib, games, _) = three_games();
    let previews: Vec<_> = games
        .iter()
        .map(|(old, new, _)| {
            let stem = new.file_stem().unwrap().to_str().unwrap();
            preview_game_rename(&lib.db, old, stem, 1, &none()).unwrap()
        })
        .collect();
    let refs: Vec<_> = previews.iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    let before = full_reads();
    let applied = apply_game_rename_batch(
        &refs,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
    )
    .unwrap();
    assert_eq!(full_reads() - before, 3);
    let before = full_reads();
    undo_rename_by_id(
        &lib.journal(),
        &applied.transaction.transaction_id,
        &no_cancel(),
    )
    .unwrap();
    assert_eq!(full_reads() - before, 3);
}

#[test]
fn a_reused_read_is_dropped_when_size_or_time_changes() {
    use crate::dat::rename_apply::identity::{
        ReuseReads, capture_identity, full_reads, identity_matches,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.nes");
    let moved = dir.path().join("b.nes");
    std::fs::write(&path, b"first").unwrap();
    let held = ReuseReads::enter();
    let first = capture_identity(&path).unwrap();
    std::fs::rename(&path, &moved).unwrap();
    let before = full_reads();
    assert!(identity_matches(&first, &capture_identity(&moved).unwrap()));
    assert_eq!(full_reads(), before, "a rename alone needs no new read");
    // Same size, later modification time.
    std::fs::write(&moved, b"other").unwrap();
    let later = first.freshness.as_ref().unwrap().modified + std::time::Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&moved)
        .unwrap()
        .set_modified(later)
        .unwrap();
    assert!(!identity_matches(
        &first,
        &capture_identity(&moved).unwrap()
    ));
    assert_eq!(full_reads(), before + 1);
    drop(held);
    capture_identity(&moved).unwrap();
    capture_identity(&moved).unwrap();
    assert_eq!(
        full_reads(),
        before + 3,
        "outside an operation every capture reads"
    );
}

/// Another file with the same size and time is not the file that was read; a
/// reused result still needs the file to open; and a nested guard does not end
/// the outer one.
#[test]
fn a_reused_read_belongs_to_one_openable_file() {
    use crate::dat::rename_apply::identity::{
        ReuseReads, capture_identity, full_reads, identity_matches,
    };
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (path, other) = (dir.path().join("a.nes"), dir.path().join("b.nes"));
    std::fs::write(&path, b"first").unwrap();
    std::fs::write(&other, b"other").unwrap();
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    let set_time = |file: &std::path::Path| {
        std::fs::File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    };
    set_time(&other);
    let held = ReuseReads::enter();
    let first = capture_identity(&path).unwrap();
    drop(ReuseReads::enter());
    let before = full_reads();
    capture_identity(&path).unwrap();
    assert_eq!(full_reads(), before, "the outer guard still holds");

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o0)).unwrap();
    // Root opens anything, so the refusal only shows for an ordinary user.
    if std::fs::File::open(&path).is_err() {
        assert!(capture_identity(&path).is_err());
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

    std::fs::rename(&other, &path).unwrap();
    assert!(!identity_matches(&first, &capture_identity(&path).unwrap()));
    assert_eq!(full_reads(), before + 1, "a different inode is read");

    // Longer, with the old time.
    std::fs::write(&path, b"longer than before").unwrap();
    set_time(&path);
    capture_identity(&path).unwrap();
    assert_eq!(full_reads(), before + 2, "a different size is read");
    drop(held);
}

/// Plain renames are journalled in flight together, one write for the window.
/// EmuWiz stops dead after each rename inside such a window (before the
/// journal records any of them as done): recovery settles every file from the
/// disk and Undo puts every file and library entry back.
#[test]
fn a_window_stopped_after_any_rename_recovers_and_undoes() {
    use crate::dat::rename_apply::executor::test_hook;
    for after in 1..=3 {
        let (lib, games, previews) = three_games();
        let refs: Vec<_> = previews.iter().collect();
        let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
        test_hook::after_applied(move |count, _| {
            if count == after {
                panic!("stopped dead after rename {after}");
            }
        });
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = apply_game_rename_batch(
                &refs,
                &approval,
                &lib.db,
                &lib.journal(),
                &no_cancel(),
                &none(),
            );
        }))
        .is_err();
        test_hook::clear();
        assert!(stopped, "after={after}");
        // At the stop, exactly the renames before it have happened.
        let moved = games.iter().filter(|(old, _, _)| !old.exists()).count();
        assert_eq!(moved, after, "after={after}");
        recover_and_undo(&lib, &games, &format!("window after={after}"));
    }
}

/// A cancel inside a window leaves the games it had not reached as they were,
/// not recorded as in flight.
#[test]
fn a_cancel_inside_a_window_leaves_the_rest_planned() {
    use crate::dat::rename_apply::executor::test_hook;
    let (lib, games, previews) = three_games();
    let refs: Vec<_> = previews.iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    test_hook::after_applied(|count, cancel| {
        if count == 1 {
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let _ = apply_game_rename_batch(&refs, &approval, &lib.db, &lib.journal(), &cancel, &none());
    test_hook::clear();
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let states: Vec<_> = journals[0].entries.iter().map(|e| e.state).collect();
    assert_eq!(
        states,
        vec![
            crate::dat::rename_apply::EntryState::RolledBack,
            crate::dat::rename_apply::EntryState::Planned,
            crate::dat::rename_apply::EntryState::Planned
        ]
    );
    assert!(games[1].0.exists() && games[2].0.exists());
}

/// The same, for Undo: EmuWiz stops dead after each reverse rename inside a
/// window of renames put back together. Recovery settles every file from the
/// disk and a second Undo puts the rest back.
#[test]
fn an_undo_window_stopped_after_any_rename_recovers_and_finishes() {
    let _windows = crate::dat::rename_apply::executor::WindowGuard::enter();
    for after in 1..=3 {
        let (lib, games, previews) = three_games();
        let refs: Vec<_> = previews.iter().collect();
        let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
        let mut tx = apply_game_rename_batch(
            &refs,
            &approval,
            &lib.db,
            &lib.journal(),
            &no_cancel(),
            &none(),
        )
        .unwrap()
        .transaction;
        crate::dat::rename_apply::rollback::set_after_reversal_hook(Some(Box::new(move |count| {
            if count == after {
                panic!("stopped dead after reverse rename {after}");
            }
        })));
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ =
                rollback_organisation_transaction(&mut tx, &lib.journal(), &no_cancel(), &lib.root);
        }))
        .is_err();
        crate::dat::rename_apply::rollback::set_after_reversal_hook(None);
        assert!(stopped, "after={after}");
        let back = games.iter().filter(|(old, _, _)| old.exists()).count();
        assert_eq!(back, after, "after={after}");
        recover_and_undo(&lib, &games, &format!("undo window after={after}"));
    }
}

/// A rename that fails inside a window (its file changed after the window was
/// recorded): the rename before it is put back, the one after it was never
/// reached and stays planned, and every file is where it started.
#[test]
fn a_failure_inside_a_window_leaves_the_rest_planned() {
    use crate::dat::rename_apply::executor::test_hook;
    let (lib, games, previews) = three_games();
    let refs: Vec<_> = previews.iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    let second = games[1].0.clone();
    test_hook::after_applied(move |count, _| {
        if count == 1 {
            std::fs::write(&second, "changed after the window was recorded").unwrap();
        }
    });
    let result = apply_game_rename_batch(
        &refs,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
    );
    test_hook::clear();
    assert!(result.is_err());
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let states: Vec<_> = journals[0].entries.iter().map(|e| e.state).collect();
    assert_eq!(
        states[2],
        crate::dat::rename_apply::EntryState::Planned,
        "{states:?}"
    );
    assert_eq!(
        states[1],
        crate::dat::rename_apply::EntryState::ApplyFailed,
        "{states:?}"
    );
    for (old, new, _) in &games {
        assert!(old.exists() && !new.exists(), "{}", old.display());
    }
}

/// Two renames in one window whose new names differ only by case: the second
/// is checked again just before it moves (the first has created its name by
/// then), refused, and the batch puts everything back. Fails if the window skips
/// that check.
#[test]
fn a_case_only_collision_between_two_windowed_renames_is_caught() {
    let _insensitive = crate::dat::rename_apply::preflight::ForcedCase::insensitive();
    let _windows = crate::dat::rename_apply::executor::WindowGuard::enter();
    let (lib, games, _) = three_games();
    let previews: Vec<_> = [("Same", &games[0].0), ("SAME", &games[1].0)]
        .iter()
        .map(|(stem, old)| preview_game_rename(&lib.db, old, stem, 1, &none()).unwrap())
        .collect();
    let refs: Vec<_> = previews.iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    let result = apply_game_rename_batch(
        &refs,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
    );
    assert!(result.is_err(), "the second rename must be refused");
    for (old, _, _) in &games[..2] {
        assert!(old.exists(), "{} was not put back", old.display());
    }
    let dir = games[0].0.parent().unwrap();
    assert!(!dir.join("Same.nes").exists() && !dir.join("SAME.nes").exists());
}

/// A drive got another number since the rename. The save has no library row,
/// so only the game's record can prove the drive; without that proof the game
/// and its save both stay. A save on another drive that nothing proves goes
/// back as one that changed since does: it is certainly this game's.
#[test]
fn a_game_and_its_save_go_back_together_after_a_drive_got_another_number() {
    use crate::dat::rename_apply::drive_number::UNPROVEN;
    use crate::dat::rename_apply::drive_number::testing::{record_another_number, recorded_roots};
    use std::os::unix::fs::MetadataExt;
    // (save on another drive than the game, game's number changed, save's
    // number changed, the game's record proves its drive, all goes back)
    for case in [
        (false, true, true, true, true),
        (false, true, true, false, false),
        (true, true, false, true, true),
        (true, false, true, true, true),
        (true, true, true, true, true),
    ] {
        let (elsewhere, game_changed, save_changed, provable, goes_back) = case;
        let lib = Lib::new("Zelda.nes", Some("nes"));
        let other = tempfile::tempdir_in("/dev/shm").unwrap();
        let saves = if elsewhere {
            other.path().to_path_buf()
        } else {
            lib.temp.path().join("ra-saves")
        };
        std::fs::create_dir_all(&saves).unwrap();
        let save = saves.join("Zelda.srm");
        std::fs::write(&save, b"save").unwrap();
        let drive = |path: &Path| std::fs::metadata(path).unwrap().dev();
        if elsewhere {
            assert_ne!(drive(&save), drive(&lib.game), "two drives are needed");
        }
        let locations = saves_in(&saves);
        let preview =
            preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &locations).unwrap();
        let mut tx = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &locations)
            .unwrap()
            .transaction;
        assert_eq!(tx.entries.len(), 2);
        let mut proven = true;
        for entry in &mut tx.entries {
            let is_save = entry.unknown.contains_key(SAVE_ENTRY_KEY);
            if is_save && save_changed {
                // Far from any number in use, as another drive's would be.
                record_another_number(entry, if elsewhere { 1 << 40 } else { 1 });
            } else if !is_save && game_changed {
                proven = record_another_number(entry, 1);
                for root in recorded_roots(entry) {
                    if !provable {
                        root["filesystem_id"] = serde_json::json!([0, 0, 0, 0, 0, 0, 0, 0]);
                    }
                }
            }
        }
        crate::dat::rename_apply::write_journal(&lib.journal(), &tx).unwrap();
        let undone =
            rollback_organisation_transaction(&mut tx, &lib.journal(), &no_cancel(), &lib.root);
        let back = goes_back && proven;
        assert_eq!(lib.game.exists(), back, "{case:?}: {undone:?}");
        assert_eq!(save.exists(), back, "{case:?}: {undone:?}");
        assert_eq!(saves.join("Zelda (USA).srm").exists(), !back, "{case:?}");
        if back {
            assert_eq!(std::fs::read(&save).unwrap(), b"save");
            assert_eq!(lib.id_at(&lib.game), Some(lib.id));
        } else {
            let held = undone.unwrap().kept_for_retroarch;
            assert_eq!(held.len(), 1, "{case:?}");
            assert!(held[0].reason.contains(UNPROVEN), "{}", held[0].reason);
        }
    }
}

/// `id`'s journal as if its drive had another number at the rename. Whether
/// its record proves the drive all the same.
fn renumber(lib: &Lib, id: &str) -> (crate::dat::rename_apply::RenameTransaction, bool) {
    use crate::dat::rename_apply::drive_number::testing::record_another_number;
    let path = crate::dat::rename_apply::journal_path(&lib.journal(), id).unwrap();
    let mut tx = crate::dat::rename_apply::read_journal(&path).unwrap();
    let mut proven = false;
    for entry in &mut tx.entries {
        proven |= record_another_number(entry, 1);
    }
    crate::dat::rename_apply::write_journal(&lib.journal(), &tx).unwrap();
    (tx, proven)
}

/// Another drive number, a save played since and a save made since, in one
/// Undo: the preview promises what Undo then does.
#[test]
fn an_undo_after_a_new_drive_number_takes_the_saves_played_and_made_since() {
    use crate::dat::rename_apply::drive_number::UNPROVEN;
    let lib = Lib::new("Quest.nes", Some("nes"));
    let nes = lib.root.join("nes");
    std::fs::write(nes.join("Quest.srm"), b"before").unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let id = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
        .unwrap()
        .transaction
        .transaction_id;
    std::fs::write(nes.join("Quest (USA).srm"), b"played since, longer").unwrap();
    std::fs::write(nes.join("Quest (USA).state1"), b"made since").unwrap();
    let (tx, proven) = renumber(&lib, &id);
    let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
    let undone = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel());
    if !proven {
        // A filesystem without an identity of its own: all of it stays.
        assert!(outlook.held[0].reason.contains(UNPROVEN));
        assert!(undone.unwrap_err().contains(UNPROVEN));
        assert!(nes.join("Quest (USA).srm").exists() && !lib.game.exists());
        return;
    }
    assert!(outlook.held.is_empty(), "{:?}", outlook.held);
    assert_eq!(outlook.games, vec![("Quest.nes".to_string(), 2)]);
    undone.unwrap();
    assert!(lib.game.exists() && !nes.join("Quest (USA).nes").exists());
    assert_eq!(lib.id_at(&lib.game), Some(lib.id));
    for (name, wanted) in [
        ("Quest.srm", b"played since, longer".as_slice()),
        ("Quest.state1", b"made since".as_slice()),
    ] {
        assert_eq!(std::fs::read(nes.join(name)).unwrap(), wanted, "{name}");
    }
}

/// Reviewer C D1: a save on another drive that nothing proves and that differs
/// in more than the drive's number may be an older copy of that drive. The
/// game stays with it, and the preview says so too.
#[test]
fn a_changed_save_on_an_unproven_drive_keeps_the_game() {
    use crate::dat::rename_apply::drive_number::testing::record_another_number;
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let other = tempfile::tempdir_in("/dev/shm").unwrap();
    let locations = saves_in(other.path());
    std::fs::write(other.path().join("Zelda.srm"), b"save").unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &locations).unwrap();
    let mut tx = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &locations)
        .unwrap()
        .transaction;
    for entry in &mut tx.entries {
        if entry.unknown.contains_key(SAVE_ENTRY_KEY) {
            record_another_number(entry, 1 << 40);
        }
    }
    crate::dat::rename_apply::write_journal(&lib.journal(), &tx).unwrap();
    let save = other.path().join("Zelda (USA).srm");
    std::fs::write(&save, b"an older copy").unwrap();
    let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
    assert!(outlook.games.is_empty() && outlook.held.len() == 1);
    let held = rollback_organisation_transaction(&mut tx, &lib.journal(), &no_cancel(), &lib.root)
        .unwrap()
        .kept_for_retroarch;
    for held in [&outlook.held, &held] {
        let why = &held[0].reason;
        assert!(why.contains("whether this is the same drive"), "{why}");
        // By hand only when it is the same drive: a copy's save must stay.
        let by_hand = "If it is the same drive and you played since, rename the game again";
        assert!(why.contains(by_hand), "{why}");
        assert_eq!(why.matches("rename the game again").count(), 1, "{why}");
    }
    assert_eq!(std::fs::read(&save).unwrap(), b"an older copy");
    assert!(!lib.game.exists() && !other.path().join("Zelda.srm").exists());
}

/// Reviewer C D2: a game without saves on a drive that nothing proves: the
/// preview does not promise the old name that Undo then refuses.
#[test]
fn the_preview_holds_a_game_without_saves_on_an_unproven_drive() {
    use crate::dat::rename_apply::drive_number::UNPROVEN;
    let lib = Lib::new("Quest.nes", Some("nes"));
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let mut tx = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
        .unwrap()
        .transaction;
    let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
    assert_eq!(outlook.games, vec![("Quest.nes".to_string(), 0)]);
    // Only the file's number: no recorded folder has it, so none proves it.
    tx.entries[0].identity.dev += 1;
    crate::dat::rename_apply::write_journal(&lib.journal(), &tx).unwrap();
    let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
    assert!(outlook.games.is_empty());
    assert_eq!(outlook.held.len(), 1);
    assert!(outlook.held[0].reason.contains(UNPROVEN));
    let id = tx.transaction_id.clone();
    super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap_err();
    assert!(!lib.game.exists());
}

/// Reviewer C L1: a game without saves whose own file changed, is gone or is
/// a copy is not promised its old name: the preview and Undo say the same.
#[test]
fn the_preview_holds_a_game_without_saves_whose_file_is_another() {
    for case in ["changed", "gone", "a copy"] {
        let lib = Lib::new("Quest.nes", Some("nes"));
        let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
        let tx = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
            .unwrap()
            .transaction;
        let renamed = tx.entries[0].destination_path.clone();
        let aside = lib.temp.path().join("aside");
        match case {
            "changed" => std::fs::write(&renamed, b"patched since, longer").unwrap(),
            "gone" => std::fs::rename(&renamed, &aside).unwrap(),
            _ => {
                std::fs::rename(&renamed, &aside).unwrap();
                std::fs::copy(&aside, &renamed).unwrap();
            }
        }
        let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
        assert!(outlook.games.is_empty(), "{case}: {:?}", outlook.games);
        assert_eq!(outlook.held.len(), 1, "{case}");
        let id = tx.transaction_id.clone();
        super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap_err();
        assert!(!lib.game.exists(), "{case}");
    }
}

/// The look compares the kind too: a renamed link is the recorded one, a file
/// in its place or a link in a file's place is not.
#[cfg(unix)]
#[test]
fn the_look_before_an_undo_knows_a_renamed_link() {
    use crate::dat::rename_apply::{identity::capture_identity, rollback::looks_unchanged};
    let lib = Lib::new("Quest.nes", Some("nes"));
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let applied =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let mut entry = applied.transaction.entries[0].clone();
    assert!(looks_unchanged(&entry));
    let file = entry.destination_path.clone();
    let link = lib.temp.path().join("link.nes");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    entry.destination_path = link.clone();
    assert!(!looks_unchanged(&entry), "a link where a file was");
    entry.identity = capture_identity(&link).unwrap();
    assert!(looks_unchanged(&entry), "the recorded link");
    std::fs::remove_file(&link).unwrap();
    std::fs::write(&link, b"a file now").unwrap();
    assert!(!looks_unchanged(&entry), "a file where a link was");
}

/// A set of a playlist and two cue sheets with one disc's save changed on a
/// drive that nothing proves: every file and every save stays.
#[test]
fn a_disc_set_stays_whole_with_a_changed_save_on_an_unproven_drive() {
    use crate::dat::rename_apply::drive_number::testing::record_another_number;
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let other = tempfile::tempdir_in("/dev/shm").unwrap();
    let locations = saves_in(other.path());
    for save in ["Final (Disc 1).srm", "Final (Disc 2).srm"] {
        std::fs::write(other.path().join(save), b"save").unwrap();
    }
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &locations).unwrap();
    let mut tx = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &locations)
        .unwrap()
        .transaction;
    for entry in &mut tx.entries {
        if entry.unknown.contains_key(SAVE_ENTRY_KEY) {
            record_another_number(entry, 1 << 40);
        }
    }
    crate::dat::rename_apply::write_journal(&lib.journal(), &tx).unwrap();
    std::fs::write(
        other.path().join("Final Fantasy (Disc 2).srm"),
        b"an older copy",
    )
    .unwrap();
    let dir = lib.root.join("nes");
    let (games, saves) = (snapshot(&dir), snapshot(other.path()));
    let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
    assert!(outlook.games.is_empty(), "{:?}", outlook.games);
    let id = tx.transaction_id.clone();
    super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap_err();
    assert_eq!(snapshot(&dir), games);
    assert_eq!(snapshot(other.path()), saves);
}

/// The same for a set of a playlist and two cue sheets: every name, every
/// sheet's text and the saves of both discs.
#[test]
fn a_disc_set_and_its_saves_go_back_after_a_new_drive_number() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let dir = lib.root.join("nes");
    std::fs::write(dir.join("Final (Disc 2).srm"), b"disc two").unwrap();
    let mut before = snapshot(&dir);
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &none()).unwrap();
    let id = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
        .unwrap()
        .transaction
        .transaction_id;
    let played = dir.join("Final Fantasy (Disc 2).srm");
    assert!(played.exists());
    std::fs::write(&played, b"disc two, played since").unwrap();
    std::fs::write(dir.join("Final Fantasy.srm"), b"made since").unwrap();
    let after = snapshot(&dir);
    let (tx, proven) = renumber(&lib, &id);
    let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
    assert_eq!(outlook.held.is_empty(), proven, "{:?}", outlook.held);
    let undone = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel());
    assert_eq!(undone.is_ok(), proven, "{undone:?}");
    if proven {
        for (name, bytes) in &mut before {
            if name == "Final (Disc 2).srm" {
                *bytes = b"disc two, played since".to_vec();
            }
        }
        before.push(("Final.srm".into(), b"made since".to_vec()));
        before.sort();
        assert_eq!(snapshot(&dir), before);
    } else {
        assert_eq!(snapshot(&dir), after, "all of it stays");
    }
}

/// A 7z or RAR is never renamed by hand, so that is not advised.
#[test]
fn an_unproven_drive_does_not_advise_renaming_a_7z() {
    use crate::dat::rename_apply::drive_number::{UNPROVEN, unproven};
    for (name, by_hand) in [("Game.nes", true), ("Game.7z", false), ("Game.rar", false)] {
        let said = unproven(Path::new(name));
        assert!(said.starts_with(UNPROVEN));
        assert_eq!(said.contains("rename it again"), by_hand, "{name}");
    }
}

/// O8 (reviewer C B1): a game with no save yet that RetroArch has loaded is
/// not renamed (its first save would keep the old name), wherever RetroArch
/// keeps saves; open with another game it is renamed with a notice.
#[test]
fn a_game_retroarch_has_loaded_without_a_save_yet_is_not_renamed() {
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let saves = lib.temp.path().join("saves");
    std::fs::create_dir_all(&saves).unwrap();
    let loaded = RetroArchSaveLocations {
        directories: vec![saves],
        retroarch_running: true,
        retroarch_open: vec![lib.game.clone()],
        ..Default::default()
    };
    let error = preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &loaded).unwrap_err();
    assert_eq!(error, super::game_rename::FIRST_SAVE_RENAME);
    assert!(lib.game.exists());

    let other = RetroArchSaveLocations {
        retroarch_open: vec![lib.temp.path().join("Other.nes")],
        ..loaded.clone()
    };
    let preview = preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &other).unwrap();
    assert!(
        preview
            .notes
            .iter()
            .any(|n| n == super::game_rename::FIRST_SAVE_RENAME_MAYBE),
        "{:?}",
        preview.notes
    );
}

/// O8 (reviewer C B2): where a first save lands is decided per profile from
/// `savefile_directory` (and `savefiles_in_content_dir`) alone: a save-state
/// folder never counts, an unset or missing save folder means beside.
#[test]
fn a_first_save_lands_beside_the_game_unless_the_profile_has_a_save_folder() {
    for (cfg, make, beside) in [
        ("", false, true),
        ("savefile_directory = \"default\"\n", false, true),
        ("savefile_directory = \"~/saves\"\n", true, false),
        ("savefile_directory = \"~/saves\"\n", false, true),
        ("savestate_directory = \"~/saves\"\n", true, true),
        (
            "savefile_directory = \"~/saves\"\nsavefiles_in_content_dir = \"true\"\n",
            true,
            true,
        ),
    ] {
        let (home, env) = retroarch_home(cfg);
        if make {
            std::fs::create_dir_all(home.path().join("saves")).unwrap();
        }
        let found = RetroArchSaveLocations::discover_in(&env);
        assert_eq!(found.first_save_beside, beside, "{cfg:?} folder {make}");
    }
}

/// O8 (reviewer C, rename Undo): an Undo that takes saves back waits for
/// RetroArch to close; a game without saves that RetroArch has loaded, or
/// with progress made under its new name since, keeps its new name and the
/// Undo says why; once that is dealt with, Undo puts it back.
#[test]
fn rename_undo_never_leaves_a_first_save_under_the_new_name() {
    use super::game_rename::TEST_LIVE_LOCATIONS;
    let set = |locations: RetroArchSaveLocations| {
        TEST_LIVE_LOCATIONS.with(|l| *l.borrow_mut() = locations)
    };
    let undo = |lib: &Lib, id: &str| {
        super::game_rename::undo_rename_by_id(&lib.journal(), id, &no_cancel())
    };

    // With a save: refused while RetroArch runs, nothing undone.
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let nes = lib.root.join("nes");
    std::fs::write(nes.join("Zelda.srm"), b"save").unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &none()).unwrap();
    let applied =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let id = applied.transaction.transaction_id.clone();
    set(RetroArchSaveLocations {
        retroarch_running: true,
        ..Default::default()
    });
    let why = undo(&lib, &id).unwrap_err();
    set(Default::default());
    assert!(
        why.contains("RetroArch is running") && why.contains("Nothing was undone"),
        "{why}"
    );
    assert!(nes.join("Zelda (USA).nes").exists() && nes.join("Zelda (USA).srm").exists());
    undo(&lib, &id).unwrap();
    assert!(lib.game.exists() && nes.join("Zelda.srm").exists());

    // No save, loaded in RetroArch: kept renamed, with the reason.
    let lib = Lib::new("Quest.nes", Some("nes"));
    let nes = lib.root.join("nes");
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let applied =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let id = applied.transaction.transaction_id.clone();
    let renamed = nes.join("Quest (USA).nes");
    set(RetroArchSaveLocations {
        retroarch_running: true,
        retroarch_open: vec![renamed.clone()],
        ..Default::default()
    });
    let why = undo(&lib, &id).unwrap_err();
    set(Default::default());
    assert!(why.contains("RetroArch has Quest (USA).nes open"), "{why}");
    assert!(renamed.exists() && !lib.game.exists(), "nothing undone");

    // RetroArch open with another game: undone, with the notice.
    set(RetroArchSaveLocations {
        retroarch_running: true,
        retroarch_open: vec![lib.temp.path().join("Other.nes")],
        ..Default::default()
    });
    let said = undo(&lib, &id).unwrap();
    set(Default::default());
    assert!(
        said.contains(super::game_rename::FIRST_SAVE_UNDO_MAYBE),
        "{said}"
    );
    assert!(lib.game.exists() && !renamed.exists());
}

/// Owner 2026-12-22: Undo brings saved progress made since under the new
/// name back with the game when RetroArch is closed and the save is
/// certainly the game's: every part of it (.srm, .rtc, a state and its
/// picture), all or none; never over an older save, never when another game
/// could own it; then the game keeps its new name, both files are kept, and
/// the rename stays in History.
#[test]
fn rename_undo_brings_a_newer_save_back_with_the_game() {
    let undo = |lib: &Lib, id: &str| {
        super::game_rename::undo_rename_by_id(&lib.journal(), id, &no_cancel())
    };
    let renamed = |lib: &Lib| {
        let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
            .unwrap()
            .transaction
            .transaction_id
    };
    let parts = ["srm", "rtc", "state1", "state1.png"];

    // Played since, closed: all of it comes back with the game.
    let lib = Lib::new("Quest.nes", Some("nes"));
    let nes = lib.root.join("nes");
    let id = renamed(&lib);
    for part in parts {
        std::fs::write(nes.join(format!("Quest (USA).{part}")), part.as_bytes()).unwrap();
    }
    let tx = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
    assert_eq!(outlook.games, vec![("Quest.nes".to_string(), 4)]);
    assert!(outlook.held.is_empty());
    assert!(
        nes.join("Quest (USA).srm").exists(),
        "the outlook moved nothing"
    );
    let said = undo(&lib, &id).unwrap();
    assert!(said.starts_with("Undone"), "{said}");
    // History counts what the rename took, apart from what Undo carried.
    let done = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    let counts = super::game_rename::rename_counts(&done);
    assert_eq!(
        (counts.games, counts.saves, counts.carried_on_undo),
        (1, 0, 4)
    );
    assert!(lib.game.exists() && !nes.join("Quest (USA).nes").exists());
    for part in parts {
        assert_eq!(
            std::fs::read(nes.join(format!("Quest.{part}"))).unwrap(),
            part.as_bytes(),
            "{part}"
        );
        assert!(!nes.join(format!("Quest (USA).{part}")).exists(), "{part}");
    }

    // An older save already at the old name: nothing moves, nothing is
    // overwritten, the game keeps its new name and stays in History.
    let lib = Lib::new("Quest.nes", Some("nes"));
    let nes = lib.root.join("nes");
    let id = renamed(&lib);
    std::fs::write(nes.join("Quest (USA).srm"), b"newer").unwrap();
    std::fs::write(nes.join("Quest (USA).rtc"), b"newer clock").unwrap();
    std::fs::write(nes.join("Quest.srm"), b"older").unwrap();
    saved_at(&nes.join("Quest.srm"), MAY_3);
    let why = undo(&lib, &id).unwrap_err();
    assert!(
        why.starts_with(super::game_rename::UNDO_SAVE_IN_THE_WAY)
            && why.contains("The older save (Quest.srm, saved 2026-05-03 10:00 UTC) is already where Quest (USA).nes's newer save (Quest (USA).srm, saved ")
            && why.contains("nothing was changed")
            && why.contains("Move or rename Quest.srm, then press Try Undo again."),
        "{why}"
    );
    // The preview says the same before anything is pressed, read-only.
    let tx = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
    assert!(outlook.games.is_empty(), "{outlook:?}");
    assert_eq!(
        outlook
            .held
            .iter()
            .map(|held| held.in_the_way.clone())
            .collect::<Vec<_>>(),
        vec![Some(nes.join("Quest.srm"))]
    );
    assert_eq!(std::fs::read(nes.join("Quest.srm")).unwrap(), b"older");
    assert!(nes.join("Quest (USA).nes").exists() && !lib.game.exists());
    assert_eq!(std::fs::read(nes.join("Quest.srm")).unwrap(), b"older");
    assert_eq!(
        std::fs::read(nes.join("Quest (USA).srm")).unwrap(),
        b"newer"
    );
    assert_eq!(
        std::fs::read(nes.join("Quest (USA).rtc")).unwrap(),
        b"newer clock"
    );
    // Dealt with (the older one moved away): the same Undo now finishes.
    std::fs::rename(nes.join("Quest.srm"), lib.temp.path().join("older.srm")).unwrap();
    undo(&lib, &id).unwrap();
    assert!(lib.game.exists());
    assert_eq!(std::fs::read(nes.join("Quest.srm")).unwrap(), b"newer");
    assert_eq!(
        std::fs::read(nes.join("Quest.rtc")).unwrap(),
        b"newer clock"
    );

    // Another library game could own saves by the old name: not certain.
    let lib = Lib::new("Quest.nes", Some("nes"));
    let id = renamed(&lib);
    let nes = lib.root.join("nes");
    std::fs::write(nes.join("Quest (USA).srm"), b"newer").unwrap();
    let elsewhere = nes.join("other");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let twin = elsewhere.join("Quest.nes");
    std::fs::write(&twin, b"another game").unwrap();
    let mut db = crate::Database::open_or_create(lib.temp.path().join("library.sqlite3")).unwrap();
    let folder_id = db.list_source_folders().unwrap()[0].id;
    let archive = crate::Archive::from_path_in_root(&twin, &lib.root).unwrap();
    db.upsert_archive(folder_id, &lib.root, &archive).unwrap();
    let why = undo(&lib, &id).unwrap_err();
    assert!(why.contains("not certainly this game's"), "{why}");
    assert!(nes.join("Quest (USA).nes").exists());
    assert_eq!(
        std::fs::read(nes.join("Quest (USA).srm")).unwrap(),
        b"newer"
    );
}

/// 2026-05-03 10:00 UTC, an "older" save time for the tests.
const MAY_3: u64 = 1_777_802_400;

fn saved_at(file: &Path, unix: u64) {
    std::fs::File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(unix))
        .unwrap();
}

/// Two games renamed in ONE step: Quest_X.nes -> Quest.nes and Hero_X.nes ->
/// Hero.nes. Quest was played since (Quest.srm) and an older Quest_X.srm is
/// already at its old name, so Undo must hold Quest and put Hero back.
fn two_games_step(lib: &mut Lib) -> String {
    two_games_in_one_step(lib, None)
}

fn two_games_one_held(lib: &mut Lib, group: Option<&str>) -> String {
    let id = two_games_in_one_step(lib, group);
    let nes = lib.root.join("nes");
    std::fs::write(nes.join("Quest.srm"), b"newer").unwrap();
    std::fs::write(nes.join("Quest_X.srm"), b"older").unwrap();
    saved_at(&nes.join("Quest_X.srm"), MAY_3);
    id
}

fn two_games_in_one_step(lib: &mut Lib, group: Option<&str>) -> String {
    use super::game_rename::RenameGroup;
    use super::name_sources::{
        NameSource, RuleGame, apply_by_rule_in_group, preview_by_rule, rule_previews,
    };
    let hero = add_game(lib, "Hero_X.nes");
    let games: Vec<RuleGame> = [lib.game.clone(), hero]
        .into_iter()
        .map(|path| RuleGame {
            title: "t".into(),
            path,
            platform: "NES".into(),
        })
        .collect();
    let rows = preview_by_rule(
        &lib.db,
        &games,
        &NameSource::FindReplace {
            find: "_X".into(),
            replace: "".into(),
            case_sensitive: true,
        },
        &Default::default(),
        &Default::default(),
        1,
        &none(),
        false,
    );
    let previews = rule_previews(&rows, false);
    assert_eq!(previews.len(), 2);
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    let group = group.map(|id| RenameGroup {
        id: id.into(),
        step: 1,
        of: 1,
        games: 2,
        parent: None,
    });
    apply_by_rule_in_group(
        &previews,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
        group.as_ref(),
    )
    .unwrap();
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    assert_eq!(journals.len(), 1, "one step");
    journals[0].transaction_id.clone()
}

/// Reviewer C L1: an Undo was cut off with Hero back at its old name and not
/// yet settled, and Quest cannot go back. The preview says a file is in
/// flight, and the next Undo settles Hero although Quest is held.
#[test]
fn an_interrupted_undo_is_finished_although_the_other_game_is_held() {
    use crate::dat::rename_apply::model::EntryState;
    for save_in_the_way in [true, false] {
        let mut lib = Lib::new("Quest_X.nes", Some("nes"));
        let id = if save_in_the_way {
            two_games_one_held(&mut lib, None)
        } else {
            two_games_step(&mut lib)
        };
        let nes = lib.root.join("nes");
        if !save_in_the_way {
            std::fs::write(nes.join("Quest.nes"), b"patched since, longer").unwrap();
        }
        let quest = std::fs::read(nes.join("Quest.nes")).unwrap();
        let path = crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap();
        let mut tx = crate::dat::rename_apply::read_journal(&path).unwrap();
        std::fs::rename(nes.join("Hero.nes"), nes.join("Hero_X.nes")).unwrap();
        for entry in &mut tx.entries {
            if entry.source_path.ends_with("Hero_X.nes") {
                entry.state = EntryState::RollingBack;
            }
        }
        tx.state = TransactionState::RollbackFailed;
        crate::dat::rename_apply::write_journal(&lib.journal(), &tx).unwrap();

        let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
        assert!(outlook.games.is_empty(), "{:?}", outlook.games);
        assert_eq!((outlook.held.len(), outlook.in_flight), (1, 1));

        super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap_err();
        let after = crate::dat::rename_apply::read_journal(&path).unwrap();
        for entry in &after.entries {
            let hero = entry.source_path.ends_with("Hero_X.nes");
            assert_eq!(entry.state == EntryState::RolledBack, hero, "{entry:?}");
        }
        assert!(nes.join("Hero_X.nes").exists() && !nes.join("Hero.nes").exists());
        assert_eq!(std::fs::read(nes.join("Quest.nes")).unwrap(), quest);
        let outlook = super::game_rename::undo_save_outlook(&after).unwrap();
        assert_eq!((outlook.held.len(), outlook.in_flight), (1, 0));
    }
}

/// The look before an Undo of a very large rename: thousands of games, each
/// looked at once. Looking through all of them for each one took minutes.
#[test]
fn the_look_before_an_undo_of_nine_thousand_games_looks_at_each_once() {
    use super::game_groups::TEST_LOOKED_AT;
    use crate::dat::rename_apply::identity::capture_identity;
    let lib = Lib::new("Quest.nes", Some("nes"));
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let applied =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let many = lib.temp.path().join("many");
    std::fs::create_dir(&many).unwrap();
    let (mut timed, mut steps) = (Vec::new(), Vec::new());
    for count in [3_000, 9_000] {
        let mut tx = applied.transaction.clone();
        let one = tx.entries.remove(0);
        for n in 0..count {
            let file = many.join(format!("Game {n} (USA).nes"));
            std::fs::write(&file, n.to_string()).unwrap();
            let mut entry = one.clone();
            entry.unknown.clear();
            entry.source_path = many.join(format!("Game {n}.nes"));
            entry.identity = capture_identity(&file).unwrap();
            entry.destination_path = file;
            tx.entries.push(entry);
        }
        let before = TEST_LOOKED_AT.get();
        let started = std::time::Instant::now();
        let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
        timed.push(started.elapsed());
        assert_eq!((outlook.games.len(), outlook.held.len()), (count, 0));
        // All of them gone: each is held, once.
        for entry in &mut tx.entries {
            entry.destination_path.set_extension("gone");
        }
        let started = std::time::Instant::now();
        let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
        timed.push(started.elapsed());
        assert_eq!((outlook.games.len(), outlook.held.len()), (0, count));
        steps.push(TEST_LOOKED_AT.get() - before);
    }
    eprintln!("3,000 and 9,000 games, each back and held: {timed:?}");
    // Three times the games, three times the work: never each game against all.
    assert!(steps[0] > 0);
    assert_eq!(steps[1], steps[0] * 3);
}

/// A disc set, its tracks and every disc's save are one group; another game
/// and its save are not in it.
#[test]
fn one_game_and_everything_of_it_is_one_group() {
    use super::game_groups::GameGroups;
    use crate::database::organisation_paths::{COMPANION_KEY, DISC_SET_KEY};
    let lib = Lib::new("Quest.nes", Some("nes"));
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let applied =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let one = &applied.transaction.entries[0];
    let entry = |name: &str, tie: Option<(&str, serde_json::Value)>| {
        let mut entry = one.clone();
        entry.unknown.clear();
        entry.source_path = PathBuf::from(name);
        if let Some((key, value)) = tie {
            entry.unknown.insert(key.into(), value);
        }
        entry
    };
    let set = || Some((DISC_SET_KEY, serde_json::json!({"lead": "/g/Final.m3u"})));
    let of = |lead: &str| Some((COMPANION_KEY, serde_json::json!({ "lead": lead })));
    let save = |game: &str| Some((SAVE_ENTRY_KEY, serde_json::json!({ "game": game })));
    let entries = [
        entry("/g/Final (Disc 2).srm", save("/g/Final (Disc 2).cue")),
        entry("/g/Final.m3u", set()),
        entry("/g/Other.nes", None),
        entry("/g/Final (Disc 1).cue", set()),
        entry("/g/Final (Disc 2).cue", set()),
        entry("/g/Final (Disc 2).bin", of("/g/Final (Disc 2).cue")),
        entry("/g/Other.srm", save("/g/Other.nes")),
    ];
    let groups = GameGroups::new(&entries);
    let names = |entry| -> Vec<&Path> {
        groups
            .of(entry)
            .iter()
            .map(|member| member.source_path.as_path())
            .collect()
    };
    let other = ["/g/Other.nes", "/g/Other.srm"].map(Path::new);
    for (index, entry) in entries.iter().enumerate() {
        let found = names(entry);
        if [2, 6].contains(&index) {
            assert_eq!(found, other);
        } else {
            assert_eq!(found.len(), 5, "{found:?}");
            assert!(other.iter().all(|name| !found.contains(name)));
        }
    }
    // The track is named after its sheet, the discs and the game are not.
    let own: Vec<bool> = [1, 2, 3, 4, 5]
        .map(|index| groups.can_own_saves(&entries[index]))
        .to_vec();
    assert_eq!(own, [true, true, true, true, false]);
}

/// Reviewer C B1: a batch Undo that held one game back is never reported
/// as fully undone, from History (by id) nor as a bulk-rename group; the
/// held game is named with why, the other is back, nothing is overwritten.
#[test]
fn a_batch_undo_that_holds_one_game_back_says_partly_undone() {
    let check = |lib: &Lib, why: &str| {
        let nes = lib.root.join("nes");
        assert!(
            why.contains("Partly undone: 1 of 2 games is back."),
            "{why}"
        );
        assert!(
            why.contains("The older save (Quest_X.srm, saved 2026-05-03 10:00 UTC)"),
            "{why}"
        );
        assert!(!why.contains("Undone: every"), "{why}");
        assert!(nes.join("Hero_X.nes").exists() && !nes.join("Hero.nes").exists());
        assert!(nes.join("Quest.nes").exists() && !lib.game.exists());
        assert_eq!(std::fs::read(nes.join("Quest_X.srm")).unwrap(), b"older");
        assert_eq!(std::fs::read(nes.join("Quest.srm")).unwrap(), b"newer");
    };
    // From History, by id.
    let mut lib = Lib::new("Quest_X.nes", Some("nes"));
    let id = two_games_one_held(&mut lib, None);
    let why = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap_err();
    check(&lib, &why);
    // The journal agrees: not fully rolled back, still in History.
    let tx = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    assert!(!tx.is_fully_rolled_back());
    assert_eq!(super::game_rename::games_back(&tx), (1, 2));

    // The engine's own outcome: partly, with the held game as a list item.
    let mut lib = Lib::new("Quest_X.nes", Some("nes"));
    let id = two_games_one_held(&mut lib, None);
    let mut tx = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    let root = PathBuf::from(&tx.source_scan_root);
    let done =
        rollback_organisation_transaction(&mut tx, &lib.journal(), &no_cancel(), &root).unwrap();
    assert!(
        matches!(
            done.rollback.result,
            RollbackResult::PartiallyRolledBack { .. }
        ),
        "{:?}",
        done.rollback.result
    );
    assert_eq!(done.kept_for_retroarch.len(), 1);
    assert_eq!(
        done.kept_for_retroarch[0].game,
        lib.root.join("nes").join("Quest.nes")
    );
    assert_eq!(
        done.kept_for_retroarch[0].in_the_way,
        Some(lib.root.join("nes").join("Quest_X.srm"))
    );

    // As a bulk-rename group.
    let mut lib = Lib::new("Quest_X.nes", Some("nes"));
    let id = two_games_one_held(&mut lib, Some("bulk-held"));
    let why = super::game_rename::undo_rename_group(&lib.journal(), &id, &no_cancel()).unwrap_err();
    check(&lib, &why);

    // Dealt with: Try Undo again finishes it and Quest's newer save comes along.
    let nes = lib.root.join("nes");
    std::fs::rename(nes.join("Quest_X.srm"), lib.temp.path().join("aside.srm")).unwrap();
    super::game_rename::undo_rename_group(&lib.journal(), &id, &no_cancel()).unwrap();
    assert!(lib.game.exists() && nes.join("Hero_X.nes").exists());
    assert_eq!(std::fs::read(nes.join("Quest_X.srm")).unwrap(), b"newer");
}

/// Every file under `dirs`, by full path, with its bytes: names and
/// checksums of the whole library and save folders, not just messages.
fn files_of(dirs: &[&Path]) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for dir in dirs {
        for (name, bytes) in snapshot(dir) {
            out.push((dir.join(name), bytes));
        }
    }
    out
}

/// Quest.nes with its own save Quest.srm, renamed together to Quest (USA).
fn quest_with_its_own_save() -> (Lib, String) {
    let lib = Lib::new("Quest.nes", Some("nes"));
    std::fs::write(lib.root.join("nes").join("Quest.srm"), b"at the rename").unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let id = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
        .unwrap()
        .transaction
        .transaction_id;
    assert!(lib.root.join("nes").join("Quest (USA).srm").exists());
    (lib, id)
}

/// A file of the game that is gone, its save or the game itself: connecting
/// its drive may help, renaming the game again cannot.
#[test]
fn a_held_game_with_a_missing_file_says_what_can_help() {
    for gone in ["Quest (USA).srm", "Quest (USA).nes"] {
        let (lib, id) = quest_with_its_own_save();
        let nes = lib.root.join("nes");
        std::fs::remove_file(nes.join(gone)).unwrap();
        let before = files_of(&[&nes]);
        let why =
            super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap_err();
        assert!(why.contains(gone), "{why}");
        assert!(why.contains("connect it and press Undo again"), "{why}");
        assert!(why.contains("nothing left to do here"), "{why}");
        assert!(!why.contains("rename the game again"), "{why}");
        assert_eq!(files_of(&[&nes]), before, "{why}");
    }
}

/// Reviewer C R1: a held game keeps every file of its own, the save renamed
/// with it included, whatever the reason; nothing of it moves.
#[test]
fn a_held_game_keeps_its_own_renamed_save_for_every_reason() {
    use super::game_rename::TEST_LIVE_LOCATIONS;
    let set = |locations: RetroArchSaveLocations| {
        TEST_LIVE_LOCATIONS.with(|l| *l.borrow_mut() = locations)
    };
    let undo = |lib: &Lib, id: &str| {
        super::game_rename::undo_rename_by_id(&lib.journal(), id, &no_cancel())
    };

    // The search for saves made since fails.
    let (lib, id) = quest_with_its_own_save();
    let nes = lib.root.join("nes");
    let before = files_of(&[&nes]);
    set(RetroArchSaveLocations {
        uncheckable: vec!["/saves/offline".into()],
        ..Default::default()
    });
    let why = undo(&lib, &id);
    set(Default::default());
    let why = why.unwrap_err();
    assert!(why.contains("could not look for saves"), "{why}");
    assert_eq!(files_of(&[&nes]), before, "{why}");

    // A save made since, with another save already at its old name.
    let (lib, id) = quest_with_its_own_save();
    let nes = lib.root.join("nes");
    std::fs::write(nes.join("Quest (USA).state1"), b"since").unwrap();
    std::fs::write(nes.join("Quest.state1"), b"in the way").unwrap();
    let before = files_of(&[&nes]);
    let why = undo(&lib, &id).unwrap_err();
    assert!(super::game_rename::is_save_in_the_way(&why), "{why}");
    assert_eq!(files_of(&[&nes]), before, "{why}");

    // Its own save changed by playing, and another game could own it.
    let (lib, id) = quest_with_its_own_save();
    let nes = lib.root.join("nes");
    std::fs::write(nes.join("Quest (USA).srm"), b"played since").unwrap();
    let twin_dir = nes.join("other");
    std::fs::create_dir_all(&twin_dir).unwrap();
    let twin = twin_dir.join("Quest.nes");
    std::fs::write(&twin, b"another game").unwrap();
    let mut db = crate::Database::open_or_create(lib.temp.path().join("library.sqlite3")).unwrap();
    let folder_id = db.list_source_folders().unwrap()[0].id;
    let archive = crate::Archive::from_path_in_root(&twin, &lib.root).unwrap();
    db.upsert_archive(folder_id, &lib.root, &archive).unwrap();
    let before = files_of(&[&nes]);
    let why = undo(&lib, &id).unwrap_err();
    assert!(why.contains("not certainly this game's"), "{why}");
    assert_eq!(files_of(&[&nes]), before, "{why}");

    // Its own save changed by playing, something at the save's old name.
    let (lib, id) = quest_with_its_own_save();
    let nes = lib.root.join("nes");
    std::fs::write(nes.join("Quest (USA).srm"), b"played since").unwrap();
    std::fs::write(nes.join("Quest.srm"), b"in the way").unwrap();
    let before = files_of(&[&nes]);
    let why = undo(&lib, &id).unwrap_err();
    assert!(super::game_rename::is_save_in_the_way(&why), "{why}");
    assert_eq!(files_of(&[&nes]), before, "{why}");

    // The game file itself changed since the rename.
    let (lib, id) = quest_with_its_own_save();
    let nes = lib.root.join("nes");
    std::fs::write(nes.join("Quest (USA).nes"), b"patched since, longer").unwrap();
    let before = files_of(&[&nes]);
    let why = undo(&lib, &id).unwrap_err();
    assert!(why.contains("has changed since the rename"), "{why}");
    assert_eq!(files_of(&[&nes]), before, "{why}");

    // RetroArch running: nothing at all moves.
    let (lib, id) = quest_with_its_own_save();
    let nes = lib.root.join("nes");
    let before = files_of(&[&nes]);
    set(RetroArchSaveLocations {
        retroarch_running: true,
        ..Default::default()
    });
    let why = undo(&lib, &id);
    set(Default::default());
    assert!(why.is_err());
    assert_eq!(files_of(&[&nes]), before);
}

/// Reviewer C C3 (owner 2026-12-22): the ordinary case. A game whose save
/// was renamed with it and changed by playing since goes back with that
/// save, as it is now, when RetroArch is closed and the save is only this
/// game's; the preview says so first.
#[test]
fn a_save_changed_by_playing_goes_back_with_its_game() {
    let (lib, id) = quest_with_its_own_save();
    let nes = lib.root.join("nes");
    std::fs::write(nes.join("Quest (USA).srm"), b"played since").unwrap();
    std::fs::write(nes.join("Quest (USA).state1"), b"state since").unwrap();
    let tx = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
    assert_eq!(outlook.games, vec![("Quest.nes".to_string(), 2)]);
    assert!(outlook.held.is_empty());
    let said = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap();
    assert!(said.starts_with("Undone"), "{said}");
    assert_eq!(
        files_of(&[&nes]),
        vec![
            (nes.join("Quest.nes"), b"NES\x1a synthetic rom".to_vec()),
            (nes.join("Quest.srm"), b"played since".to_vec()),
            (nes.join("Quest.state1"), b"state since".to_vec()),
        ]
    );
}

/// Reviewer C R1/C4: two discs, one blocked: the whole set stays, one game
/// with one reason, and no file of it (discs, sheets, saves) moves.
#[test]
fn a_disc_set_with_one_blocked_disc_stays_whole_with_its_saves() {
    use super::game_rename::TEST_LIVE_LOCATIONS;
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let saves_dir = lib.temp.path().join("saves");
    std::fs::create_dir_all(&saves_dir).unwrap();
    std::fs::write(saves_dir.join("Final.srm"), b"progress").unwrap();
    std::fs::write(saves_dir.join("Final (Disc 2).srm"), b"disc two").unwrap();
    let locations = RetroArchSaveLocations {
        directories: vec![saves_dir.clone()],
        ..Default::default()
    };
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &locations).unwrap();
    let id = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &locations)
        .unwrap()
        .transaction
        .transaction_id;
    // Disc 2 played since, and something is where its save would go back.
    std::fs::write(saves_dir.join("Final Fantasy (Disc 2).state1"), b"since").unwrap();
    std::fs::write(saves_dir.join("Final (Disc 2).state1"), b"in the way").unwrap();
    let dir = lib.root.join("nes");
    let before = files_of(&[&dir, &saves_dir]);
    TEST_LIVE_LOCATIONS.with(|l| *l.borrow_mut() = locations.clone());
    let tx = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    let outlook = super::game_rename::undo_save_outlook(&tx);
    let why = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel());
    TEST_LIVE_LOCATIONS.with(|l| *l.borrow_mut() = Default::default());
    let outlook = outlook.unwrap();
    assert_eq!(outlook.held.len(), 1, "one game, one reason: {outlook:?}");
    assert!(outlook.games.is_empty(), "{outlook:?}");
    let why = why.unwrap_err();
    assert_eq!(files_of(&[&dir, &saves_dir]), before, "{why}");
}

/// Reviewer C R2: a game still renamed after a retry keeps its Undo. First
/// Undo fails for both games (folder read-only); the retry puts one back
/// while a save blocks the other; reopened from the journal the blocked one
/// is still applied, and once dealt with the last Undo finishes it.
#[test]
fn a_game_held_on_a_retry_keeps_its_undo() {
    use crate::dat::rename_apply::model::{EntryState, TransactionState};
    use std::os::unix::fs::PermissionsExt;
    // Root ignores a read-only folder, so the first Undo would not fail.
    if nix_is_root() {
        return;
    }
    let mut lib = Lib::new("Quest_X.nes", Some("nes"));
    let nes = lib.root.join("nes");
    std::fs::write(nes.join("Quest_X.srm"), b"own save").unwrap();
    let id = two_games_step(&mut lib);
    let original_mode = std::fs::metadata(&nes).unwrap().permissions().mode();
    std::fs::set_permissions(&nes, std::fs::Permissions::from_mode(0o555)).unwrap();
    let first = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel());
    std::fs::set_permissions(&nes, std::fs::Permissions::from_mode(original_mode)).unwrap();
    assert!(first.is_err(), "{first:?}");
    let failed = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    assert!(
        failed
            .entries
            .iter()
            .any(|entry| entry.state == EntryState::RollbackFailed),
        "the first Undo failed file by file: {first:?}"
    );
    // Quest played since, and something sits where that would go back.
    std::fs::write(nes.join("Quest.state1"), b"since").unwrap();
    std::fs::write(nes.join("Quest_X.state1"), b"in the way").unwrap();
    let second = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel());
    let second = second.unwrap_err();
    assert!(second.contains("1 of 2 games is back"), "{second}");
    let reopened = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    assert_eq!(
        reopened.state,
        TransactionState::Applied,
        "Undo stays offered"
    );
    let quest = reopened
        .entries
        .iter()
        .find(|entry| entry.destination_path == nes.join("Quest.nes"))
        .unwrap();
    assert_eq!(quest.state, EntryState::Applied);
    assert!(nes.join("Quest.nes").exists() && nes.join("Hero_X.nes").exists());
    assert_eq!(std::fs::read(nes.join("Quest.srm")).unwrap(), b"own save");
    // Dealt with: the last Undo finishes it, every save with its game.
    std::fs::rename(nes.join("Quest_X.state1"), lib.temp.path().join("aside")).unwrap();
    super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap();
    assert!(lib.game.exists());
    assert_eq!(std::fs::read(nes.join("Quest_X.srm")).unwrap(), b"own save");
    assert_eq!(std::fs::read(nes.join("Quest_X.state1")).unwrap(), b"since");
}

/// Reviewer C: an Undo carrying a save made since AND a played own save,
/// stopped dead at any journal write; after a new start (recovery and Undo
/// again) the game and both saves are together under the old name.
#[test]
fn an_interrupted_undo_with_an_own_and_a_newer_save_ends_together() {
    use crate::dat::rename_apply::seal::{no_stop_at_journal_write, stop_dead_at_journal_write};
    let mut stops = 0;
    for write in 1..=20 {
        let (lib, id) = quest_with_its_own_save();
        let nes = lib.root.join("nes");
        std::fs::write(nes.join("Quest (USA).srm"), b"played since").unwrap();
        std::fs::write(nes.join("Quest (USA).state1"), b"state since").unwrap();
        stop_dead_at_journal_write(write);
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel());
        }))
        .is_err();
        no_stop_at_journal_write();
        if !stopped {
            break;
        }
        stops += 1;
        let (journals, _) = crate::dat::rename_apply::find_recovery_transactions(&lib.journal());
        for mut found in journals {
            crate::dat::rename_apply::reconcile_recovery(&mut found, &lib.journal()).unwrap();
        }
        let again = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel());
        assert!(again.is_ok(), "write {write}: {again:?}");
        assert_eq!(
            files_of(&[&nes]),
            vec![
                (nes.join("Quest.nes"), b"NES\x1a synthetic rom".to_vec()),
                (nes.join("Quest.srm"), b"played since".to_vec()),
                (nes.join("Quest.state1"), b"state since".to_vec()),
            ],
            "write {write}"
        );
    }
    assert!(stops >= 2, "the Undo writes its journal: {stops}");
}

/// Reviewer C on 618cbec1, B1/B2: a disc set whose playlist has no library
/// row is one game, and a save made since under its new name goes back
/// with it (or the set stays whole); never left behind behind "Undone".
#[test]
fn a_set_with_an_unregistered_playlist_brings_its_newer_save_back() {
    use super::game_rename::TEST_LIVE_LOCATIONS;
    let mut lib = Lib::new("other.nes", Some("nes"));
    let dir = lib.root.join("nes");
    // Two library discs; the playlist is only a file.
    for disc in [1, 2] {
        add_disc_file(
            &mut lib,
            &format!("Final (Disc {disc}).cue"),
            &format!(
                "FILE \"Final (Disc {disc}).bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n"
            ),
            Some("psx"),
        );
        std::fs::write(
            dir.join(format!("Final (Disc {disc}).bin")),
            format!("track {disc}"),
        )
        .unwrap();
    }
    let m3u = dir.join("Final.m3u");
    std::fs::write(&m3u, "#EXTM3U\nFinal (Disc 1).cue\nFinal (Disc 2).cue\n").unwrap();
    assert_eq!(lib.id_at(&m3u), None, "the playlist has no library row");
    let saves_dir = lib.temp.path().join("saves");
    std::fs::create_dir_all(&saves_dir).unwrap();
    let locations = RetroArchSaveLocations {
        directories: vec![saves_dir.clone()],
        ..Default::default()
    };
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &locations).unwrap();
    let id = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &locations)
        .unwrap()
        .transaction
        .transaction_id;
    // The player starts the playlist: RetroArch saves under its new name.
    std::fs::write(saves_dir.join("Final Fantasy.srm"), b"since").unwrap();
    std::fs::write(saves_dir.join("Final Fantasy.state1"), b"state since").unwrap();
    TEST_LIVE_LOCATIONS.with(|l| *l.borrow_mut() = locations.clone());
    let tx = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    let outlook = super::game_rename::undo_save_outlook(&tx);
    let (back, total) = super::game_rename::games_back(&tx);
    let said = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel());
    TEST_LIVE_LOCATIONS.with(|l| *l.borrow_mut() = Default::default());
    assert_eq!((back, total), (0, 1), "one game, the set");
    let outlook = outlook.unwrap();
    assert_eq!(
        outlook.games,
        vec![("Final.m3u".to_string(), 2)],
        "{outlook:?}"
    );
    let said = said.unwrap();
    assert!(said.starts_with("Undone"), "{said}");
    assert!(m3u.exists() && !dir.join("Final Fantasy.m3u").exists());
    assert_eq!(
        std::fs::read(saves_dir.join("Final.srm")).unwrap(),
        b"since"
    );
    assert_eq!(
        std::fs::read(saves_dir.join("Final.state1")).unwrap(),
        b"state since"
    );
    assert!(!saves_dir.join("Final Fantasy.srm").exists());
    assert!(!saves_dir.join("Final Fantasy.state1").exists());
}

/// Reviewer C on 618cbec1, B3: a changed game WITHOUT saves is refused on
/// its own; the game with a save in the same batch still goes back with it.
#[test]
fn a_changed_game_without_saves_does_not_hold_back_one_with_saves() {
    let mut lib = Lib::new("Quest_X.nes", Some("nes"));
    let nes = lib.root.join("nes");
    std::fs::write(nes.join("Quest_X.srm"), b"own save").unwrap();
    let id = two_games_step(&mut lib);
    std::fs::write(nes.join("Hero.nes"), b"patched since, longer").unwrap();
    let said = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel());
    assert!(lib.game.exists(), "{said:?}");
    assert_eq!(std::fs::read(nes.join("Quest_X.srm")).unwrap(), b"own save");
    assert!(!nes.join("Quest.nes").exists() && !nes.join("Quest.srm").exists());
    assert_eq!(
        std::fs::read(nes.join("Hero.nes")).unwrap(),
        b"patched since, longer",
        "the changed game stays as it is"
    );
    let said = said.unwrap_err();
    assert!(!said.contains("separate the game from its saves"), "{said}");
    // Reviewer C N1: after this Undo that did not finish, each game can still
    // be renamed by hand: Hero back to its old name, Quest to a new one.
    let found = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    assert_eq!(
        super::game_rename::unfinished_rename_paths(&found),
        None,
        "each game is in one place: {:?}",
        found.entries.iter().map(|e| e.state).collect::<Vec<_>>()
    );
    let folder = lib.db.list_source_folders().unwrap()[0].id;
    let archive = crate::Archive::from_path_in_root(nes.join("Hero.nes"), &lib.root).unwrap();
    lib.db.upsert_archive(folder, &lib.root, &archive).unwrap();
    let hero = preview_game_rename(&lib.db, &nes.join("Hero.nes"), "Hero_X", 1, &none()).unwrap();
    super::game_rename::refuse_if_unfinished_rename(&hero, &lib.journal()).unwrap();
    apply_game_rename(&hero, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    assert_eq!(
        std::fs::read(nes.join("Hero_X.nes")).unwrap(),
        b"patched since, longer"
    );
    let quest = preview_game_rename(&lib.db, &lib.game, "Quest Two", 1, &none()).unwrap();
    super::game_rename::refuse_if_unfinished_rename(&quest, &lib.journal()).unwrap();
    apply_game_rename(&quest, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    assert_eq!(
        std::fs::read(nes.join("Quest Two.srm")).unwrap(),
        b"own save"
    );
}

/// Reviewer C N2: a set moved by Folder platform check (a cue and three
/// bins, each bin a companion of the cue, no disc-set mark) is ONE game.
#[test]
fn a_cue_with_three_bins_moved_together_counts_as_one_game() {
    use crate::dat::rename_apply::model::{EntryState, RenameTransaction};
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, name).unwrap();
        path
    };
    let cue = file("Game.cue");
    let mut entries = vec![serde_json::json!({
        "source_path": cue,
        "destination_path": dir.path().join("psx").join("Game.cue"),
        "original_basename": "Game.cue",
        "proposed_basename": "Game.cue",
        "identity": crate::dat::rename_apply::identity::capture_identity(&cue).unwrap(),
        "state": "applied",
    })];
    for track in 1..=3 {
        let bin = file(&format!("Game (Track {track}).bin"));
        entries.push(serde_json::json!({
            "source_path": bin,
            "destination_path": dir.path().join("psx").join(format!("Game (Track {track}).bin")),
            "original_basename": format!("Game (Track {track}).bin"),
            "proposed_basename": format!("Game (Track {track}).bin"),
            "identity": crate::dat::rename_apply::identity::capture_identity(&bin).unwrap(),
            "state": "applied",
            crate::database::organisation_paths::COMPANION_KEY: {"lead": cue},
        }));
    }
    let mut transaction: RenameTransaction = serde_json::from_value(serde_json::json!({
        "transaction_id": "folder-check",
        "plan_generation": 0,
        "created_at_unix": 0,
        "source_scan_root": dir.path(),
        "state": "applied",
        "entries": entries,
    }))
    .unwrap();
    assert_eq!(super::game_rename::games_back(&transaction), (0, 1));
    for entry in &mut transaction.entries {
        entry.state = EntryState::RolledBack;
    }
    assert_eq!(super::game_rename::games_back(&transaction), (1, 1));
}

/// What this shows: a journal this branch writes for a one-game rename uses
/// only keys that dev.10.5 (f858b014) writes too (the list is read from
/// f858b014's source: model.rs and APPROVAL_SURFACE_KEY), and its Undo with
/// a save played since brings the game and that save back. It does NOT prove
/// that a journal written by dev.10.5's own code undoes: no journal from
/// f858b014's code is stored here, and dev.10.5 was not started.
#[test]
fn a_journal_with_only_dev_10_5_keys_undoes_with_its_played_save() {
    const DEV_10_5_KEYS: &[&str] = &[
        // RenameTransaction at f858b014
        "transaction_id",
        "plan_generation",
        "classifier_version",
        "created_at_unix",
        "source_scan_root",
        "state",
        "entries",
        "created_directories",
        "mode",
        "seal",
        // TransactionEntry at f858b014
        "source_path",
        "destination_path",
        "original_basename",
        "proposed_basename",
        "identity",
        "operation",
        "preflight_passed",
        "preflight_failures",
        "failure_reason",
        "applied_at_unix",
        "rolled_back_at_unix",
        // keys f858b014 puts in an entry's open map
        "organisation_catalogue_v1",
        "organisation_retroarch_save_v1",
        // APPROVAL_SURFACE_KEY at f858b014 (game_rename.rs:119)
        "emuwiz_rename_approved_by_v1",
    ];
    let (lib, id) = quest_with_its_own_save();
    let path = crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut keys: Vec<String> = json.as_object().unwrap().keys().cloned().collect();
    for entry in json["entries"].as_array().unwrap() {
        keys.extend(entry.as_object().unwrap().keys().cloned());
    }
    keys.sort();
    keys.dedup();
    let newer: Vec<&String> = keys
        .iter()
        .filter(|key| !DEV_10_5_KEYS.contains(&key.as_str()))
        .collect();
    assert!(
        newer.is_empty(),
        "keys dev.10.5 does not write: {newer:?} (all: {keys:?})"
    );
    let nes = lib.root.join("nes");
    std::fs::write(nes.join("Quest (USA).srm"), b"played since").unwrap();
    super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap();
    assert_eq!(
        files_of(&[&nes]),
        vec![
            (nes.join("Quest.nes"), b"NES\x1a synthetic rom".to_vec()),
            (nes.join("Quest.srm"), b"played since".to_vec()),
        ]
    );
}

/// Reviewer C on 618cbec1, B4: a game an Undo keeps holding is never a dead
/// end. The reason says how to give it its old name now, and renaming it
/// again is allowed (its played save goes with it).
#[test]
fn a_held_game_can_still_be_renamed_back() {
    let mut lib = Lib::new("Quest_X.nes", Some("nes"));
    let nes = lib.root.join("nes");
    std::fs::write(nes.join("Quest_X.srm"), b"own save").unwrap();
    let id = two_games_step(&mut lib);
    // Quest's ROM was patched since: Undo holds it, Hero goes back.
    std::fs::write(nes.join("Quest.nes"), b"patched since, longer").unwrap();
    let why = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap_err();
    assert!(why.contains("1 of 2 games is back"), "{why}");
    assert!(why.contains("rename the game again"), "{why}");
    assert!(nes.join("Hero_X.nes").exists());
    let found = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    assert!(
        !super::game_rename::is_unfinished_rename(&found),
        "not a dead end"
    );
    // The library notices the patched file (as a refresh does).
    let folder = lib.db.list_source_folders().unwrap()[0].id;
    let archive = crate::Archive::from_path_in_root(nes.join("Quest.nes"), &lib.root).unwrap();
    lib.db.upsert_archive(folder, &lib.root, &archive).unwrap();
    let preview =
        preview_game_rename(&lib.db, &nes.join("Quest.nes"), "Quest_X", 1, &none()).unwrap();
    super::game_rename::refuse_if_unfinished_rename(&preview, &lib.journal()).unwrap();
    apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    assert_eq!(
        std::fs::read(nes.join("Quest_X.nes")).unwrap(),
        b"patched since, longer"
    );
    assert_eq!(std::fs::read(nes.join("Quest_X.srm")).unwrap(), b"own save");
}

/// Reviewer C B3: when the search for saves made since fails, Undo never
/// carries on as if there were none: the game stays, with why.
#[test]
fn an_undo_that_cannot_search_for_newer_saves_keeps_the_game() {
    use super::game_rename::TEST_LIVE_LOCATIONS;
    let lib = Lib::new("Quest.nes", Some("nes"));
    let nes = lib.root.join("nes");
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let id = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
        .unwrap()
        .transaction
        .transaction_id;
    TEST_LIVE_LOCATIONS.with(|l| {
        *l.borrow_mut() = RetroArchSaveLocations {
            uncheckable: vec!["/saves/offline".into()],
            ..Default::default()
        }
    });
    let why = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel());
    TEST_LIVE_LOCATIONS.with(|l| *l.borrow_mut() = Default::default());
    let why = why.unwrap_err();
    assert!(why.contains("could not look for saves made since"), "{why}");
    assert!(nes.join("Quest (USA).nes").exists() && !lib.game.exists());
    // Reachable again: the same Undo finishes.
    super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap();
    assert!(lib.game.exists());
}

/// Reviewer C B3 (second half): a retry after a failed Undo looks for saves
/// made since too, so a newer save is never left behind by the retry.
#[test]
fn a_retry_after_a_failed_undo_still_brings_the_newer_save() {
    let lib = Lib::new("Quest.nes", Some("nes"));
    let nes = lib.root.join("nes");
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let id = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
        .unwrap()
        .transaction
        .transaction_id;
    std::fs::write(nes.join("Quest (USA).srm"), b"newer").unwrap();
    let mut tx = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    for entry in &mut tx.entries {
        entry.state = crate::dat::rename_apply::model::EntryState::RollbackFailed;
    }
    let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
    assert_eq!(outlook.games, vec![("Quest.nes".to_string(), 1)]);
}

/// Reviewer C M4: "older" only when the times show it; otherwise "another
/// save", both with their times, and the advice is about that save only.
#[test]
fn a_save_in_the_way_is_called_older_only_when_it_is() {
    let lib = Lib::new("Quest.nes", Some("nes"));
    let nes = lib.root.join("nes");
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let id = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
        .unwrap()
        .transaction
        .transaction_id;
    std::fs::write(nes.join("Quest (USA).srm"), b"played since").unwrap();
    saved_at(&nes.join("Quest (USA).srm"), MAY_3);
    std::fs::write(nes.join("Quest.srm"), b"written later").unwrap();
    let why = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap_err();
    assert!(
        why.starts_with(super::game_rename::UNDO_ANOTHER_SAVE_IN_THE_WAY),
        "{why}"
    );
    assert!(why.contains("Another save (Quest.srm, saved "), "{why}");
    assert!(
        why.contains("newer save (Quest (USA).srm, saved 2026-05-03 10:00 UTC)"),
        "{why}"
    );
    assert!(why.contains("Move or rename Quest.srm,"), "{why}");
    assert!(!why.contains("Move or rename Quest (USA).srm"), "{why}");
    assert!(super::game_rename::is_save_in_the_way(&why));
    assert_eq!(
        std::fs::read(nes.join("Quest.srm")).unwrap(),
        b"written later"
    );
}

/// ORACLE point 1: EmuWiz stops dead before each journal write of an Undo
/// that carries a newer save; after Recover and Undo again the game and its
/// save are always together under the old name, the save unchanged.
#[test]
fn a_carrying_undo_stopped_at_any_write_ends_with_game_and_save_together() {
    use crate::dat::rename_apply::seal::{no_stop_at_journal_write, stop_dead_at_journal_write};
    let mut stops = 0;
    for write in 1..=20 {
        let lib = Lib::new("Quest.nes", Some("nes"));
        let nes = lib.root.join("nes");
        let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
        let id = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
            .unwrap()
            .transaction
            .transaction_id;
        std::fs::write(nes.join("Quest (USA).srm"), b"newer").unwrap();
        stop_dead_at_journal_write(write);
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel());
        }))
        .is_err();
        no_stop_at_journal_write();
        if !stopped {
            break;
        }
        stops += 1;
        let (journals, _) = crate::dat::rename_apply::find_recovery_transactions(&lib.journal());
        for mut found in journals {
            crate::dat::rename_apply::reconcile_recovery(&mut found, &lib.journal()).unwrap();
        }
        // Wherever it stopped, Undo again finishes it: both under the old
        // name, nothing lost.
        let again = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel());
        assert!(again.is_ok(), "write {write}: {again:?}");
        assert!(
            lib.game.exists() && !nes.join("Quest (USA).nes").exists(),
            "write {write}"
        );
        assert_eq!(
            std::fs::read(nes.join("Quest.srm")).unwrap(),
            b"newer",
            "write {write}"
        );
        assert!(!nes.join("Quest (USA).srm").exists(), "write {write}");
    }
    assert!(stops >= 2, "the carrying Undo writes its journal: {stops}");
}

/// ORACLE point 4: whether RetroArch is running is read when the Undo runs,
/// not taken from an earlier look: running then, the newer save is not moved
/// and the game keeps its new name, both files kept.
#[test]
fn a_newer_save_is_never_carried_while_retroarch_runs() {
    use super::game_rename::TEST_LIVE_LOCATIONS;
    let lib = Lib::new("Quest.nes", Some("nes"));
    let nes = lib.root.join("nes");
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let id = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
        .unwrap()
        .transaction
        .transaction_id;
    std::fs::write(nes.join("Quest (USA).srm"), b"newer").unwrap();
    TEST_LIVE_LOCATIONS.with(|l| {
        *l.borrow_mut() = RetroArchSaveLocations {
            retroarch_running: true,
            ..Default::default()
        }
    });
    let why = super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel());
    TEST_LIVE_LOCATIONS.with(|l| *l.borrow_mut() = Default::default());
    let why = why.unwrap_err();
    assert!(why.contains("RetroArch is running"), "{why}");
    assert!(nes.join("Quest (USA).nes").exists());
    assert_eq!(
        std::fs::read(nes.join("Quest (USA).srm")).unwrap(),
        b"newer"
    );
    assert!(!nes.join("Quest.srm").exists());
}

#[test]
fn a_7z_or_rar_or_a_part_of_one_keeps_its_file_name_in_a_typed_rename() {
    for file in [
        "Old.7z",
        "Old.RAR",
        "Old.part1.rar",
        "Old.r00",
        "Old.7z.001",
    ] {
        // A part the library never takes in as an archive is covered by the
        // name rule alone.
        let Some(lib) = Lib::try_new(file, Some("nes")) else {
            assert!(
                crate::dat::rename_policy::keeps_its_name_by_name(Path::new(file)).is_some(),
                "{file}"
            );
            continue;
        };
        let error = preview_game_rename(&lib.db, &lib.game, "New Name (USA)", 1, &none())
            .map(|_| ())
            .unwrap_err();
        assert!(error.contains("the file keeps its name"), "{file}: {error}");
        assert!(lib.game.exists(), "{file}");
    }
}

#[test]
fn a_7z_under_another_name_is_refused_with_the_reason_and_nothing_moves() {
    // The name says nothing; the content is a 7z: the one-game preview reads
    // the first bytes and refuses with the real reason (Apply asks again).
    let lib = Lib::new("Lies.nes", Some("nes"));
    std::fs::write(&lib.game, [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C, 0, 0]).unwrap();
    let error = preview_game_rename(&lib.db, &lib.game, "New Name (USA)", 1, &none())
        .map(|_| ())
        .unwrap_err();
    assert!(
        error.contains(crate::dat::rename_policy::KEEPS_ITS_NAME_WHY),
        "{error}"
    );
    assert!(lib.game.exists());
    assert!(!lib.root.join("nes").join("New Name (USA).nes").exists());
}

/// A save-entry binding of a real rename in `lib` (for a hand-made journal).
fn binding_of(lib: &Lib) -> serde_json::Value {
    let preview = preview_game_rename(&lib.db, &lib.game, "Bound (USA)", 1, &none()).unwrap();
    let id = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
        .unwrap()
        .transaction
        .transaction_id;
    let journal = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    journal.entries[0].unknown["organisation_catalogue_v1"].clone()
}

/// Reviewer C B1 (f4494845): a set moved by Folder platform check carries
/// only COMPANION_KEY (lead = the playlist). Disc 1, played directly, got a
/// save at the new place: Undo carries it back with the set. With another
/// save in the way the WHOLE set is held, not Disc 1 alone.
#[test]
fn a_set_moved_by_folder_check_takes_the_save_of_a_disc_played_directly() {
    use crate::dat::rename_apply::model::RenameTransaction;
    let lib = Lib::new("Other.nes", Some("nes"));
    let binding = binding_of(&lib);
    let old = lib.root.join("psx-old");
    let new = lib.root.join("psx");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    let names = [
        "Game.m3u",
        "Game (Disc 1).cue",
        "Game (Disc 1).bin",
        "Game (Disc 2).cue",
        "Game (Disc 2).bin",
    ];
    for name in names {
        let text = match name {
            "Game.m3u" => "Game (Disc 1).cue\nGame (Disc 2).cue\n".to_string(),
            cue if cue.ends_with(".cue") => format!(
                "FILE \"{}.bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n",
                cue.trim_end_matches(".cue")
            ),
            bin => format!("track data of {bin}"),
        };
        std::fs::write(new.join(name), text).unwrap();
    }
    let lead = old.join("Game.m3u");
    let entries: Vec<serde_json::Value> = names
        .iter()
        .map(|name| {
            let mut entry = serde_json::json!({
                "source_path": old.join(name),
                "destination_path": new.join(name),
                "original_basename": name,
                "proposed_basename": name,
                "identity": crate::dat::rename_apply::identity::capture_identity(&new.join(name)).unwrap(),
                "state": "applied",
                "organisation_catalogue_v1": binding,
            });
            if *name != "Game.m3u" {
                entry[crate::database::organisation_paths::COMPANION_KEY] =
                    serde_json::json!({"lead": lead});
            }
            entry
        })
        .collect();
    let transaction: RenameTransaction = serde_json::from_value(serde_json::json!({
        "transaction_id": "folder-check-set",
        "plan_generation": 0,
        "created_at_unix": 0,
        "source_scan_root": lib.root,
        "state": "applied",
        "entries": entries,
    }))
    .unwrap();
    assert_eq!(super::game_rename::games_back(&transaction), (0, 1));

    // Played directly since the move: Disc 1's save is carried back.
    std::fs::write(new.join("Game (Disc 1).srm"), b"played disc 1").unwrap();
    let found = super::game_rename::first_save_on_undo(&transaction, &none()).unwrap();
    assert!(found.held.is_empty(), "{:?}", found.held);
    let carried: Vec<_> = found
        .carry
        .iter()
        .map(|e| (e.source_path.clone(), e.destination_path.clone()))
        .collect();
    assert_eq!(
        carried,
        vec![(old.join("Game (Disc 1).srm"), new.join("Game (Disc 1).srm"))]
    );

    // The same after the drive got another number.
    let mut then = transaction.clone();
    let mut proven = false;
    for entry in &mut then.entries {
        proven |= crate::dat::rename_apply::drive_number::testing::record_another_number(entry, 1);
    }
    let now = crate::dat::rename_apply::with_numbers_now(&then);
    let found = super::game_rename::first_save_on_undo(&now, &none()).unwrap();
    assert_eq!(found.carry.len(), 1, "{:?}", found.held);
    let same = now
        .entries
        .iter()
        .zip(&transaction.entries)
        .all(|(now, moved)| now.identity.dev == moved.identity.dev);
    assert_eq!(same, proven, "every file of the set goes by the one record");

    // Another save in the way at the old place: the whole set is held.
    std::fs::write(old.join("Game (Disc 1).srm"), b"another save").unwrap();
    let found = super::game_rename::first_save_on_undo(&transaction, &none()).unwrap();
    assert_eq!(
        found.held.len(),
        1,
        "one reason for the set: {:?}",
        found.held
    );
    let kept: Vec<_> = found.keep.iter().cloned().collect();
    let mut every: Vec<_> = names.iter().map(|name| new.join(name)).collect();
    every.sort();
    assert!(
        every.iter().all(|path| kept.contains(path)),
        "every file of the set stays: {kept:?}"
    );
    assert!(found.carry.is_empty());

    // Reviewer C B1a: an earlier Undo stopped halfway after recording Disc
    // 1's save (Applied in the journal, the set not back). Disc 2 is played
    // since and another save lies at its old place: the set is held, and
    // Disc 1's recorded save stays with it (it never goes back alone).
    std::fs::remove_file(old.join("Game (Disc 1).srm")).unwrap();
    let mut halfway = transaction.clone();
    halfway.entries.push(
        serde_json::from_value(serde_json::json!({
            "source_path": old.join("Game (Disc 1).srm"),
            "destination_path": new.join("Game (Disc 1).srm"),
            "original_basename": "Game (Disc 1).srm",
            "proposed_basename": "Game (Disc 1).srm",
            "identity": crate::dat::rename_apply::identity::capture_identity(&new.join("Game (Disc 1).srm")).unwrap(),
            "state": "applied",
            crate::database::organisation_paths::SAVE_KEY: {"game": old.join("Game (Disc 1).cue")},
        }))
        .unwrap(),
    );
    std::fs::write(new.join("Game (Disc 2).srm"), b"played disc 2").unwrap();
    std::fs::write(old.join("Game (Disc 2).srm"), b"another save").unwrap();
    let found = super::game_rename::first_save_on_undo(&halfway, &none()).unwrap();
    assert_eq!(found.held.len(), 1, "{:?}", found.held);
    assert!(
        found.keep.contains(&new.join("Game (Disc 1).srm")),
        "Disc 1's recorded save stays with its set: {:?}",
        found.keep
    );
    assert!(every.iter().all(|path| found.keep.contains(path)));
}

/// Reviewer C R1: a held 7z is not told to rename the game again (a 7z or
/// RAR is never renamed by hand); it is told that Undo stays available.
#[test]
fn a_held_7z_is_told_undo_stays_available_not_to_rename_it() {
    use crate::dat::rename_apply::model::RenameTransaction;
    let dir = tempfile::tempdir().unwrap();
    let game = dir.path().join("New.7z");
    let save = dir.path().join("New.srm");
    std::fs::write(&game, [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C, 0, 1]).unwrap();
    std::fs::write(&save, b"save").unwrap();
    let entry = |from: &str, to: &Path, extra: serde_json::Value| {
        let mut entry = serde_json::json!({
            "source_path": dir.path().join(from),
            "destination_path": to,
            "original_basename": from,
            "proposed_basename": to.file_name().unwrap().to_string_lossy(),
            "identity": crate::dat::rename_apply::identity::capture_identity(to).unwrap(),
            "state": "applied",
        });
        if let serde_json::Value::Object(map) = extra {
            entry.as_object_mut().unwrap().extend(map);
        }
        entry
    };
    let transaction: RenameTransaction = serde_json::from_value(serde_json::json!({
        "transaction_id": "dev105-7z",
        "plan_generation": 0,
        "created_at_unix": 0,
        "source_scan_root": dir.path(),
        "state": "applied",
        "entries": [
            entry("Old.7z", &game, serde_json::json!({})),
            entry("Old.srm", &save, serde_json::json!({
                "organisation_retroarch_save_v1": {"game": dir.path().join("Old.7z")}
            })),
        ],
    }))
    .unwrap();
    // The archive changed since the rename: the game is held with its save.
    std::fs::write(&game, [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C, 0, 2, 9]).unwrap();
    let found = super::game_rename::first_save_on_undo(&transaction, &none()).unwrap();
    assert_eq!(found.held.len(), 1);
    let why = &found.held[0].reason;
    assert!(why.contains("Undo stays available"), "{why}");
    assert!(!why.contains("rename the game again"), "{why}");
}

/// Owner rule (ORACLE 2026-12-23): a configured save folder whose drive is
/// away refuses the rename, with where it is set; one on this computer's own
/// disk that was never created does not. Made-up drive tables only.
#[test]
fn a_save_folder_on_a_drive_that_is_away_refuses_the_rename() {
    use super::game_rename::SaveDriveView;
    // Missing under /mnt: the drive is away.
    let (_home, env) =
        retroarch_home("savefile_directory = \"/mnt/emuwiz-made-up-drive-not-there/saves\"\n");
    let found = RetroArchSaveLocations::discover_with_drives(&env, &SaveDriveView::default());
    assert_eq!(found.unavailable.len(), 1, "{found:?}");
    let why = super::game_rename::find_retroarch_saves(Path::new("/games/Zelda.nes"), &found)
        .unwrap_err();
    assert!(
        why.contains("Your save folder /mnt/emuwiz-made-up-drive-not-there/saves is not available (is its drive connected?)")
            && why.contains("Nothing was renamed")
            && why.contains("savefile_directory in "),
        "{why}"
    );

    // A drive the (made-up) table lists that is not mounted: its empty
    // mount point folder, and a folder missing below it, are both away.
    let (home, env) = retroarch_home(
        "savefile_directory = \"~/drive\"\nsavestate_directory = \"~/drive/states\"\n",
    );
    let drive = home.path().join("drive");
    std::fs::create_dir_all(&drive).unwrap();
    let table = SaveDriveView {
        listed: vec![PathBuf::from("/"), drive.clone()],
        mounted: vec![PathBuf::from("/")],
    };
    let found = RetroArchSaveLocations::discover_with_drives(&env, &table);
    let away: Vec<_> = found.unavailable.iter().map(|u| u.folder.clone()).collect();
    assert_eq!(away, vec![drive.clone(), drive.join("states")], "{found:?}");
    // Mounted now: an ordinary folder again.
    let mounted = SaveDriveView {
        mounted: vec![PathBuf::from("/"), drive.clone()],
        ..table
    };
    let found = RetroArchSaveLocations::discover_with_drives(&env, &mounted);
    assert!(found.unavailable.is_empty(), "{found:?}");
    assert_eq!(found.directories, vec![drive.clone()]);

    // Never created on this computer's own disk: nothing there, no refusal.
    let (_home, env) = retroarch_home("savefile_directory = \"~/never-made\"\n");
    let found = RetroArchSaveLocations::discover_with_drives(&env, &SaveDriveView::default());
    assert!(
        found.unavailable.is_empty() && found.uncheckable.is_empty(),
        "{found:?}"
    );
}

/// A Bulk Rename with a save folder whose drive is away renames none of the
/// games whose saves could be there (with RetroArch's one save folder, that
/// is every game), each with the reason; nothing moves.
#[test]
fn a_bulk_rename_with_a_save_drive_away_renames_nothing() {
    let lib = Lib::new("Zelda.nes", Some("nes"));
    let locations = RetroArchSaveLocations {
        unavailable: vec![super::game_rename::UnavailableSaveFolder {
            folder: PathBuf::from("/mnt/made-up/saves"),
            setting: "savefile_directory in /made-up/retroarch.cfg".into(),
            no_answer: false,
            kind: super::game_rename::FolderKind::Saves,
        }],
        ..Default::default()
    };
    let error = preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &locations)
        .map(|_| ())
        .unwrap_err();
    assert!(
        error.contains("is not available (is its drive connected?)"),
        "{error}"
    );
    assert!(lib.game.exists());
    assert!(!lib.root.join("nes").join("Zelda (USA).nes").exists());
}

/// Follow-ups (ORACLE 2026-12-24): RetroArch's own settings folder is not
/// called "your save folder"; a move's refusal says "Nothing was moved",
/// also when a listed save folder is gone by the move.
#[cfg(unix)]
#[test]
fn a_refused_folder_is_called_what_it_is_and_a_move_says_moved() {
    use super::game_rename::{
        AwayFor, FolderKind, UnavailableSaveFolder, find_retroarch_saves_for_move,
        save_drive_away_refusal,
    };
    let settings = [UnavailableSaveFolder {
        folder: PathBuf::from("/home/user/.config/retroarch"),
        setting: "RetroArch's settings folder".into(),
        no_answer: true,
        kind: FolderKind::Settings,
    }];
    let why = save_drive_away_refusal(&settings, AwayFor::Rename);
    assert!(
        why.contains(
            "could not look into RetroArch's settings folder /home/user/.config/retroarch"
        ),
        "{why}"
    );
    assert!(!why.contains("save folder"), "{why}");
    let zelda = Path::new("/games/Zelda.nes");
    let away = RetroArchSaveLocations {
        unavailable: settings.to_vec(),
        ..Default::default()
    };
    let moved = find_retroarch_saves_for_move(zelda, &away).unwrap_err();
    assert!(moved.contains("Nothing was moved"), "{moved}");
    let renamed = super::game_rename::find_retroarch_saves(zelda, &away).unwrap_err();
    assert!(renamed.contains("Nothing was renamed"), "{renamed}");
    // A listed save folder gone by the move.
    let dir = tempfile::tempdir().unwrap();
    let gone = RetroArchSaveLocations {
        directories: vec![dir.path().join("gone")],
        ..Default::default()
    };
    let moved = find_retroarch_saves_for_move(zelda, &gone).unwrap_err();
    assert!(
        moved.contains("is not available") && moved.contains("Nothing was moved"),
        "{moved}"
    );
}

/// ORACLE (2026-12-24): a folder simply never made on this computer's own
/// disk is "not there", told by the disk itself, without starting a reader.
/// Before, every such look asked the reader program; with none that could
/// start (here: a reader program that does not exist; for a player, the
/// readers' cap reached) the folder became "no answer" and every rename was
/// refused for a save folder that was never created. A folder EmuWiz may not
/// read still has no answer.
#[cfg(unix)]
#[test]
fn a_folder_never_made_on_this_disk_is_not_there_without_asking_a_reader() {
    use super::game_rename::{SaveDriveView, resolve_links};
    use crate::source_availability::{Bounded, SourceProber};
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let no_reader =
        SourceProber::new(dir.path().join("no such program"), Vec::new()).with_own_ledger();
    let missing = dir.path().join("never-made/saves");
    assert!(
        matches!(no_reader.stat_bounded(&missing, false), Bounded::Absent),
        "a missing folder on this disk is not there"
    );
    assert!(matches!(
        no_reader.list_bounded(&missing, 10),
        Bounded::Absent
    ));
    assert!(matches!(
        no_reader.read_link_bounded(&missing.join("link")),
        Bounded::Absent
    ));
    let real = std::fs::canonicalize(dir.path()).unwrap();
    assert_eq!(
        resolve_links(&no_reader, &missing),
        Some(real.join("never-made/saves"))
    );

    // A home without RetroArch's folders: nothing is unavailable.
    let (_home, env) = retroarch_home("savefile_directory = \"~/never-made/saves\"\n");
    let found = RetroArchSaveLocations::discover_with_drives(&env, &SaveDriveView::default());
    assert!(found.unavailable.is_empty(), "{found:?}");

    // A folder EmuWiz may not read stays "no answer".
    let locked = dir.path().join("locked");
    std::fs::create_dir_all(locked.join("saves")).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let readable = std::fs::read_dir(&locked).is_ok();
    let looked = resolve_links(&no_reader, &locked.join("saves"));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !readable {
        assert_eq!(looked, None, "a folder that cannot be read has no answer");
    }
}

/// ORACLE (2026-12-24): a save folder that is not there and one that did not
/// answer or could not be read both refuse, but they are told apart. Only the
/// first asks whether a drive is connected; the second says EmuWiz could not
/// look into it just now and to try again. Rename, move and Undo alike.
#[cfg(unix)]
#[test]
fn a_save_folder_not_there_and_one_that_cannot_be_read_are_told_apart() {
    use super::game_rename::{
        AwayFor, SaveDriveView, save_drive_away_on_undo, save_drive_away_refusal,
    };
    use crate::emulator_environment::retroarch::SaveDirectoryStatus as S;
    use std::os::unix::fs::PermissionsExt;
    let zelda = Path::new("/games/Zelda.nes");

    // Not there: a drive that is away.
    let (_home, env) =
        retroarch_home("savefile_directory = \"/mnt/emuwiz-made-up-drive-not-there/saves\"\n");
    let found = RetroArchSaveLocations::discover_with_drives(&env, &SaveDriveView::default());
    assert_eq!(found.unavailable.len(), 1, "{found:?}");
    assert!(!found.unavailable[0].no_answer, "{found:?}");
    let refused = super::game_rename::find_retroarch_saves(zelda, &found).unwrap_err();
    assert!(
        refused.contains("is not available (is its drive connected?)"),
        "{refused}"
    );
    assert!(refused.contains("Nothing was renamed"), "{refused}");
    assert!(!refused.contains("could not look into"), "{refused}");

    // Could not be read: a folder in the home folder EmuWiz may not enter.
    let (home, env) = retroarch_home("savefile_directory = \"~/locked/saves\"\n");
    let locked = home.path().join("locked");
    std::fs::create_dir_all(locked.join("saves")).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&locked).is_ok() {
        // Running as root: a folder without permission can still be read.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("skipped the unreadable-folder half: permissions do not apply here");
    } else {
        let found = RetroArchSaveLocations::discover_with_drives(&env, &SaveDriveView::default());
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(found.unavailable.len(), 1, "{found:?}");
        assert!(found.unavailable[0].no_answer, "{found:?}");
        let refused = super::game_rename::find_retroarch_saves(zelda, &found).unwrap_err();
        assert!(
            refused.contains("EmuWiz could not look into your save folder")
                && refused.contains("just now")
                && refused.contains("Nothing was renamed")
                && refused.contains("Try again in a moment."),
            "{refused}"
        );
        // Follow-up (a): a folder EmuWiz may never read is not "try again"
        // for ever: the setting is named, with what to check.
        assert!(
            refused.contains(
                "If this keeps happening, check that EmuWiz may read it, or change the folder in RetroArch (savefile_directory in "
            ),
            "{refused}"
        );
        assert!(!refused.contains("drive connected"), "{refused}");
    }

    // The words for a move and an Undo, each kind.
    let folder = |path: &str, no_answer| super::game_rename::UnavailableSaveFolder {
        folder: PathBuf::from(path),
        setting: "savefile_directory in retroarch.cfg".into(),
        no_answer,
        kind: super::game_rename::FolderKind::Saves,
    };
    let quiet = [folder("/home/user/saves", true)];
    let moved = save_drive_away_refusal(&quiet, AwayFor::Move);
    assert!(moved.contains("could not look into") && moved.contains("Nothing was moved"));
    assert!(!moved.contains("drive connected") && !moved.contains("gone for good"));
    let undo = save_drive_away_on_undo(&quiet, false);
    assert!(undo.contains("could not look into") && undo.contains("Press Undo again in a moment."));
    assert!(!undo.contains("Connect the drive"), "{undo}");
    let gone = [folder("/media/user/saves", false)];
    let undo = save_drive_away_on_undo(&gone, false);
    assert!(undo.contains("is its drive connected?") && undo.contains("Connect the drive"));
    // Both at once: each named under its own sentence.
    let both = save_drive_away_refusal(
        &[
            folder("/media/user/saves", false),
            folder("/home/user/states", true),
        ],
        AwayFor::Rename,
    );
    assert!(
        both.contains("Your save folder /media/user/saves is not available"),
        "{both}"
    );
    assert!(
        both.contains("could not look into your save folder /home/user/states"),
        "{both}"
    );

    // Which kind the drive table gives: not there, or no answer.
    let view = SaveDriveView {
        listed: vec![PathBuf::from("/var/mnt/data")],
        mounted: vec![PathBuf::from("/")],
    };
    assert_eq!(
        view.trouble(Path::new("/mnt/disk/saves"), S::Missing),
        Some(false)
    );
    assert_eq!(
        view.trouble(Path::new("/mnt/disk/saves"), S::Uncheckable),
        Some(true)
    );
    assert_eq!(
        view.trouble(Path::new("/var/mnt/data/saves"), S::Uncheckable),
        Some(false)
    );
    assert_eq!(
        view.trouble(Path::new("/home/user/saves"), S::Missing),
        None
    );
}

/// Reviewer C B1 and ORACLE point 2: links are followed before a save
/// folder is judged. A folder reached through a link to a drive that is
/// away refuses; a folder whose own link leads there refuses too (as
/// uncheckable); a link that resolves onto this computer's disk does not.
#[cfg(unix)]
#[test]
fn a_save_folder_through_a_link_is_judged_where_the_link_leads() {
    use super::game_rename::{SaveDriveView, resolve_links};
    let away_drive = "/mnt/emuwiz-made-up-drive-not-there";
    // A parent link to the away drive.
    let (home, env) = retroarch_home("savefile_directory = \"~/drive-link/saves\"\n");
    std::os::unix::fs::symlink(away_drive, home.path().join("drive-link")).unwrap();
    let found = RetroArchSaveLocations::discover_with_drives(&env, &SaveDriveView::default());
    assert_eq!(found.unavailable.len(), 1, "{found:?}");
    assert!(
        super::game_rename::find_retroarch_saves(Path::new("/games/Zelda.nes"), &found).is_err()
    );
    // The folder itself a link to the away drive: never ruled out.
    let (home, env) = retroarch_home("savefile_directory = \"~/saves-link\"\n");
    std::os::unix::fs::symlink(
        format!("{away_drive}/saves"),
        home.path().join("saves-link"),
    )
    .unwrap();
    let found = RetroArchSaveLocations::discover_with_drives(&env, &SaveDriveView::default());
    // Judged where it leads: that drive is away, and it is named.
    assert_eq!(found.unavailable.len(), 1, "{found:?}");
    assert!(
        super::game_rename::find_retroarch_saves(Path::new("/games/Zelda.nes"), &found).is_err()
    );
    // The folder itself a link to a healthy folder: searched there, the
    // save found, no refusal.
    let (home, env) = retroarch_home("savefile_directory = \"~/healthy-link\"\n");
    std::fs::create_dir_all(home.path().join("healthy")).unwrap();
    std::fs::write(home.path().join("healthy/Zelda.srm"), b"made-up save").unwrap();
    std::os::unix::fs::symlink(
        home.path().join("healthy"),
        home.path().join("healthy-link"),
    )
    .unwrap();
    let found = RetroArchSaveLocations::discover_with_drives(&env, &SaveDriveView::default());
    assert!(
        found.unavailable.is_empty() && found.uncheckable.is_empty(),
        "{found:?}"
    );
    let saves =
        super::game_rename::find_retroarch_saves(Path::new("/games/Zelda.nes"), &found).unwrap();
    assert_eq!(saves.len(), 1, "{saves:?}");
    // A link onto this computer's own disk, to a folder never created: no
    // refusal.
    let (home, env) = retroarch_home("savefile_directory = \"~/local-link/saves\"\n");
    std::fs::create_dir_all(home.path().join("real")).unwrap();
    std::os::unix::fs::symlink(home.path().join("real"), home.path().join("local-link")).unwrap();
    let found = RetroArchSaveLocations::discover_with_drives(&env, &SaveDriveView::default());
    assert!(
        found.unavailable.is_empty() && found.uncheckable.is_empty(),
        "{found:?}"
    );

    // resolve_links: each link followed, the missing rest appended.
    let prober = crate::source_availability::SourceProber::live();
    let real = std::fs::canonicalize(home.path().join("real")).unwrap();
    assert_eq!(
        resolve_links(&prober, &home.path().join("local-link/x/y")),
        Some(real.join("x/y"))
    );

    // A drive the table lists through a link (resolved when the table is
    // read): mounted there, its folder is an ordinary one.
    let view = SaveDriveView {
        listed: vec![PathBuf::from("/var/mnt/data")],
        mounted: vec![PathBuf::from("/"), PathBuf::from("/var/mnt/data")],
    };
    use crate::emulator_environment::retroarch::SaveDirectoryStatus as S;
    assert!(!view.drive_away(Path::new("/var/mnt/data/saves"), S::Missing));
    let unmounted = SaveDriveView {
        mounted: vec![PathBuf::from("/")],
        ..view
    };
    assert!(unmounted.drive_away(Path::new("/var/mnt/data/saves"), S::Usable));
}

/// ORACLE point 1: under /mnt, a folder that is not there on a real drive
/// mounted below /mnt was only never created; with no such drive, or no
/// answer, it is away.
#[test]
fn a_missing_folder_on_a_mounted_drive_under_mnt_is_not_away() {
    use super::game_rename::SaveDriveView;
    use crate::emulator_environment::retroarch::SaveDirectoryStatus as S;
    let view = SaveDriveView {
        listed: Vec::new(),
        mounted: vec![PathBuf::from("/"), PathBuf::from("/mnt/disk")],
    };
    assert!(!view.drive_away(Path::new("/mnt/disk/saves"), S::Missing));
    assert!(view.drive_away(Path::new("/mnt/other/saves"), S::Missing));
    assert!(view.drive_away(Path::new("/mnt/disk/saves"), S::Uncheckable));
    assert!(view.drive_away(Path::new("/media/usb/saves"), S::NotADirectory));
    assert!(!view.drive_away(Path::new("/home/user/saves"), S::Missing));
}

/// R4: RetroArch's other folders on a drive that is away (where per-core
/// settings, cores and their descriptions live) refuse the same way; R2:
/// every away folder is named, once.
#[test]
fn retroarchs_other_folders_on_a_drive_that_is_away_refuse_and_all_are_named() {
    use super::game_rename::SaveDriveView;
    let (_home, env) = retroarch_home(
        "rgui_config_directory = \"/mnt/emuwiz-made-up-a/config\"\n\
         libretro_directory = \"/mnt/emuwiz-made-up-b/cores\"\n\
         savefile_directory = \"/mnt/emuwiz-made-up-c/saves\"\n",
    );
    let found = RetroArchSaveLocations::discover_with_drives(&env, &SaveDriveView::default());
    let away: Vec<_> = found.unavailable.iter().map(|u| u.folder.clone()).collect();
    for folder in [
        "/mnt/emuwiz-made-up-a/config",
        "/mnt/emuwiz-made-up-b/cores",
        "/mnt/emuwiz-made-up-c/saves",
    ] {
        assert!(away.contains(&PathBuf::from(folder)), "{folder}: {found:?}");
    }
    let why = super::game_rename::find_retroarch_saves(Path::new("/games/Zelda.nes"), &found)
        .unwrap_err();
    // Each folder is called what it is to RetroArch (follow-up (b)).
    let lower = why.to_lowercase();
    for named in [
        "retroarch's folder of per-core and per-game settings /mnt/emuwiz-made-up-a/config",
        "retroarch's cores folder /mnt/emuwiz-made-up-b/cores",
        "your save folder /mnt/emuwiz-made-up-c/saves",
    ] {
        assert!(lower.contains(named), "{named}: {why}");
    }
    assert!(!why.contains("save folders"), "{why}");
    assert!(
        why.contains("are not available (are their drives connected?)"),
        "{why}"
    );
    assert!(
        why.contains("rgui_config_directory in ") && why.contains("libretro_directory in "),
        "{why}"
    );
}

/// R1: Undo while a save drive is away undoes nothing, says so in Undo's
/// words, and keeps game and saves together; once the folder is changed in
/// RetroArch (no drive away), Undo goes through.
#[test]
fn undo_waits_for_a_save_drive_that_is_away_and_goes_through_after() {
    use super::game_rename::{TEST_LIVE_LOCATIONS, UnavailableSaveFolder};
    let (lib, id) = quest_with_its_own_save();
    let nes = lib.root.join("nes");
    let before = files_of(&[&nes]);
    TEST_LIVE_LOCATIONS.with(|l| {
        *l.borrow_mut() = RetroArchSaveLocations {
            unavailable: vec![UnavailableSaveFolder {
                folder: PathBuf::from("/mnt/made-up/saves"),
                setting: "savefile_directory in /made-up/retroarch.cfg".into(),
                no_answer: false,
                kind: super::game_rename::FolderKind::Saves,
            }],
            ..Default::default()
        }
    });
    let why = undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap_err();
    assert!(
        why.contains("Nothing was undone") && why.contains("press Undo again"),
        "{why}"
    );
    assert_eq!(files_of(&[&nes]), before);
    TEST_LIVE_LOCATIONS.with(|l| *l.borrow_mut() = RetroArchSaveLocations::default());
    undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap();
    assert!(nes.join("Quest.nes").exists() && nes.join("Quest.srm").exists());
}

/// R3: a configured save folder discovery saw, gone when the saves are
/// searched (its drive went away in between), refuses: never "no saves".
#[test]
fn a_save_folder_gone_between_the_look_and_the_rename_refuses() {
    let temp = tempfile::tempdir().unwrap();
    let game = temp.path().join("Zelda.nes");
    std::fs::write(&game, b"game").unwrap();
    let locations = RetroArchSaveLocations {
        directories: vec![temp.path().join("saves-gone")],
        ..Default::default()
    };
    let why = super::game_rename::find_retroarch_saves(&game, &locations).unwrap_err();
    assert!(
        why.contains("is not available (is its drive connected?)"),
        "{why}"
    );
}

/// ORACLE F1: a drive mounted exactly at /mnt (or /media) counts like any
/// other drive: listed and not mounted, its folders are away; mounted, a
/// missing folder there is just missing.
#[test]
fn a_drive_mounted_exactly_at_mnt_counts() {
    use super::game_rename::SaveDriveView;
    use crate::emulator_environment::retroarch::SaveDirectoryStatus as S;
    for root in ["/mnt", "/media"] {
        let saves = PathBuf::from(root).join("saves");
        let unmounted = SaveDriveView {
            listed: vec![PathBuf::from(root)],
            mounted: vec![PathBuf::from("/")],
        };
        assert!(unmounted.drive_away(&saves, S::Missing), "{root}");
        let mounted = SaveDriveView {
            listed: vec![PathBuf::from(root)],
            mounted: vec![PathBuf::from("/"), PathBuf::from(root)],
        };
        assert!(!mounted.drive_away(&saves, S::Missing), "{root}");
    }
}

/// An Undo stopped part-way by a save drive that went away says that
/// nothing MORE was undone; one stopped before it began, that nothing was.
#[test]
fn an_interrupted_undo_says_nothing_more_was_undone() {
    use super::game_rename::{UnavailableSaveFolder, save_drive_away_on_undo};
    let away = [UnavailableSaveFolder {
        folder: PathBuf::from("/media/user/saves"),
        setting: "savefile_directory in retroarch.cfg".into(),
        no_answer: false,
        kind: super::game_rename::FolderKind::Saves,
    }];
    assert!(save_drive_away_on_undo(&away, true).contains("Nothing more was undone"));
    let before = save_drive_away_on_undo(&away, false);
    assert!(
        before.contains("Nothing was undone") && !before.contains("more"),
        "{before}"
    );
}

/// After an Undo that did not finish, the old names it still needs (the
/// game's and its save's) are reserved: another game may not take them, the
/// game itself may go back to its own old name, and once Try Undo goes
/// through no name stays blocked. A rename that matches no reserved name
/// looks at the disk not once.
#[test]
fn an_unfinished_undo_keeps_its_old_names_until_it_finishes() {
    use super::game_rename::{FREE_LOOKS, names_an_undo_needs, refuse_if_unfinished_rename};
    let (mut lib, games, previews) = three_games();
    let nes = lib.root.join("nes");
    // B has a save, renamed with it.
    std::fs::write(nes.join("B.srm"), b"b save").unwrap();
    let previews: Vec<_> = games
        .iter()
        .zip(previews)
        .map(|((old, new, _), _)| {
            let stem = new.file_stem().unwrap().to_str().unwrap();
            preview_game_rename(&lib.db, old, stem, 1, &none()).unwrap()
        })
        .collect();
    let refs: Vec<_> = previews.iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    let id = apply_game_rename_batch(
        &refs,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
    )
    .unwrap()
    .transaction
    .transaction_id;
    assert!(nes.join("B new.srm").exists());
    // B is away: the Undo puts A and C back and cannot do B.
    let away = lib.temp.path().join("away-B new.nes");
    std::fs::rename(&games[1].1, &away).unwrap();
    let _ = undo_rename_by_id(&lib.journal(), &id, &no_cancel());
    assert!(games[0].0.exists() && games[2].0.exists());
    let journal_file = crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap();
    let journal = || crate::dat::rename_apply::read_journal(&journal_file).unwrap();
    let needed: Vec<PathBuf> = names_an_undo_needs(&journal())
        .into_iter()
        .map(|n| n.0)
        .collect();
    assert!(
        needed.contains(&games[1].0) && needed.contains(&nes.join("B.srm")),
        "{needed:?}"
    );

    // Another game whose SAVE would take B.srm is refused; nothing moves.
    let other = add_disc_file(&mut lib, "Other.unf", "other game", Some("nes"));
    std::fs::write(nes.join("Other.srm"), b"other save").unwrap();
    let preview = preview_game_rename(&lib.db, &other, "B", 1, &none()).unwrap();
    assert!(
        preview
            .saves
            .iter()
            .any(|s| s.destination == nes.join("B.srm")),
        "{:?}",
        preview.saves
    );
    let why = refuse_if_unfinished_rename(&preview, &lib.journal()).unwrap_err();
    assert!(why.contains("B.srm is the old name"), "{why}");
    assert!(other.exists() && nes.join("Other.srm").exists());

    // A rename that takes no reserved name: no look at the disk at all.
    let elsewhere = preview_game_rename(&lib.db, &other, "Elsewhere", 1, &none()).unwrap();
    FREE_LOOKS.with(|looks| looks.set(0));
    refuse_if_unfinished_rename(&elsewhere, &lib.journal()).unwrap();
    assert_eq!(FREE_LOOKS.with(std::cell::Cell::get), 0);

    // B back where the rename left it: going back to its own old name is
    // allowed (it is what the Undo wants).
    std::fs::rename(&away, &games[1].1).unwrap();
    let back = preview_game_rename(&lib.db, &games[1].1, "B", 1, &none()).unwrap();
    refuse_if_unfinished_rename(&back, &lib.journal()).unwrap();

    // Try Undo again goes through, and the reservation ends with it.
    undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap();
    assert!(games[1].0.exists() && nes.join("B.srm").exists());
    assert!(names_an_undo_needs(&journal()).is_empty());
    assert!(!is_unfinished_rename(&journal()));
}

/// Named limit: when EVERY game of an Undo is held (here the one game is
/// away), nothing is written, the record stays plainly Applied and nothing
/// is reserved; the later Undo refuses, nothing is overwritten.
#[test]
fn an_undo_that_holds_every_game_reserves_nothing() {
    let (lib, id) = quest_with_its_own_save();
    let nes = lib.root.join("nes");
    std::fs::rename(
        nes.join("Quest (USA).nes"),
        lib.temp.path().join("away-Quest (USA).nes"),
    )
    .unwrap();
    let _ = undo_rename_by_id(&lib.journal(), &id, &no_cancel());
    let journal = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap(),
    )
    .unwrap();
    assert_eq!(journal.state, TransactionState::Applied);
    assert!(names_an_undo_needs(&journal).is_empty());
}

/// Reviewer C on the reserved names: a game an Undo HELD back keeps its old
/// name reserved (compared without regard to case) against other games; when
/// the person renames it back by hand, as EmuWiz advises, the reservation
/// ends by itself (B2.1); an export's links never reserve the real game's
/// name (B2.2); and is_unfinished_rename keeps its old meaning.
#[test]
fn a_held_games_old_name_is_reserved_until_it_is_renamed_back_by_hand() {
    use super::game_rename::TEST_LIVE_LOCATIONS;
    use crate::dat::rename_apply::model::TransactionOperation;
    let (lib, games, previews) = three_games();
    let refs: Vec<_> = previews.iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    let id = apply_game_rename_batch(
        &refs,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
    )
    .unwrap()
    .transaction
    .transaction_id;
    // RetroArch has B open: the Undo holds B back, A and C go back.
    TEST_LIVE_LOCATIONS.with(|l| {
        *l.borrow_mut() = RetroArchSaveLocations {
            retroarch_running: true,
            retroarch_open: vec![games[1].1.clone()],
            ..Default::default()
        }
    });
    let _ = undo_rename_by_id(&lib.journal(), &id, &no_cancel());
    TEST_LIVE_LOCATIONS.with(|l| *l.borrow_mut() = RetroArchSaveLocations::default());
    assert!(games[0].0.exists() && games[2].0.exists() && games[1].1.exists());
    let journal_file = crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap();
    let journal = || crate::dat::rename_apply::read_journal(&journal_file).unwrap();
    assert_eq!(journal().state, TransactionState::Applied);
    assert_eq!(
        names_an_undo_needs(&journal()),
        vec![(games[1].0.clone(), games[1].1.clone())]
    );
    assert!(!is_unfinished_rename(&journal()));

    // Another game may not take "b.nes" (B.nes on a drive that ignores case).
    let c_as_b = preview_game_rename(&lib.db, &games[2].0, "b", 1, &none()).unwrap();
    let why = refuse_if_unfinished_rename(&c_as_b, &lib.journal()).unwrap_err();
    assert!(why.contains("B.nes is the old name"), "{why}");
    assert!(games[2].0.exists());

    // An export's links share History; their source is the real game.
    let mut export = journal();
    for entry in &mut export.entries {
        entry.operation = TransactionOperation::CreateSymlink {
            expected_target: entry.source_path.clone(),
            destination_root: lib.root.clone(),
        };
    }
    assert!(names_an_undo_needs(&export).is_empty());

    // B renamed back by hand: allowed, and the reservation is over.
    let back = preview_game_rename(&lib.db, &games[1].1, "B", 1, &none()).unwrap();
    refuse_if_unfinished_rename(&back, &lib.journal()).unwrap();
    apply_game_rename(&back, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    assert!(games[1].0.exists());
    assert!(names_an_undo_needs(&journal()).is_empty());
}

/// Reviewer C on the reserved names: a game an Undo HELD back (the
/// transaction stays Applied) keeps its old name reserved too, compared
/// without regard to case; Bulk Rename holds back only the game that would
/// take it; a move to another drive is refused; a damaged History record is
/// named and the run goes on, History out of reach refuses; Undo itself is
/// never refused and ends the reservation.
#[test]
fn a_held_game_keeps_its_old_name_on_every_route_until_its_undo_finishes() {
    use super::game_rename::{
        ReservedNames, ReservedWatch, TEST_LIVE_LOCATIONS, names_an_undo_needs,
    };
    use super::rename_guard::reserved_names_gate;
    let (lib, games, previews) = three_games();
    let refs: Vec<_> = previews.iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    let id = apply_game_rename_batch(
        &refs,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
    )
    .unwrap()
    .transaction
    .transaction_id;
    // RetroArch has B open: the Undo holds B back, A and C go back.
    TEST_LIVE_LOCATIONS.with(|l| {
        *l.borrow_mut() = RetroArchSaveLocations {
            retroarch_running: true,
            retroarch_open: vec![games[1].1.clone()],
            ..Default::default()
        }
    });
    let _ = undo_rename_by_id(&lib.journal(), &id, &no_cancel());
    assert!(games[0].0.exists() && games[2].0.exists() && games[1].1.exists());
    let journal_file = crate::dat::rename_apply::journal_path(&lib.journal(), &id).unwrap();
    let journal = || crate::dat::rename_apply::read_journal(&journal_file).unwrap();
    assert_eq!(journal().state, TransactionState::Applied);
    assert_eq!(
        names_an_undo_needs(&journal()),
        vec![(games[1].0.clone(), games[1].1.clone())]
    );

    let reserved = super::run_cache::scoped(|| ReservedNames::read(&lib.journal())).unwrap();
    let b_lower = lib.root.join("nes/b.nes");
    // Case: "b.nes" is B.nes's old name on a drive that ignores case.
    assert!(reserved.conflict(&games[2].0, &b_lower).is_some());
    // B itself may go back to its own old name.
    assert!(reserved.conflict(&games[1].1, &games[1].0).is_none());

    // Bulk Rename: only the game (and its save) on the reserved name is held.
    let mut c_entry = journal().entries[0].clone();
    c_entry.unknown.clear();
    c_entry.source_path = games[2].0.clone();
    c_entry.destination_path = b_lower.clone();
    let mut other = c_entry.clone();
    other.source_path = games[0].0.clone();
    other.destination_path = lib.root.join("nes/A free.nes");
    let mut gate = reserved_names_gate(
        ReservedWatch::open(&lib.journal(), "this-run", false).unwrap(),
        &[c_entry.clone(), other.clone()],
        Some(Box::new(|_| Some("next gate".into()))),
    );
    assert!(gate(&c_entry).unwrap().contains("B.nes is the old name"));
    assert_eq!(gate(&other).as_deref(), Some("next gate"));

    // A move to another drive (History beside its catalogue) is refused.
    let catalogue_dir = lib.temp.path().join("profile");
    std::fs::create_dir_all(&catalogue_dir).unwrap();
    let sealed =
        catalogue_dir.join(crate::dat::rename_apply::journal::RENAME_TRANSACTIONS_DIRECTORY);
    for file in std::fs::read_dir(lib.journal()).unwrap() {
        let file = file.unwrap().path();
        if file.is_file() {
            std::fs::create_dir_all(&sealed).unwrap();
            std::fs::copy(&file, sealed.join(file.file_name().unwrap())).unwrap();
        }
    }
    let why = crate::transform::plan::refuse_reserved_names(
        &catalogue_dir.join("library.sqlite3"),
        &[(games[2].0.clone(), b_lower.clone())],
    )
    .unwrap_err();
    assert!(why.contains("Nothing was moved"), "{why}");

    // A damaged record is named once and the run goes on; History that
    // cannot be reached refuses.
    std::fs::write(sealed.join("zz-damaged.json"), b"{ not a journal").unwrap();
    let read = super::run_cache::scoped(|| ReservedNames::read(&sealed)).unwrap();
    assert!(read.damaged_notice().unwrap().contains("Open History"));
    let unreachable = lib.temp.path().join("a-file-not-a-folder");
    std::fs::write(&unreachable, b"x").unwrap();
    assert!(super::run_cache::scoped(|| ReservedNames::read(&unreachable)).is_err());

    // Undo pressed again is never refused by the reservation, and ends it.
    TEST_LIVE_LOCATIONS.with(|l| *l.borrow_mut() = RetroArchSaveLocations::default());
    undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap();
    assert!(games[1].0.exists());
    assert!(names_an_undo_needs(&journal()).is_empty());
}

/// Review C #1244 L2 (second half): a two-disc set renamed as a group, then
/// a save made since under the SECOND disc's new name. Undo takes it back
/// with the set, and the preview counts it for the set, not for nobody.
#[test]
fn a_save_made_since_under_the_second_discs_name_is_counted_and_goes_back() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = add_disc_file(
        &mut lib,
        "Final.m3u",
        "#EXTM3U\nFinal (Disc 1).chd\nFinal (Disc 2).chd\n",
        Some("psx"),
    );
    for disc in [1, 2] {
        add_disc_file(
            &mut lib,
            &format!("Final (Disc {disc}).chd"),
            &format!("chd bytes {disc}"),
            Some("psx"),
        );
    }
    let dir = lib.root.join("nes");
    let locations = saves_in(&dir);
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &locations).unwrap();
    let applied =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &locations).unwrap();
    std::fs::write(
        dir.join("Final Fantasy (Disc 2).srm"),
        b"made since on disc 2",
    )
    .unwrap();
    let id = applied.transaction.transaction_id.clone();
    let tx = journal_after_restart(&lib);
    let outlook = super::game_rename::undo_save_outlook(&tx).unwrap();
    assert!(outlook.held.is_empty(), "{:?}", outlook.held);
    assert_eq!(
        outlook.games,
        vec![("Final.m3u".to_string(), 1)],
        "the second disc's save is counted for its set"
    );
    super::game_rename::undo_rename_by_id(&lib.journal(), &id, &no_cancel()).unwrap();
    assert!(m3u.exists());
    assert!(!dir.join("Final Fantasy (Disc 2).srm").exists());
    assert_eq!(
        std::fs::read(dir.join("Final (Disc 2).srm")).unwrap(),
        b"made since on disc 2",
        "it went back with the set"
    );
}

/// A scratch home whose ES-DE reads its ROM folder from `rom_folder`, with
/// one RetroArch playlist listing `games`.
fn home_with_silent_es_de(lib: &Lib, rom_folder: &Path, games: &[&Path]) -> (PathBuf, PathBuf) {
    let home = lib.temp.path().join("home");
    let settings = home.join("ES-DE/settings");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(
        settings.join("es_settings.xml"),
        format!(
            "<?xml version=\"1.0\"?>\n<string name=\"ROMDirectory\" value=\"{}\" />\n",
            rom_folder.display()
        ),
    )
    .unwrap();
    let list = playlist(
        &home.join(".config/retroarch/playlists"),
        "Nintendo - NES.lpl",
        games,
    );
    (home, list)
}

fn gate_with_silent(mounted: &str) -> std::sync::Arc<crate::bounded_paths::PathGate> {
    use crate::repair::duplicate_storage::StorageMap;
    std::sync::Arc::new(crate::bounded_paths::PathGate::with(
        StorageMap::from_mountinfo(&format!(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {mounted} rw - nfs4 server:/x rw\n"
        )),
        std::time::Duration::from_millis(150),
        std::time::Duration::from_secs(30),
    ))
}

/// The next check once `mounted` answers again. A gate gives up for good on a
/// drive whose look it gave up (bounded_paths: its time is spent), so, as in
/// the app, the next check is a new gate. It is made once the released look
/// has returned (waited for, with a deadline), and with the app's own wait.
fn gate_once_answering(
    mounted: &str,
    place: &Path,
) -> std::sync::Arc<crate::bounded_paths::PathGate> {
    use crate::repair::duplicate_storage::StorageMap;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let gate = std::sync::Arc::new(crate::bounded_paths::PathGate::with(
            StorageMap::from_mountinfo(&format!(
                "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {mounted} rw - nfs4 server:/x rw\n"
            )),
            std::time::Duration::from_secs(3),
            std::time::Duration::from_secs(30),
        ));
        if gate.ask(place, || ()).is_some() {
            return gate;
        }
        assert!(
            std::time::Instant::now() < until,
            "the released look never returned"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn with_es_de_silent_the_lists_wait_untouched_and_follow_once_the_drive_answers() {
    use super::playlist_follow::{
        FollowKind, HOME_LISTS_WAIT, applied_moves, finish_follows, follow_in_home,
        mark_follow_pending, pending_follow_count,
    };
    crate::test_environment::isolate_test_data();
    let mounted = "/es-de-roms-silent-follow-test";
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let (home, list) = home_with_silent_es_de(&lib, &Path::new(mounted).join("ROMs"), &[&lib.game]);
    let gate = gate_with_silent(mounted);
    let (release, held) = std::sync::mpsc::channel::<()>();
    let rom_folder = Path::new(mounted).join("ROMs");
    assert_eq!(gate.ask(&rom_folder, move || held.recv().is_ok()), None);

    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let id = outcome.transaction.transaction_id.clone();
    mark_follow_pending(&lib.journal(), &id);
    let started = std::time::Instant::now();
    let said = crate::bounded_paths::with_gate(&gate, || {
        follow_in_home(
            Some(&home),
            &lib.journal(),
            &[id.as_str()],
            FollowKind::Follow,
            &applied_moves(&outcome.transaction),
        )
    });
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(said.as_deref(), Some(HOME_LISTS_WAIT));
    assert!(preview.destination.exists(), "the game was renamed");
    assert_eq!(
        listed(&list),
        [lib.game.to_string_lossy()],
        "list untouched"
    );
    assert_eq!(pending_follow_count(&lib.journal()), 1, "left for later");

    // The drive answers. The check that gave it up never asks it again, so
    // its catch-up leaves the list and the mark as they are: nothing dropped.
    release.send(()).unwrap();
    crate::bounded_paths::with_gate(&gate, || finish_follows(Some(&home), &lib.journal(), None));
    assert_eq!(
        listed(&list),
        [lib.game.to_string_lossy()],
        "list untouched"
    );
    assert_eq!(pending_follow_count(&lib.journal()), 1, "still noted");
    // The next check follows from where the files are.
    let gate = gate_once_answering(mounted, &rom_folder);
    crate::bounded_paths::with_gate(&gate, || finish_follows(Some(&home), &lib.journal(), None));
    assert_eq!(listed(&list), [preview.destination.to_string_lossy()]);
    assert_eq!(pending_follow_count(&lib.journal()), 0);
}

#[test]
fn an_undo_while_es_de_is_silent_never_leaves_a_list_naming_the_new_file() {
    use super::playlist_follow::{
        FollowKind, applied_moves, finish_follows, follow_in_home, mark_follow_pending,
        pending_follow_count,
    };
    crate::test_environment::isolate_test_data();
    let mounted = "/es-de-roms-silent-undo-test";
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let (home, list) = home_with_silent_es_de(&lib, &Path::new(mounted).join("ROMs"), &[&lib.game]);
    let gate = gate_with_silent(mounted);
    let (release, held) = std::sync::mpsc::channel::<()>();
    assert_eq!(
        gate.ask(&Path::new(mounted).join("ROMs"), move || held
            .recv()
            .is_ok()),
        None
    );
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let id = outcome.transaction.transaction_id.clone();
    mark_follow_pending(&lib.journal(), &id);
    crate::bounded_paths::with_gate(&gate, || {
        follow_in_home(
            Some(&home),
            &lib.journal(),
            &[id.as_str()],
            FollowKind::Follow,
            &applied_moves(&outcome.transaction),
        )
    });
    // Undo before the lists followed, while the drive is still silent.
    let mut transaction = outcome.transaction;
    rollback_organisation_transaction(
        &mut transaction,
        &lib.journal(),
        &no_cancel(),
        &preview.source_root,
    )
    .unwrap();
    assert!(lib.game.exists());
    crate::bounded_paths::with_gate(&gate, || {
        finish_follows(Some(&home), &lib.journal(), Some(std::slice::from_ref(&id)))
    });
    assert_eq!(listed(&list), [lib.game.to_string_lossy()]);
    // The drive answers (the next check): the list stays at the old name.
    release.send(()).unwrap();
    let gate = gate_once_answering(mounted, &Path::new(mounted).join("ROMs"));
    crate::bounded_paths::with_gate(&gate, || finish_follows(Some(&home), &lib.journal(), None));
    assert_eq!(
        listed(&list),
        [lib.game.to_string_lossy()],
        "never the new name"
    );
    assert_eq!(pending_follow_count(&lib.journal()), 0);
}

/// Organise (and its Undo) reaches the follow without marking it pending
/// first: the silent branch marks it itself, so the catch-up still finds it.
#[test]
fn an_unmarked_apply_and_undo_with_es_de_silent_are_marked_and_put_right_later() {
    use super::playlist_follow::{
        FollowKind, HOME_LISTS_WAIT, HOME_LISTS_WAIT_UNDO, applied_moves, finish_follows,
        follow_in_home, pending_follow_count, undone_moves,
    };
    crate::test_environment::isolate_test_data();
    let mounted = "/es-de-roms-silent-unmarked-test";
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let (home, list) = home_with_silent_es_de(&lib, &Path::new(mounted).join("ROMs"), &[&lib.game]);
    let gate = gate_with_silent(mounted);
    let silence = |gate: &std::sync::Arc<crate::bounded_paths::PathGate>| {
        let (release, held) = std::sync::mpsc::channel::<()>();
        assert_eq!(
            gate.ask(&Path::new(mounted).join("ROMs"), move || held
                .recv()
                .is_ok()),
            None
        );
        release
    };
    // The drive answers again: the next check is a new gate.
    let answer_again = |release: std::sync::mpsc::Sender<()>| {
        release.send(()).unwrap();
        gate_once_answering(mounted, &Path::new(mounted).join("ROMs"))
    };

    // Apply, never marked beforehand.
    let release = silence(&gate);
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let id = outcome.transaction.transaction_id.clone();
    // As Organise: no mark beforehand (this rename's own one is taken away).
    let unmark = || {
        let folder = super::playlist_follow::record_folder(&lib.journal());
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            if entry.path().extension().is_some_and(|x| x == "pending") {
                std::fs::remove_file(entry.path()).unwrap();
            }
        }
        assert_eq!(pending_follow_count(&lib.journal()), 0);
    };
    unmark();
    let said = crate::bounded_paths::with_gate(&gate, || {
        follow_in_home(
            Some(&home),
            &lib.journal(),
            &[id.as_str()],
            FollowKind::Follow,
            &applied_moves(&outcome.transaction),
        )
    });
    assert_eq!(said.as_deref(), Some(HOME_LISTS_WAIT));
    assert_eq!(
        pending_follow_count(&lib.journal()),
        1,
        "marked by the follow"
    );
    assert_eq!(listed(&list), [lib.game.to_string_lossy()]);
    let gate = answer_again(release);
    crate::bounded_paths::with_gate(&gate, || finish_follows(Some(&home), &lib.journal(), None));
    assert_eq!(listed(&list), [preview.destination.to_string_lossy()]);
    assert_eq!(pending_follow_count(&lib.journal()), 0);

    // Its Undo, never marked beforehand either.
    let release = silence(&gate);
    let before = outcome.transaction.clone();
    let mut transaction = outcome.transaction;
    rollback_organisation_transaction(
        &mut transaction,
        &lib.journal(),
        &no_cancel(),
        &preview.source_root,
    )
    .unwrap();
    unmark();
    let said = crate::bounded_paths::with_gate(&gate, || {
        follow_in_home(
            Some(&home),
            &lib.journal(),
            &[id.as_str()],
            FollowKind::Undo,
            &undone_moves(&before, &transaction),
        )
    });
    assert_eq!(said.as_deref(), Some(HOME_LISTS_WAIT_UNDO));
    assert_eq!(pending_follow_count(&lib.journal()), 1);
    assert_eq!(listed(&list), [preview.destination.to_string_lossy()]);
    let gate = answer_again(release);
    crate::bounded_paths::with_gate(&gate, || finish_follows(Some(&home), &lib.journal(), None));
    assert_eq!(listed(&list), [lib.game.to_string_lossy()], "put back");
    assert_eq!(pending_follow_count(&lib.journal()), 0);
}

#[test]
fn the_catch_up_keeps_the_mark_while_the_games_drive_is_away() {
    use super::playlist_follow::{
        GAMES_AWAY, finish_follows, mark_follow_pending, pending_follow_count,
    };
    crate::test_environment::isolate_test_data();
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let home = lib.temp.path().join("home");
    let list = playlist(
        &home.join(".config/retroarch/playlists"),
        "Nintendo - NES.lpl",
        &[&lib.game],
    );
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    mark_follow_pending(&lib.journal(), &outcome.transaction.transaction_id);

    // The games' own drive is silent: nothing is looked at for long, the
    // list is untouched and the mark stays.
    let games = lib.root.canonicalize().unwrap();
    let gate = gate_with_silent(&games.to_string_lossy());
    let (release, held) = std::sync::mpsc::channel::<()>();
    assert_eq!(gate.ask(&games, move || held.recv().is_ok()), None);
    let started = std::time::Instant::now();
    let said = crate::bounded_paths::with_gate(&gate, || {
        finish_follows(Some(&home), &lib.journal(), None)
    });
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(said.as_deref(), Some(GAMES_AWAY));
    assert_eq!(
        listed(&list),
        [lib.game.to_string_lossy()],
        "list untouched"
    );
    assert_eq!(pending_follow_count(&lib.journal()), 1, "still noted");
    release.send(()).unwrap();

    // The games' folder is not there at all (a drive pulled out leaves an
    // empty mount point): never taken as "nothing moved".
    let plain = std::sync::Arc::new(crate::bounded_paths::PathGate::new());
    let away = lib.root.with_file_name("games-away");
    std::fs::rename(&lib.root, &away).unwrap();
    let said = crate::bounded_paths::with_gate(&plain, || {
        finish_follows(Some(&home), &lib.journal(), None)
    });
    assert_eq!(said.as_deref(), Some(GAMES_AWAY));
    assert_eq!(pending_follow_count(&lib.journal()), 1, "still noted");

    // Back: the list follows and the mark is cleared.
    std::fs::rename(&away, &lib.root).unwrap();
    crate::bounded_paths::with_gate(&plain, || finish_follows(Some(&home), &lib.journal(), None));
    assert_eq!(listed(&list), [preview.destination.to_string_lossy()]);
    assert_eq!(pending_follow_count(&lib.journal()), 0);
}

/// Two renames wait for their lists, one game on a drive that does not
/// answer: its journal is held back unread (never waited on), its mark stays
/// with the sentence, and the other rename's list still follows and its mark
/// goes, in the same pass, within seconds.
#[test]
fn a_silent_drive_holds_back_only_its_own_rename_in_the_catch_up() {
    use super::playlist_follow::{
        GAMES_AWAY, finish_follows, mark_follow_pending, pending_follow_count,
    };
    use crate::dat::rename_apply::journal::{
        display_read::DisplayRead, drive_did_not_answer, list_journals,
    };
    crate::test_environment::isolate_test_data();
    let mut lib = Lib::new("Near Game.nes", Some("nes"));
    let far = add_game_in_folder(&mut lib, "far", "Far Game.nes");
    add_game_in_folder(&mut lib, "far", "Far Other.nes");
    let home = lib.temp.path().join("home");
    let list = playlist(
        &home.join(".config/retroarch/playlists"),
        "Nintendo - NES.lpl",
        &[&lib.game, &far],
    );
    let mut renamed = Vec::new();
    for (game, name) in [(&lib.game, "Near New"), (&far, "Far New")] {
        let preview = preview_game_rename(&lib.db, game, name, 1, &none()).unwrap();
        let outcome =
            apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
        mark_follow_pending(&lib.journal(), &outcome.transaction.transaction_id);
        renamed.push(preview.destination);
    }
    let [near_new, far_new] = <[_; 2]>::try_from(renamed).unwrap();
    assert_eq!(far_new.parent(), far.parent(), "renamed inside its folder");

    // The far folder is a drive that does not answer: one look is held.
    let mounted = far.parent().unwrap().canonicalize().unwrap();
    let gate = gate_with_silent(&mounted.to_string_lossy());
    let (release, held) = std::sync::mpsc::channel::<()>();
    assert_eq!(gate.ask(&mounted, move || held.recv().is_ok()), None);
    let read_gate = std::sync::Arc::try_unwrap(gate_with_silent(&mounted.to_string_lossy()))
        .ok()
        .unwrap();
    // The drive still hangs from the look above: a new gate starts no second one.
    assert_eq!(read_gate.ask(&mounted, || true), None);
    let started = std::time::Instant::now();
    let said = {
        let _read = DisplayRead::begin_with(read_gate);
        let (_, unreadable) = list_journals(&lib.journal());
        assert!(
            unreadable
                .iter()
                .any(|problem| drive_did_not_answer(problem)),
            "the far rename's journal is held back"
        );
        crate::bounded_paths::with_gate(&gate, || finish_follows(Some(&home), &lib.journal(), None))
    };
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    assert!(
        said.as_deref()
            .is_some_and(|said| said.contains(GAMES_AWAY))
    );
    assert_eq!(
        listed(&list),
        [near_new.to_string_lossy(), far.to_string_lossy()],
        "the near list entry followed; the far one is untouched"
    );
    // Only the far rename is still noted: its entry follows below, from
    // that note alone.
    assert_eq!(pending_follow_count(&lib.journal()), 1);
    release.send(()).unwrap();

    // The drive answers: the far list entry follows and its mark goes.
    gate_once_answering(&mounted.to_string_lossy(), &mounted);
    let plain = std::sync::Arc::new(crate::bounded_paths::PathGate::new());
    crate::bounded_paths::with_gate(&plain, || finish_follows(Some(&home), &lib.journal(), None));
    assert_eq!(
        listed(&list),
        [near_new.to_string_lossy(), far_new.to_string_lossy()]
    );
    assert_eq!(pending_follow_count(&lib.journal()), 0);
}

#[test]
fn a_mark_stays_while_a_journal_cannot_be_read() {
    use super::playlist_follow::{finish_follows, mark_follow_pending, pending_follow_count};
    crate::test_environment::isolate_test_data();
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let journal = lib.journal();
    std::fs::create_dir_all(&journal).unwrap();
    mark_follow_pending(&journal, "rename-whose-journal-is-unreadable");
    let damaged = journal.join("rename-whose-journal-is-unreadable.json");
    std::fs::write(&damaged, b"{ not a journal").unwrap();
    assert!(
        !crate::dat::rename_apply::journal::list_journals(&journal)
            .1
            .is_empty(),
        "the damaged journal is reported"
    );
    finish_follows(None, &journal, None);
    assert_eq!(pending_follow_count(&journal), 1, "not dropped");

    // Every journal readable and this rename's is gone: nothing can follow.
    std::fs::remove_file(&damaged).unwrap();
    finish_follows(None, &journal, None);
    assert_eq!(pending_follow_count(&journal), 0);
}

/// Window demonstration 2026-12-27: after EmuWiz was ended in the middle of a
/// rename, its waiting updates said games were "at neither their old nor
/// their new name", which was not so.
#[test]
fn a_rename_cut_short_is_called_interrupted_and_not_lost_games() {
    use super::follow_waiting::Waiting;
    use super::playlist_follow::not_settled;
    use crate::dat::rename_apply::model::EntryState;
    crate::test_environment::isolate_test_data();
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let mut renamed = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
        .unwrap()
        .transaction;
    assert_eq!(not_settled(&renamed), None);
    for state in [EntryState::Applying, EntryState::RollingBack] {
        renamed.entries[0].state = state;
        assert_eq!(not_settled(&renamed), Some(Waiting::RenameUnfinished));
    }
    renamed.entries[0].state = EntryState::Applied;
    std::fs::remove_file(&preview.destination).unwrap();
    assert_eq!(not_settled(&renamed), Some(Waiting::GamesNotFound));
}

#[test]
fn a_mark_stays_while_a_renamed_game_is_at_neither_name() {
    use super::playlist_follow::{finish_follows, mark_follow_pending, pending_follow_count};
    crate::test_environment::isolate_test_data();
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let home = lib.temp.path().join("home");
    let list = playlist(
        &home.join(".config/retroarch/playlists"),
        "Nintendo - NES.lpl",
        &[&lib.game],
    );
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    mark_follow_pending(&lib.journal(), &outcome.transaction.transaction_id);

    // The game was renamed again by hand: at neither name, so nothing shows
    // that the list needs no update.
    let elsewhere = preview.destination.with_file_name("Renamed By Hand.nes");
    std::fs::rename(&preview.destination, &elsewhere).unwrap();
    finish_follows(Some(&home), &lib.journal(), None);
    assert_eq!(pending_follow_count(&lib.journal()), 1, "kept");
    assert_eq!(listed(&list), [lib.game.to_string_lossy()]);

    // Back at its new name: the list follows and the mark goes.
    std::fs::rename(&elsewhere, &preview.destination).unwrap();
    finish_follows(Some(&home), &lib.journal(), None);
    assert_eq!(listed(&list), [preview.destination.to_string_lossy()]);
    assert_eq!(pending_follow_count(&lib.journal()), 0);
}

#[test]
fn a_mark_stays_while_an_es_de_gamelist_still_names_the_old_file() {
    use super::playlist_follow::{finish_follows, mark_follow_pending, pending_follow_count};
    crate::test_environment::isolate_test_data();
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let home = lib.temp.path().join("home");
    let settings = home.join("ES-DE/settings");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(
        settings.join("es_settings.xml"),
        format!(
            "<?xml version=\"1.0\"?>\n<string name=\"ROMDirectory\" value=\"{}\" />\n",
            lib.root.display()
        ),
    )
    .unwrap();
    let gamelist = home.join("ES-DE/gamelists/nes/gamelist.xml");
    std::fs::create_dir_all(gamelist.parent().unwrap()).unwrap();
    // The new name is already listed (a stale entry): ES-DE's entry for the
    // old file is reported, not changed.
    let both = "<?xml version=\"1.0\"?>\n<gameList>\n\t<game>\n\t\t<path>./Old Name.nes</path>\n\t\t<name>Old</name>\n\t</game>\n\t<game>\n\t\t<path>./New Name.nes</path>\n\t\t<name>Stale</name>\n\t</game>\n</gameList>\n";
    std::fs::write(&gamelist, both).unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    mark_follow_pending(&lib.journal(), &outcome.transaction.transaction_id);

    finish_follows(Some(&home), &lib.journal(), None);
    assert!(
        std::fs::read_to_string(&gamelist)
            .unwrap()
            .contains("./Old Name.nes"),
        "the old entry is still there"
    );
    assert_eq!(pending_follow_count(&lib.journal()), 1, "kept");

    // Once the stale entry is gone the list follows and the mark goes.
    let only_old = "<?xml version=\"1.0\"?>\n<gameList>\n\t<game>\n\t\t<path>./Old Name.nes</path>\n\t\t<name>Old</name>\n\t</game>\n</gameList>\n";
    std::fs::write(&gamelist, only_old).unwrap();
    finish_follows(Some(&home), &lib.journal(), None);
    let text = std::fs::read_to_string(&gamelist).unwrap();
    assert!(
        text.contains("./New Name.nes") && !text.contains("./Old Name.nes"),
        "{text}"
    );
    assert_eq!(pending_follow_count(&lib.journal()), 0);
}

#[test]
fn a_mark_stays_while_a_different_file_is_at_the_old_name() {
    use super::playlist_follow::{finish_follows, mark_follow_pending, pending_follow_count};
    crate::test_environment::isolate_test_data();
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let home = lib.temp.path().join("home");
    let list = playlist(
        &home.join(".config/retroarch/playlists"),
        "Nintendo - NES.lpl",
        &[&lib.game],
    );
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    mark_follow_pending(&lib.journal(), &outcome.transaction.transaction_id);
    // Something new was saved under the old name: which file the list means
    // cannot be told.
    std::fs::write(&lib.game, b"something else").unwrap();
    finish_follows(Some(&home), &lib.journal(), None);
    assert_eq!(pending_follow_count(&lib.journal()), 1, "kept");
    assert_eq!(listed(&list), [lib.game.to_string_lossy()]);

    // Gone again: the list follows and the mark goes.
    std::fs::remove_file(&lib.game).unwrap();
    finish_follows(Some(&home), &lib.journal(), None);
    assert_eq!(listed(&list), [preview.destination.to_string_lossy()]);
    assert_eq!(pending_follow_count(&lib.journal()), 0);
}

#[test]
fn an_open_retroarch_holds_back_only_its_playlists() {
    use super::follow_waiting::{Waiting, due, note_of, remember_failure, waiting_words};
    use super::playlist_follow::{finish_follows, mark_follow_pending, pending_follow_count};
    crate::test_environment::isolate_test_data();
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let home = lib.temp.path().join("home");
    let list = playlist(
        &home.join(".config/retroarch/playlists"),
        "Nintendo - NES.lpl",
        &[&lib.game],
    );
    let covers = lib.root.join("nes/covers");
    std::fs::create_dir_all(&covers).unwrap();
    std::fs::write(covers.join("Old Name.png"), b"picture").unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let id = outcome.transaction.transaction_id.clone();
    mark_follow_pending(&lib.journal(), &id);
    crate::retroarch_playlist_relink::PRETEND_RUNNING.with(|open| open.set(true));

    // Open: the picture follows, the playlist is left, the mark stays and
    // says so.
    finish_follows(Some(&home), &lib.journal(), Some(std::slice::from_ref(&id)));
    assert!(covers.join("New Name.png").is_file(), "picture followed");
    assert!(!covers.join("Old Name.png").exists());
    assert_eq!(
        listed(&list),
        [lib.game.to_string_lossy()],
        "playlist waits"
    );
    assert_eq!(pending_follow_count(&lib.journal()), 1, "mark kept");
    assert_eq!(
        note_of(&lib.journal(), &id).map(|note| note.why),
        Some(Waiting::RetroArchOpen)
    );
    let said = waiting_words(&lib.journal());
    assert!(
        said.contains("pictures, manuals and other lists are done"),
        "{said}"
    );

    // Tried once, then not again until RetroArch is closed.
    assert_eq!(due(&lib.journal(), false), [id.clone()]);
    remember_failure(&lib.journal(), &id);
    assert!(due(&lib.journal(), false).is_empty());
    assert!(due(&lib.journal(), true).is_empty());

    // Closed: due again, the playlist follows, and only now the mark goes.
    crate::retroarch_playlist_relink::PRETEND_RUNNING.with(|open| open.set(false));
    assert_eq!(due(&lib.journal(), false), [id.clone()]);
    finish_follows(Some(&home), &lib.journal(), Some(std::slice::from_ref(&id)));
    assert_eq!(listed(&list), [preview.destination.to_string_lossy()]);
    assert_eq!(pending_follow_count(&lib.journal()), 0);
}

#[test]
fn a_damaged_playlist_naming_the_old_file_holds_the_mark() {
    use super::playlist_follow::{finish_follows, mark_follow_pending, pending_follow_count};
    crate::test_environment::isolate_test_data();
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let home = lib.temp.path().join("home");
    let lists = home.join(".config/retroarch/playlists");
    let list = playlist(&lists, "Nintendo - NES.lpl", &[&lib.game]);
    // The old six-line form, never parsed by EmuWiz.
    let old_form = lists.join("Old Form.lpl");
    std::fs::write(
        &old_form,
        format!(
            "{}\nOld Name\nDETECT\nDETECT\n0|crc\nNES.lpl\n",
            lib.game.display()
        ),
    )
    .unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "New Name", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    mark_follow_pending(&lib.journal(), &outcome.transaction.transaction_id);
    finish_follows(Some(&home), &lib.journal(), None);
    assert_eq!(listed(&list), [preview.destination.to_string_lossy()]);
    assert_eq!(pending_follow_count(&lib.journal()), 1, "kept");

    // Once it no longer names the old file, nothing holds the mark.
    std::fs::write(&old_form, "Another Game.nes\n").unwrap();
    finish_follows(Some(&home), &lib.journal(), None);
    assert_eq!(pending_follow_count(&lib.journal()), 0);
}

#[test]
fn an_unsettled_mark_is_never_removed_while_the_rest_of_the_rename_follows() {
    use super::playlist_follow::{finish_follows, mark_follow_pending, pending_follow_count};
    crate::test_environment::isolate_test_data();
    let lib = Lib::new("Old Name.nes", Some("nes"));
    let home = lib.temp.path().join("home");
    let list = playlist(
        &home.join(".config/retroarch/playlists"),
        "Nintendo - NES.lpl",
        &[&lib.game],
    );
    let save = lib.root.join("nes/Old Name.srm");
    std::fs::write(&save, b"save").unwrap();
    let saves = lib.temp.path().join("ra-saves");
    std::fs::create_dir_all(&saves).unwrap();
    let preview =
        preview_game_rename(&lib.db, &lib.game, "New Name", 1, &saves_in(&saves)).unwrap();
    assert_eq!(preview.saves.len(), 1);
    let outcome = apply_game_rename(
        &preview,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &saves_in(&saves),
    )
    .unwrap();
    mark_follow_pending(&lib.journal(), &outcome.transaction.transaction_id);
    // The save is at neither name now; the game itself follows.
    std::fs::remove_file(lib.root.join("nes/New Name.srm")).unwrap();
    // A second name for the mark: shared still afterwards only if the mark
    // was never removed (and written again) on the way.
    let mark = super::playlist_follow::record_folder(&lib.journal())
        .join(format!("{}.pending", outcome.transaction.transaction_id));
    let witness = mark.with_extension("pending-witness");
    std::fs::hard_link(&mark, &witness).unwrap();
    finish_follows(Some(&home), &lib.journal(), None);
    assert_eq!(listed(&list), [preview.destination.to_string_lossy()]);
    assert_eq!(pending_follow_count(&lib.journal()), 1, "kept");
    assert_eq!(
        std::os::unix::fs::MetadataExt::nlink(&std::fs::metadata(&mark).unwrap()),
        2,
        "never removed"
    );
    std::fs::remove_file(&witness).unwrap();
}

/// What [`one_step_with_gate_closing_mid_way`] leaves: the library, the
/// games' old paths, the folder before, the step's result, how often it
/// waited, and the fake process table.
type GateStep = (
    Lib,
    Vec<PathBuf>,
    Vec<(String, Vec<u8>)>,
    Result<String, super::game_rename::BatchStopped>,
    usize,
    tempfile::TempDir,
);

/// Three games in one step with a writer gate that another EmuWiz program
/// closes as soon as the first game has its new name. Returns the library,
/// the games' old paths, the fake process table and the closing PID's folder.
fn one_step_with_gate_closing_mid_way(
    bound: std::time::Duration,
    reopen_on_first_wait: bool,
) -> GateStep {
    one_step_with_gate_closing_mid_way_pause(bound, reopen_on_first_wait, true)
}

fn one_step_with_gate_closing_mid_way_pause(
    bound: std::time::Duration,
    reopen_on_first_wait: bool,
    pause_on: bool,
) -> GateStep {
    one_step_with_gate_closing(
        bound,
        pause_on,
        |_, olds| olds.iter().any(|old| !old.exists()),
        move |_, _| reopen_on_first_wait,
    )
}

/// `close_now` is asked before every checkpoint (told how many there were and
/// the games' old paths) until the gate closes; `reopen` on every wait.
fn one_step_with_gate_closing(
    bound: std::time::Duration,
    pause_on: bool,
    mut close_now: impl FnMut(usize, &[PathBuf]) -> bool + 'static,
    mut reopen: impl FnMut(&Path, &[PathBuf]) -> bool + 'static,
) -> GateStep {
    use super::name_sources::{
        NameSource, RuleGame, apply_by_rule_detailed, preview_by_rule, rule_previews,
    };
    use crate::dat::rename_apply::{gate_pause, writer_gate};
    gate_pause::hooks::PAUSE_ON.with(|on| on.set(pause_on));
    use std::cell::Cell;
    use std::rc::Rc;
    let mut lib = Lib::new("one_X.nes", Some("nes"));
    let second = add_game(&mut lib, "two_X.nes");
    let third = add_game(&mut lib, "three_X.nes");
    let olds = vec![lib.game.clone(), second, third];
    // Each game has a RetroArch save beside it.
    for old in &olds {
        std::fs::write(
            old.with_extension("srm"),
            format!("progress of {}", old.display()),
        )
        .unwrap();
    }
    let saves = saves_in(&lib.root.join("nes"));
    let before = snapshot(&lib.root.join("nes"));
    let games: Vec<RuleGame> = olds
        .iter()
        .map(|path| RuleGame {
            title: "t".into(),
            path: path.clone(),
            platform: "NES".into(),
        })
        .collect();
    let rows = preview_by_rule(
        &lib.db,
        &games,
        &NameSource::FindReplace {
            find: "_X".into(),
            replace: "".into(),
            case_sensitive: true,
        },
        &Default::default(),
        &Default::default(),
        1,
        &saves,
        false,
    );
    let previews = rule_previews(&rows, false);
    assert_eq!(previews.len(), 3);
    assert!(
        previews.iter().all(|preview| preview.saves.len() == 1),
        "each game goes with its save"
    );
    let refs: Vec<&super::game_rename::GameRenamePreview> = previews.iter().collect();
    let approval = super::game_rename::approve_preview(
        &refs,
        super::game_rename::ApprovalSurface::RenamePageButton,
    );

    let table = tempfile::tempdir().unwrap();
    writer_gate::set_process_root_for_this_thread(Some(table.path().to_path_buf()));
    let closed = Rc::new(Cell::new(false));
    let waits = Rc::new(Cell::new(0usize));
    {
        let (waiting_olds, library) = (olds.clone(), lib.temp.path().join("library.sqlite3"));
        let (closed, olds, root) = (closed.clone(), olds.clone(), table.path().to_path_buf());
        let mut checkpoints = 0usize;
        gate_pause::hooks::BEFORE_CHECKPOINT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                checkpoints += 1;
                if !closed.get() && close_now(checkpoints, &olds) {
                    writer_gate::tests::add_process(&root, "emuwiz-cli", 4_970_001, "81");
                    closed.set(true);
                }
            }))
        });
        let (waits, root) = (waits.clone(), table.path().to_path_buf());
        gate_pause::hooks::ON_WAIT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                waits.set(waits.get() + 1);
                if reopen(&library, &waiting_olds) {
                    let _ = std::fs::remove_dir_all(root.join("4970001"));
                }
            }))
        });
    }
    let pause = gate_pause::GatePause {
        bound,
        poll: std::time::Duration::from_millis(100),
        ..Default::default()
    };
    let result = gate_pause::during(pause, || {
        apply_by_rule_detailed(
            &previews,
            &approval,
            &lib.db,
            &lib.journal(),
            &no_cancel(),
            &saves,
            None,
        )
    });
    gate_pause::hooks::BEFORE_CHECKPOINT.with(|hook| *hook.borrow_mut() = None);
    gate_pause::hooks::ON_WAIT.with(|hook| *hook.borrow_mut() = None);
    gate_pause::hooks::PAUSE_ON.with(|on| on.set(gate_pause::PAUSE_IN_PRODUCT));
    assert!(closed.get(), "the gate closed during the step");
    (lib, olds, before, result, waits.get(), table)
}

/// ORACLE review R3 (2026-12-25): an Undo the writer gate stops part-way
/// says how many files are back and how many are not, never "Nothing was
/// changed"; pressing Undo again with the gate open puts the rest back.
#[test]
fn an_undo_stopped_part_way_by_the_gate_says_what_is_true() {
    use crate::dat::rename_apply::{gate_pause, writer_gate};
    let (lib, olds, before, result, _, table) =
        one_step_with_gate_closing_mid_way(std::time::Duration::from_secs(20), true);
    let id = result.expect("renamed after the pause");
    assert!(olds.iter().all(|old| !old.exists()));
    let root = table.path().to_path_buf();
    writer_gate::set_process_root_for_this_thread(Some(root.clone()));
    {
        let (olds, root) = (olds.clone(), root.clone());
        let mut closed = false;
        gate_pause::hooks::BEFORE_FILE_CHANGE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                if !closed && olds.iter().any(|old| old.exists()) {
                    writer_gate::tests::add_process(&root, "emuwiz-cli", 4_970_001, "81");
                    closed = true;
                }
            }))
        });
    }
    let stopped = super::game_rename::undo_rename_group(&lib.journal(), &id, &no_cancel());
    gate_pause::hooks::BEFORE_FILE_CHANGE.with(|hook| *hook.borrow_mut() = None);
    let why = stopped.expect_err("stopped by the gate");
    let back = olds.iter().filter(|old| old.exists()).count();
    assert!(
        back >= 1 && back < olds.len(),
        "part-way: {back} back; {why}"
    );
    assert!(why.starts_with("Partly undone:"), "{why}");
    assert!(!why.contains("Nothing was changed"), "{why}");
    assert!(why.contains("another EmuWiz"), "{why}");
    let is_back = |new: &str| lib.root.join("nes").join(new).exists();
    for (game, save) in [("one_X.nes", "one_X.srm"), ("two_X.nes", "two_X.srm")] {
        assert_eq!(is_back(game), is_back(save), "{game} stays with its save");
    }
    let _ = std::fs::remove_dir_all(root.join("4970001"));
    super::game_rename::undo_rename_group(&lib.journal(), &id, &no_cancel())
        .unwrap_or_else(|why| panic!("Undo again: {why}"));
    writer_gate::set_process_root_for_this_thread(None);
    assert!(olds.iter().all(|old| old.exists()));
    // Stopped in the middle of one game's files or between games: the second
    // press puts every game and every save back, byte for byte.
    assert_eq!(snapshot(&lib.root.join("nes")), before);
}

/// With the pause switched off a gate that closes during a step ends it
/// part-way at once, with no wait, even with a pause installed and the gate
/// opening again a moment later (dev.10.7).
#[test]
fn with_the_pause_off_a_closed_gate_stops_the_step_part_way_at_once() {
    let started = std::time::Instant::now();
    let (_lib, _olds, _, result, waits, _table) =
        one_step_with_gate_closing_mid_way_pause(std::time::Duration::from_secs(20), true, false);
    crate::dat::rename_apply::writer_gate::set_process_root_for_this_thread(None);
    assert_eq!(waits, 0, "no wait");
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    let stopped = result.expect_err("stopped at once");
    let part = stopped.part_way.clone().expect("left part-way, on record");
    assert_eq!(part.renamed.len() + part.not_reached.len(), 3);
    assert!(stopped.gate_closed);
    assert!(
        !stopped.message.contains("Nothing was changed"),
        "{}",
        stopped.message
    );
}

/// Review 2026-12-25 F4 (a): a gate that closes during a step and opens
/// again pauses the step; it then completes as ONE applied transaction.
/// Before: the first refused checkpoint ended the step part-way.
#[test]
fn a_gate_closing_mid_step_pauses_it_and_the_step_completes() {
    let (lib, olds, _, result, waits, _table) =
        one_step_with_gate_closing_mid_way(std::time::Duration::from_secs(20), true);
    crate::dat::rename_apply::writer_gate::set_process_root_for_this_thread(None);
    let id = result.expect("the step completes after the pause");
    assert!(waits >= 1, "it waited for the gate");
    for old in &olds {
        assert!(!old.exists(), "renamed: {}", old.display());
    }
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    assert_eq!(journals.len(), 1, "one transaction");
    assert_eq!(journals[0].transaction_id, id);
    assert_eq!(journals[0].state, TransactionState::Applied);
}

/// F4 (b), F2, F3: a gate still closed past the bound stops the step. The
/// result names, per game, which have their new names and which were not
/// reached, never says "Nothing was changed", and names the other program.
/// F2 (d): Undo (gate open again) then puts every name back.
#[test]
fn a_gate_closed_past_the_bound_stops_truthfully_and_undo_settles_it() {
    let (mut lib, olds, before, result, waits, table) =
        one_step_with_gate_closing_mid_way(std::time::Duration::from_millis(400), false);
    crate::dat::rename_apply::writer_gate::set_process_root_for_this_thread(None);
    drop(table);
    assert!(waits >= 1);
    let stopped = result.expect_err("stopped past the bound");
    let part = stopped.part_way.clone().expect("left part-way");
    assert!(!part.renamed.is_empty(), "{stopped:?}");
    assert_eq!(part.renamed.len() + part.not_reached.len(), 3);
    for old in &olds {
        assert_eq!(
            part.renamed.contains(old),
            !old.exists(),
            "per game truth for {}",
            old.display()
        );
    }
    assert!(
        !stopped.message.contains("Nothing was changed"),
        "{}",
        stopped.message
    );
    assert!(
        stopped.message.contains("not reached"),
        "{}",
        stopped.message
    );
    assert!(
        stopped
            .message
            .contains("another EmuWiz that could write to this library's folders"),
        "{}",
        stopped.message
    );
    assert!(stopped.gate_closed);
    // No put-back is tried while the other EmuWiz is open (it would only
    // wait for it again): the stop is part-way at once.
    assert!(
        !stopped.message.contains("old names again"),
        "{}",
        stopped.message
    );
    assert!(!stopped.message.contains("game(s)"), "{}", stopped.message);
    assert!(
        !stopped.message.contains("Rolled"),
        "no Debug form: {}",
        stopped.message
    );
    assert!(
        stopped.message.contains("PID 4970001"),
        "{}",
        stopped.message
    );

    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let left = journals
        .iter()
        .find(|t| t.transaction_id == part.transaction_id)
        .expect("the journal is kept");
    assert_ne!(left.state, TransactionState::Applied);

    // Saves follow their games: no renamed game is left without its save.
    let new_name = |old: &PathBuf| {
        old.with_file_name(old.file_name().unwrap().to_string_lossy().replace("_X", ""))
    };
    for old in &part.renamed {
        assert!(
            !old.with_extension("srm").exists() && new_name(old).with_extension("srm").exists(),
            "the save went with {}",
            old.display()
        );
    }
    let ids: Vec<Option<i64>> = olds
        .iter()
        .map(|old| lib.id_at(old).or_else(|| lib.id_at(&new_name(old))))
        .collect();
    assert!(
        ids.iter().all(Option::is_some),
        "every game is still a library record: {ids:?}"
    );

    // Undo (gate open again) puts every name back.
    super::game_rename::undo_rename_group(&lib.journal(), &part.transaction_id, &no_cancel())
        .unwrap();
    // Owner 2026-12-25, after Undo:
    // 3. saves: every file, game and save, back under its old name, same bytes.
    assert_eq!(
        snapshot(&lib.root.join("nes")),
        before,
        "every old name back"
    );
    // 2. identities and 4. the library's launch path: the same record, at the
    //    old name, never a missing or a new unknown file.
    for (old, id) in olds.iter().zip(&ids) {
        assert_eq!(lib.id_at(old), *id, "same record at {}", old.display());
    }
    // 1. future renames: nothing of it is left unfinished, and the same games
    //    can be previewed and renamed again.
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    for journal in &journals {
        assert_eq!(
            super::game_rename::unfinished_rename_paths(journal),
            None,
            "{}",
            journal.transaction_id
        );
    }
    assert_eq!(rename_again(&mut lib, &olds), 3, "all three renamed again");
}

/// Renames `games` again (find "_X", with their saves) in one step; returns
/// how many left their old names.
fn rename_again(lib: &mut Lib, games: &[PathBuf]) -> usize {
    use super::name_sources::{
        NameSource, RuleGame, apply_by_rule, preview_by_rule, rule_previews,
    };
    let saves = saves_in(&lib.root.join("nes"));
    let rule: Vec<RuleGame> = games
        .iter()
        .map(|path| RuleGame {
            title: "t".into(),
            path: path.clone(),
            platform: "NES".into(),
        })
        .collect();
    let rows = preview_by_rule(
        &lib.db,
        &rule,
        &NameSource::FindReplace {
            find: "_X".into(),
            replace: "".into(),
            case_sensitive: true,
        },
        &Default::default(),
        &Default::default(),
        1,
        &saves,
        false,
    );
    let previews = rule_previews(&rows, false);
    let refs: Vec<&super::game_rename::GameRenamePreview> = previews.iter().collect();
    let approval = super::game_rename::approve_preview(
        &refs,
        super::game_rename::ApprovalSurface::RenamePageButton,
    );
    apply_by_rule(
        &previews,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &saves,
    )
    .expect("renamed again");
    games.iter().filter(|old| !old.exists()).count()
}

/// A real-world record shape (one platform): the game was renamed
/// and the rename stopped before its save state was (the save entry is
/// still planned, the save untouched under its old name). Undo puts the game
/// back beside its save; the save is never touched and is byte for byte
/// where it was; the record ends finished; the game can be renamed again.
#[test]
fn an_interrupted_rename_whose_save_was_not_reached_undoes_to_game_and_save_together() {
    use crate::dat::rename_apply::model::EntryState;
    let lib = Lib::new("Fight.nes", Some("nes"));
    let states = lib.temp.path().join("ra-states");
    std::fs::create_dir_all(&states).unwrap();
    let save = states.join("Fight.state");
    std::fs::write(&save, b"save state progress").unwrap();
    let preview =
        preview_game_rename(&lib.db, &lib.game, "Fight (USA)", 1, &saves_in(&states)).unwrap();
    assert_eq!(preview.saves.len(), 1, "{:?}", preview.notes);
    let outcome = apply_game_rename(
        &preview,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &saves_in(&states),
    )
    .unwrap();
    let renamed_game = lib.root.join("nes").join("Fight (USA).nes");
    let renamed_save = states.join("Fight (USA).state");
    assert!(renamed_game.exists() && renamed_save.exists());

    // The run ended after the game, before its save: the save is still
    // under its old name and its entry is planned; the record is unfinished.
    std::fs::rename(&renamed_save, &save).unwrap();
    let mut left = outcome.transaction.clone();
    left.state = TransactionState::Applying;
    for entry in &mut left.entries {
        if entry
            .unknown
            .contains_key(super::game_rename::SAVE_ENTRY_KEY)
        {
            entry.state = EntryState::Planned;
            entry.applied_at_unix = None;
        }
    }
    crate::dat::rename_apply::journal::write_journal(&lib.journal(), &left).unwrap();
    assert!(
        super::game_rename::unfinished_rename_paths(&left).is_some(),
        "locked until Undo"
    );

    super::game_rename::undo_rename_group(&lib.journal(), &left.transaction_id, &no_cancel())
        .unwrap();
    assert!(
        lib.game.exists() && !renamed_game.exists(),
        "the game is back"
    );
    assert_eq!(lib.id_at(&lib.game), Some(lib.id), "the same record");
    assert_eq!(std::fs::read(&save).unwrap(), b"save state progress");
    assert!(!renamed_save.exists(), "the save was never touched");
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    for journal in &journals {
        assert_eq!(super::game_rename::unfinished_rename_paths(journal), None);
    }
    // And it can be renamed again, with its save.
    let again =
        preview_game_rename(&lib.db, &lib.game, "Fight (USA)", 1, &saves_in(&states)).unwrap();
    apply_game_rename(
        &again,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &saves_in(&states),
    )
    .expect("renamed again");
    assert!(renamed_game.exists() && renamed_save.exists());
}

/// ORACLE review B1 addition (2026-12-25): a rename, and an Undo, started
/// while another task holds the library's write transaction (a long search
/// of a large folder). Nothing moves, the words are plain, the game is NOT
/// locked, and the same rename (or Undo) succeeds once the library is free.
#[test]
fn a_busy_library_at_the_first_game_changes_nothing_and_locks_nothing() {
    use super::game_rename::{refuse_if_unfinished_rename, rename_lock};
    let lib = Lib::new("Quest.nes", Some("nes"));
    let renamed = lib.root.join("nes").join("Quest (USA).nes");
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let sql = rusqlite::Connection::open(lib.db.path()).unwrap();

    sql.execute_batch("BEGIN IMMEDIATE").unwrap();
    let refused = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none());
    let why = format!("{:?}", refused.as_ref().err());
    assert!(refused.is_err(), "refused while busy");
    assert!(
        lib.game.exists() && !renamed.exists(),
        "nothing moved: {why}"
    );
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    for journal in &journals {
        assert!(
            rename_lock(journal).is_none(),
            "not locked: {:?}",
            journal.state
        );
    }
    refuse_if_unfinished_rename(&preview, &lib.journal())
        .unwrap_or_else(|locked| panic!("the game is free: {locked}"));
    sql.execute_batch("ROLLBACK").unwrap();
    let outcome = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
        .expect("the same rename succeeds once the library is free");
    assert!(renamed.exists() && !lib.game.exists());

    sql.execute_batch("BEGIN IMMEDIATE").unwrap();
    let undo = super::game_rename::undo_rename_group(
        &lib.journal(),
        &outcome.transaction.transaction_id,
        &no_cancel(),
    );
    assert!(undo.is_err(), "Undo refused while busy: {undo:?}");
    assert!(
        renamed.exists() && !lib.game.exists(),
        "nothing moved: {undo:?}"
    );
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    for journal in &journals {
        assert!(
            rename_lock(journal).is_none(),
            "not locked after a refused Undo: {:?}",
            journal.state
        );
    }
    sql.execute_batch("ROLLBACK").unwrap();
    super::game_rename::undo_rename_group(
        &lib.journal(),
        &outcome.transaction.transaction_id,
        &no_cancel(),
    )
    .expect("Undo succeeds once the library is free");
    assert!(lib.game.exists() && !renamed.exists());
    assert_eq!(lib.id_at(&lib.game), Some(lib.id));
}

/// Final acceptance (2026-12-26), concurrency: two approved renames of the SAME
/// game start at the same moment (each on its own library connection). The
/// race is run once per check below so a failure names the broken promise:
/// exactly one applies and the other is refused with a reason; the files and
/// the library row are consistent; History is readable and locks nothing; the
/// winner's Undo puts everything back.
type Raced = (
    Lib,
    PathBuf,
    Result<crate::dat::rename_apply::ApplyOutcome, String>,
    Result<crate::dat::rename_apply::ApplyOutcome, String>,
);

fn race_two_renames_of_one_game() -> Raced {
    let lib = Lib::new("Quest.nes", Some("nes"));
    let renamed = lib.root.join("nes").join("Quest (USA).nes");
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let first = approve_preview(&[&preview], ApprovalSurface::RenamePageButton);
    let second = approve_preview(&[&preview], ApprovalSurface::RenamePageButton);
    let db_a = crate::Database::open_or_create(lib.db.path()).unwrap();
    let db_b = crate::Database::open_or_create(lib.db.path()).unwrap();
    let journal = lib.journal();
    let start = std::sync::Barrier::new(2);
    let (a, b) = std::thread::scope(|scope| {
        let run = |approval: RenameApproval, db: crate::Database| {
            let (preview, journal, start) = (&preview, &journal, &start);
            scope.spawn(move || {
                start.wait();
                super::game_rename::apply_game_rename(
                    preview,
                    &approval,
                    &db,
                    journal,
                    &no_cancel(),
                    &none(),
                )
            })
        };
        let a = run(first, db_a);
        let b = run(second, db_b);
        (a.join().unwrap(), b.join().unwrap())
    });
    (lib, renamed, a, b)
}

#[test]
fn two_renames_of_one_game_at_once_one_applies_and_the_other_says_why() {
    for round in 0..6 {
        let (_lib, _renamed, a, b) = race_two_renames_of_one_game();
        let oks = [&a, &b].iter().filter(|result| result.is_ok()).count();
        assert_eq!(oks, 1, "round {round}: exactly one applies: {a:?} / {b:?}");
        let refused = [&a, &b]
            .into_iter()
            .find_map(|result| result.as_ref().err())
            .expect("the other is refused");
        assert!(!refused.trim().is_empty(), "round {round}: says why");
    }
}

#[test]
fn two_renames_of_one_game_at_once_leave_one_name_and_the_same_record() {
    for round in 0..6 {
        let (lib, renamed, a, b) = race_two_renames_of_one_game();
        assert!(
            renamed.exists() && !lib.game.exists(),
            "round {round}: one name on disk: {a:?} / {b:?}"
        );
        assert_eq!(std::fs::read(&renamed).unwrap(), b"NES\x1a synthetic rom");
        assert_eq!(
            lib.id_at(&renamed),
            Some(lib.id),
            "round {round}: same record"
        );
        assert_eq!(lib.id_at(&lib.game), None, "round {round}: no old row");
    }
}

#[test]
fn two_renames_of_one_game_at_once_leave_history_readable_and_nothing_locked() {
    use super::game_rename::rename_lock;
    for round in 0..25 {
        let (lib, _renamed, a, b) = race_two_renames_of_one_game();
        let (journals, problems) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
        assert!(
            problems.is_empty(),
            "round {round}: History readable: {problems:?} / {a:?} / {b:?}"
        );
        for record in &journals {
            assert!(
                rename_lock(record).is_none(),
                "round {round}: nothing left locked: {:?} / {a:?} / {b:?}",
                record.state
            );
            assert_ne!(
                record.state,
                TransactionState::Applying,
                "round {round}: no finished record is left saying it is still applying / {a:?} / {b:?}"
            );
        }
    }
}

/// The same, for the two renames of one multi-disc game at once.
#[test]
fn two_renames_of_one_disc_set_at_once_leave_nothing_locked() {
    for round in 0..12 {
        let mut lib = Lib::new("other.nes", Some("nes"));
        let m3u = multi_disc_set(&mut lib);
        let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &none()).unwrap();
        let first = approve_preview(&[&preview], ApprovalSurface::RenamePageButton);
        let second = approve_preview(&[&preview], ApprovalSurface::RenamePageButton);
        let db_a = crate::Database::open_or_create(lib.db.path()).unwrap();
        let db_b = crate::Database::open_or_create(lib.db.path()).unwrap();
        let journal = lib.journal();
        let start = std::sync::Barrier::new(2);
        let (a, b) = std::thread::scope(|scope| {
            let run = |approval: RenameApproval, db: crate::Database| {
                let (preview, journal, start) = (&preview, &journal, &start);
                scope.spawn(move || {
                    start.wait();
                    super::game_rename::apply_game_rename(
                        preview,
                        &approval,
                        &db,
                        journal,
                        &no_cancel(),
                        &none(),
                    )
                })
            };
            let a = run(first, db_a);
            let b = run(second, db_b);
            (a.join().unwrap(), b.join().unwrap())
        });
        let (journals, problems) = crate::dat::rename_apply::journal::list_journals(&journal);
        assert!(problems.is_empty(), "round {round}: {problems:?}");
        assert_eq!(
            [&a, &b].iter().filter(|r| r.is_ok()).count(),
            1,
            "round {round}: exactly one set renamed: {a:?} / {b:?}"
        );
        for record in &journals {
            assert!(
                rename_lock(record).is_none(),
                "round {round}: nothing locked: {:?} / {a:?} / {b:?}",
                record.state
            );
        }
    }
}

#[test]
fn after_two_renames_of_one_game_at_once_the_winners_undo_puts_it_back() {
    for round in 0..6 {
        let (lib, renamed, a, b) = race_two_renames_of_one_game();
        let winner = [&a, &b]
            .into_iter()
            .find_map(|result| result.as_ref().ok())
            .unwrap_or_else(|| panic!("round {round}: a winner: {a:?} / {b:?}"));
        super::game_rename::undo_rename_group(
            &lib.journal(),
            &winner.transaction.transaction_id,
            &no_cancel(),
        )
        .expect("the winner's Undo works");
        assert!(
            lib.game.exists() && !renamed.exists(),
            "round {round}: back"
        );
        assert_eq!(lib.id_at(&lib.game), Some(lib.id));
    }
}

/// A real, applied one-game rename, and the record it left.
fn one_applied_rename() -> (Lib, PathBuf, crate::dat::rename_apply::RenameTransaction) {
    let lib = Lib::new("Quest.nes", Some("nes"));
    let renamed = lib.root.join("nes").join("Quest (USA).nes");
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let approval = approve_preview(&[&preview], ApprovalSurface::RenamePageButton);
    let outcome = super::game_rename::apply_game_rename(
        &preview,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
    )
    .expect("one rename applies");
    (lib, renamed, outcome.transaction)
}

/// The record of the loser of a lost race: refused by the check just before
/// its move, so the entry is ApplyFailed with the executor's mark.
fn lost_race_record(
    winner: &crate::dat::rename_apply::RenameTransaction,
    id: &str,
) -> crate::dat::rename_apply::RenameTransaction {
    use crate::dat::rename_apply::model::{EntryState, NOTHING_MOVED_KEY};
    let mut loser = winner.clone();
    loser.transaction_id = id.to_string();
    loser.state = TransactionState::ApplyFailed;
    for entry in &mut loser.entries {
        entry.state = EntryState::ApplyFailed;
        entry.applied_at_unix = None;
        entry.preflight_passed = false;
        entry.preflight_failures = vec!["the destination name now exists".into()];
        entry
            .unknown
            .insert(NOTHING_MOVED_KEY.into(), serde_json::Value::Bool(true));
    }
    loser
}

/// Which records lock a game, from their items alone (deterministic).
#[test]
fn only_a_record_that_really_moved_something_locks_a_game() {
    use crate::dat::rename_apply::model::{EntryState, NOTHING_MOVED_KEY};
    let (_lib, _renamed, winner) = one_applied_rename();
    // Refused before it moved, marked: locks nothing.
    let loser = lost_race_record(&winner, "loser-marked");
    assert!(
        rename_lock(&loser).is_none(),
        "a marked refusal locks nothing"
    );
    // The same without the mark (an older record, or a failure after a move
    // began) keeps locking.
    let mut unmarked = lost_race_record(&winner, "loser-unmarked");
    for entry in &mut unmarked.entries {
        entry.unknown.remove(NOTHING_MOVED_KEY);
    }
    assert!(rename_lock(&unmarked).is_some(), "no mark: still locks");
    // The mark means nothing on an entry that is not ApplyFailed.
    for state in [
        EntryState::Applying,
        EntryState::Applied,
        EntryState::RollingBack,
        EntryState::RollbackFailed,
        EntryState::Skipped,
    ] {
        let mut record = lost_race_record(&winner, "loser-moved");
        record.entries[0].state = state;
        assert!(
            rename_lock(&record).is_some(),
            "{state:?} with a mark still locks"
        );
    }
    // A game of two files where the first moved and the second was refused
    // keeps locking, with its Undo.
    let mut partial = lost_race_record(&winner, "partial");
    let mut second = partial.entries[0].clone();
    second.source_path = second.source_path.with_file_name("Quest.sav");
    second.destination_path = second.destination_path.with_file_name("Quest (USA).sav");
    partial.entries[0].state = EntryState::Applied;
    partial.entries.push(second);
    let (paths, _way) = rename_lock(&partial).expect("a partly moved game stays locked");
    assert!(!paths.is_empty());
    // Everything put back, or never started, locks nothing (unchanged).
    let mut back = lost_race_record(&winner, "back");
    back.entries[0].state = EntryState::RolledBack;
    assert!(rename_lock(&back).is_none());
}

/// The other way to lose: the name is free at the check but taken a moment
/// later, so the move itself is refused. Nothing moved, so nothing locks.
#[test]
fn a_rename_refused_by_the_move_itself_locks_nothing() {
    use crate::dat::rename_apply::executor::set_test_before_rename_hook;
    fn take_the_name(source: &Path) {
        std::fs::write(source.with_file_name("Quest (USA).nes"), b"someone else").unwrap();
    }
    let lib = Lib::new("Quest.nes", Some("nes"));
    let taken = lib.root.join("nes").join("Quest (USA).nes");
    let preview = preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
    let approval = approve_preview(&[&preview], ApprovalSurface::RenamePageButton);
    set_test_before_rename_hook(Some(take_the_name));
    let refused = super::game_rename::apply_game_rename(
        &preview,
        &approval,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &none(),
    );
    set_test_before_rename_hook(None);
    assert!(refused.is_err(), "the move is refused: {refused:?}");
    assert!(lib.game.exists(), "the game stays where it was");
    assert_eq!(std::fs::read(&taken).unwrap(), b"someone else");
    let (journals, problems) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    assert!(problems.is_empty(), "{problems:?}");
    assert!(!journals.is_empty(), "the refusal is in History");
    for record in &journals {
        assert!(
            rename_lock(record).is_none(),
            "nothing moved, so nothing locks: {:?}",
            record.state
        );
    }
}

/// A mark cannot outlive a later start of the same entry: once the entry is
/// started again and then fails (as it can after its file moved), it locks.
#[test]
fn a_nothing_moved_mark_does_not_survive_the_entry_starting_again() {
    use crate::dat::rename_apply::model::{EntryState, NOTHING_MOVED_KEY};
    let (_lib, _renamed, winner) = one_applied_rename();
    let mut record = lost_race_record(&winner, "retried");
    assert!(
        rename_lock(&record).is_none(),
        "refused once: nothing locks"
    );
    crate::dat::rename_apply::executor::start_entry(&mut record.entries[0]);
    assert!(!record.entries[0].unknown.contains_key(NOTHING_MOVED_KEY));
    // It then fails after its move began.
    record.entries[0].state = EntryState::ApplyFailed;
    assert!(
        rename_lock(&record).is_some(),
        "a failure after a later start keeps the game locked"
    );
}

/// The way out of a lost race's record never touches the winner's file: its
/// Undo (or any pass over it) leaves the correctly renamed file where it is.
#[test]
fn undo_of_a_lost_race_record_never_moves_the_winners_file() {
    let (lib, renamed, winner) = one_applied_rename();
    let before = std::fs::read(&renamed).unwrap();
    let loser = lost_race_record(&winner, "1798250471-9999");
    crate::dat::rename_apply::journal::write_journal(&lib.journal(), &loser).unwrap();
    let _ =
        super::game_rename::undo_rename_group(&lib.journal(), &loser.transaction_id, &no_cancel());
    assert!(
        renamed.exists() && !lib.game.exists(),
        "the winner's file stays at its new name"
    );
    assert_eq!(std::fs::read(&renamed).unwrap(), before, "and is untouched");
    assert_eq!(lib.id_at(&renamed), Some(lib.id), "its library row stays");
    // Recovery at start reads the same record and leaves the winner's file and
    // the record's entries as they are.
    let mut found = crate::dat::rename_apply::journal::list_journals(&lib.journal())
        .0
        .into_iter()
        .find(|record| record.transaction_id == loser.transaction_id)
        .expect("the loser's record is still in History");
    let states: Vec<_> = found.entries.iter().map(|entry| entry.state).collect();
    let _ = crate::dat::rename_apply::reconcile::reconcile_recovery(&mut found, &lib.journal());
    assert_eq!(
        found
            .entries
            .iter()
            .map(|entry| entry.state)
            .collect::<Vec<_>>(),
        states,
        "recovery leaves the refused entries as they are"
    );
    assert!(renamed.exists() && !lib.game.exists());
    assert_eq!(std::fs::read(&renamed).unwrap(), before);
    // The winner's own Undo still puts the game back.
    super::game_rename::undo_rename_group(&lib.journal(), &winner.transaction_id, &no_cancel())
        .expect("the winner's Undo works");
    assert!(lib.game.exists() && !renamed.exists());
}

/// Final acceptance (2026-12-26), identification beside a rename: a background
/// writer (standing in for the automatic identification pass, which only
/// writes small library records keyed by the game's id) keeps writing to the
/// same game's record while it is renamed and put back, over and over. Each
/// step either succeeds or is refused as "busy" with nothing changed and the
/// game unlocked (and then succeeds on the next try); at the end the file,
/// the library row, the record's value and History are consistent.
#[test]
fn a_background_writer_beside_renames_and_undos_leaves_everything_consistent() {
    use super::game_rename::rename_lock;
    let lib = Lib::new("Quest.nes", Some("nes"));
    let renamed = lib.root.join("nes").join("Quest (USA).nes");
    let mut writer_db = crate::Database::open_or_create(lib.db.path()).unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let id = lib.id;
    std::thread::scope(|scope| {
        let stop = &stop;
        let writer = scope.spawn(move || {
            let mut writes = 0u32;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                // Busy answers are fine: the writer just tries again.
                if writer_db.set_manual_platform(id, "nes").is_ok() {
                    writes += 1;
                }
            }
            writes
        });
        for round in 0..15 {
            let preview =
                preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &none()).unwrap();
            let mut tries = 0;
            let outcome = loop {
                tries += 1;
                match apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()) {
                    Ok(outcome) => break outcome,
                    Err(why) => {
                        assert!(
                            (crate::database::library_titles::is_library_busy(&why)
                                || crate::database::says_library_is_busy(&why)
                                || why.contains("saving something else"))
                                && tries < 20,
                            "round {round}: only a busy library may refuse: {why}"
                        );
                        assert!(
                            lib.game.exists() && !renamed.exists(),
                            "round {round}: a refused rename changed nothing: {why}"
                        );
                    }
                }
            };
            assert!(renamed.exists() && !lib.game.exists(), "round {round}");
            assert_eq!(lib.id_at(&renamed), Some(lib.id), "round {round}");
            let mut undone = false;
            for _ in 0..20 {
                if super::game_rename::undo_rename_group(
                    &lib.journal(),
                    &outcome.transaction.transaction_id,
                    &no_cancel(),
                )
                .is_ok()
                {
                    undone = true;
                    break;
                }
                assert!(
                    renamed.exists() && !lib.game.exists(),
                    "round {round}: a refused Undo changed nothing"
                );
            }
            assert!(undone, "round {round}: Undo gets through");
            assert!(lib.game.exists() && !renamed.exists(), "round {round}");
            assert_eq!(lib.id_at(&lib.game), Some(lib.id), "round {round}");
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let writes = writer.join().unwrap();
        assert!(writes > 0, "the writer really ran beside the renames");
    });
    let (journals, problems) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    assert!(problems.is_empty(), "History readable: {problems:?}");
    for record in &journals {
        assert!(
            rename_lock(record).is_none(),
            "nothing locked: {:?}",
            record.state
        );
    }
}

/// ORACLE review B1 (2026-12-25): for every state recovery knows, a record
/// that moved nothing locks nothing (the same game can be renamed again),
/// and a record that locks a game names a way out that frees it: the card's
/// Undo (or History's Try Undo again) puts the files and the library row
/// back and the lock is gone.
#[test]
fn every_locked_record_has_a_way_out_that_frees_its_games() {
    use super::game_rename::{WayOut, refuse_if_unfinished_rename, rename_lock};
    use crate::dat::rename_apply::model::EntryState;
    let states = [
        TransactionState::Planned,
        TransactionState::Applying,
        TransactionState::ApplyFailed,
        TransactionState::RollingBack,
        TransactionState::RollbackFailed,
        TransactionState::Finalising,
    ];
    #[derive(Debug, Clone, Copy)]
    enum Shape {
        NothingMoved,
        Moved,
        InFlight,
    }
    for state in states {
        for shape in [Shape::NothingMoved, Shape::Moved, Shape::InFlight] {
            let case = format!("{state:?} {shape:?}");
            let lib = Lib::new("Quest.nes", Some("nes"));
            let saves_dir = lib.temp.path().join("ra-states");
            std::fs::create_dir_all(&saves_dir).unwrap();
            let save = saves_dir.join("Quest.state");
            std::fs::write(&save, b"quest progress").unwrap();
            let preview =
                preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &saves_in(&saves_dir))
                    .unwrap();
            let outcome = apply_game_rename(
                &preview,
                &lib.db,
                &lib.journal(),
                &no_cancel(),
                &saves_in(&saves_dir),
            )
            .unwrap();
            let renamed_game = lib.root.join("nes").join("Quest (USA).nes");
            let mut left = outcome.transaction.clone();
            left.state = state;
            match shape {
                Shape::NothingMoved => {
                    super::game_rename::undo_rename_group(
                        &lib.journal(),
                        &outcome.transaction.transaction_id,
                        &no_cancel(),
                    )
                    .unwrap();
                    for entry in &mut left.entries {
                        entry.state = EntryState::Planned;
                        entry.applied_at_unix = None;
                    }
                }
                Shape::Moved => {}
                Shape::InFlight => {
                    let game = left
                        .entries
                        .iter()
                        .position(|e| !e.unknown.contains_key(super::game_rename::SAVE_ENTRY_KEY))
                        .unwrap();
                    left.entries[game].state = EntryState::Applying;
                }
            }
            if let Err(why) =
                crate::dat::rename_apply::journal::write_journal(&lib.journal(), &left)
            {
                // Finalising is reached only from Applied: a record that was
                // put back can never be in it.
                assert!(
                    state == TransactionState::Finalising && matches!(shape, Shape::NothingMoved),
                    "{case}: {why}"
                );
                continue;
            }
            let preview_again = preview_game_rename(
                &lib.db,
                if renamed_game.exists() {
                    &renamed_game
                } else {
                    &lib.game
                },
                "Quest (Europe)",
                1,
                &saves_in(&saves_dir),
            );
            match (shape, rename_lock(&left)) {
                (Shape::NothingMoved, lock) => {
                    assert!(lock.is_none(), "{case}: nothing moved locks nothing");
                    let preview_again = preview_again.expect("preview");
                    refuse_if_unfinished_rename(&preview_again, &lib.journal())
                        .unwrap_or_else(|why| panic!("{case}: refused: {why}"));
                }
                (_, None) => {
                    // Not locked: the record is finished as far as the games
                    // go (e.g. a settled state); the game can be renamed.
                    if let Ok(preview_again) = preview_again {
                        refuse_if_unfinished_rename(&preview_again, &lib.journal())
                            .unwrap_or_else(|why| panic!("{case}: refused: {why}"));
                    }
                }
                (_, Some((_, way))) if state == TransactionState::Finalising => {
                    // Only a MAME rebuild finalises; History names its page.
                    assert_eq!(way, WayOut::History, "{case}");
                }
                (_, Some((_, way))) => {
                    let expected = if state == TransactionState::RollbackFailed {
                        WayOut::HistoryTryAgain
                    } else {
                        WayOut::Card
                    };
                    assert_eq!(way, expected, "{case}");
                    super::game_rename::undo_rename_group(
                        &lib.journal(),
                        &left.transaction_id,
                        &no_cancel(),
                    )
                    .unwrap_or_else(|why| panic!("{case}: the way out failed: {why}"));
                    assert!(lib.game.exists() && !renamed_game.exists(), "{case}");
                    assert_eq!(std::fs::read(&save).unwrap(), b"quest progress", "{case}");
                    assert_eq!(lib.id_at(&lib.game), Some(lib.id), "{case}");
                    let (journals, _) =
                        crate::dat::rename_apply::journal::list_journals(&lib.journal());
                    for journal in &journals {
                        assert!(rename_lock(journal).is_none(), "{case}: freed");
                    }
                }
            }
        }
    }
}

/// ORACLE 2026-12-25 (J2): a record that says every item is still Planned
/// while one game is in fact already under its new name. The press never
/// trusts the record over the disk: it names that game and changes nothing.
#[test]
fn an_all_planned_record_whose_game_already_moved_is_refused_by_name() {
    use crate::dat::rename_apply::model::EntryState;
    let lib = Lib::new("Quest.nes", Some("nes"));
    let states = lib.temp.path().join("ra-states");
    std::fs::create_dir_all(&states).unwrap();
    let preview =
        preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &saves_in(&states)).unwrap();
    let outcome = apply_game_rename(
        &preview,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &saves_in(&states),
    )
    .unwrap();
    let renamed_game = lib.root.join("nes").join("Quest (USA).nes");
    assert!(renamed_game.exists() && !lib.game.exists());
    let mut left = outcome.transaction.clone();
    left.state = TransactionState::Applying;
    for entry in &mut left.entries {
        entry.state = EntryState::Planned;
        entry.applied_at_unix = None;
    }
    crate::dat::rename_apply::journal::write_journal(&lib.journal(), &left).unwrap();
    let said =
        super::game_rename::undo_rename_group(&lib.journal(), &left.transaction_id, &no_cancel());
    let why = said.expect_err("refused: the record is behind the disk");
    assert!(why.starts_with("Nothing was changed."), "{why}");
    assert!(why.contains("Quest (USA).nes"), "{why}");
    // Nothing moved and the record is left exactly as it was.
    assert!(renamed_game.exists() && !lib.game.exists());
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let still = journals
        .iter()
        .find(|j| j.transaction_id == left.transaction_id)
        .unwrap();
    assert_eq!(still.state, TransactionState::Applying);
    assert!(still.entries.iter().all(|e| e.state == EntryState::Planned));
}

/// Two real-world record shapes: a rename
/// stopped before any game was renamed, and an Undo that was itself
/// interrupted. Each locks its games (unfinished_rename_paths); the card's
/// Undo settles it, puts every name back and frees the games.
#[test]
fn undo_frees_the_games_of_a_rename_stopped_before_any_game_and_of_an_interrupted_undo() {
    use crate::dat::rename_apply::model::EntryState;
    for interrupted_undo in [false, true] {
        let lib = Lib::new("Quest.nes", Some("nes"));
        let states = lib.temp.path().join("ra-states");
        std::fs::create_dir_all(&states).unwrap();
        let save = states.join("Quest.state");
        std::fs::write(&save, b"quest progress").unwrap();
        let preview =
            preview_game_rename(&lib.db, &lib.game, "Quest (USA)", 1, &saves_in(&states)).unwrap();
        let outcome = apply_game_rename(
            &preview,
            &lib.db,
            &lib.journal(),
            &no_cancel(),
            &saves_in(&states),
        )
        .unwrap();
        let renamed_game = lib.root.join("nes").join("Quest (USA).nes");
        let renamed_save = states.join("Quest (USA).state");
        let mut left = outcome.transaction.clone();
        if interrupted_undo {
            // The Undo put the save back, then stopped before the game.
            std::fs::rename(&renamed_save, &save).unwrap();
            left.state = TransactionState::RollingBack;
            for entry in &mut left.entries {
                if entry
                    .unknown
                    .contains_key(super::game_rename::SAVE_ENTRY_KEY)
                {
                    entry.state = EntryState::RolledBack;
                    entry.rolled_back_at_unix = Some(1);
                }
            }
        } else {
            // Nothing was renamed before the run ended: files and library
            // both at the old names (a real Undo puts both back), while the
            // record still says the rename is under way.
            super::game_rename::undo_rename_group(
                &lib.journal(),
                &outcome.transaction.transaction_id,
                &no_cancel(),
            )
            .unwrap();
            assert!(lib.game.exists() && save.exists() && !renamed_save.exists());
            left.state = TransactionState::Applying;
            for entry in &mut left.entries {
                entry.state = EntryState::Planned;
                entry.applied_at_unix = None;
            }
        }
        crate::dat::rename_apply::journal::write_journal(&lib.journal(), &left).unwrap();
        assert!(
            super::game_rename::unfinished_rename_paths(&left).is_some(),
            "locked until settled ({interrupted_undo})"
        );
        let said = super::game_rename::undo_rename_group(
            &lib.journal(),
            &left.transaction_id,
            &no_cancel(),
        )
        .unwrap_or_else(|why| panic!("undo ({interrupted_undo}): {why}"));
        assert_eq!(
            said == super::game_rename::NOTHING_WAS_CHANGED,
            !interrupted_undo,
            "{said}"
        );
        assert!(lib.game.exists() && !renamed_game.exists());
        assert_eq!(std::fs::read(&save).unwrap(), b"quest progress");
        assert_eq!(lib.id_at(&lib.game), Some(lib.id));
        let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
        for journal in &journals {
            assert_eq!(
                super::game_rename::unfinished_rename_paths(journal),
                None,
                "freed ({interrupted_undo})"
            );
        }
    }
}

/// ORACLE review B2 (2026-12-25), the two conditions for waiting. The gate
/// closes exactly before the checkpoint that puts the games in flight, when
/// the library is already reserved for the first of them. While the step
/// waits, the library is free for everybody else; and a game changed during
/// the wait is not moved on the check made before it.
#[test]
fn a_wait_holds_no_library_and_every_file_is_checked_again_after_it() {
    use std::cell::Cell;
    use std::rc::Rc;
    let library_free = Rc::new(Cell::new(false));
    let seen = library_free.clone();
    let (lib, olds, _, result, waits, _table) = one_step_with_gate_closing(
        std::time::Duration::from_secs(20),
        true,
        // The two records before any move, then the one that starts it.
        |checkpoints, _| checkpoints == 3,
        move |library, olds| {
            let other = rusqlite::Connection::open(library).unwrap();
            other
                .busy_timeout(std::time::Duration::from_millis(50))
                .unwrap();
            seen.set(other.execute_batch("BEGIN IMMEDIATE; ROLLBACK").is_ok());
            assert!(olds.iter().all(|old| old.exists()), "nothing moved yet");
            std::fs::write(&olds[0], b"NES\x1a changed while it waited").unwrap();
            true
        },
    );
    crate::dat::rename_apply::writer_gate::set_process_root_for_this_thread(None);
    assert_eq!(waits, 1, "it waited once");
    assert!(library_free.get(), "the library was free during the wait");
    assert!(result.is_err(), "the changed game is refused");
    assert_eq!(
        std::fs::read(&olds[0]).unwrap(),
        b"NES\x1a changed while it waited",
        "it stays where it is, as it is"
    );
    assert!(lib.id_at(&olds[0]).is_some(), "and the library says so");
}

/// The same moment, nothing else changed: the step completes as one applied
/// transaction, every game and save moved once.
#[test]
fn a_gate_closing_just_before_the_games_start_moving_only_delays_the_step() {
    let (lib, olds, before, result, waits, _table) = one_step_with_gate_closing(
        std::time::Duration::from_secs(20),
        true,
        |checkpoints, _| checkpoints == 3,
        |_, _| true,
    );
    crate::dat::rename_apply::writer_gate::set_process_root_for_this_thread(None);
    let id = result.expect("the step completes after the wait");
    assert_eq!(waits, 1);
    assert!(olds.iter().all(|old| !old.exists()));
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    assert_eq!(journals.len(), 1, "one transaction");
    assert_eq!(journals[0].state, TransactionState::Applied);
    super::game_rename::undo_rename_group(&lib.journal(), &id, &no_cancel()).unwrap();
    assert_eq!(
        snapshot(&lib.root.join("nes")),
        before,
        "Undo, byte for byte"
    );
}

/// An Undo that meets a closed gate between two games waits and then finishes.
/// (Inside one game the library is held, so it does not wait there: it stops,
/// says so, and the next press goes on; see
/// `an_undo_stopped_part_way_by_the_gate_says_what_is_true`.)
#[test]
fn an_undo_waits_for_the_gate_between_two_games_and_then_finishes() {
    use crate::dat::rename_apply::{gate_pause, writer_gate};
    let (lib, olds, before, result, _, table) =
        one_step_with_gate_closing_mid_way(std::time::Duration::from_secs(20), true);
    let id = result.expect("renamed");
    let root = table.path().to_path_buf();
    writer_gate::set_process_root_for_this_thread(Some(root.clone()));
    let waits = std::rc::Rc::new(std::cell::Cell::new(0usize));
    {
        // Another EmuWiz opens once the first game and its save are back AND
        // recorded: the second checkpoint that finds both on disk.
        let mut seen = 0usize;
        let (olds, root) = (olds.clone(), root.clone());
        let mut closed = false;
        gate_pause::hooks::BEFORE_CHECKPOINT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                let whole = olds
                    .iter()
                    .any(|old| old.exists() && old.with_extension("srm").exists());
                seen += usize::from(whole);
                if !closed && seen == 2 {
                    writer_gate::tests::add_process(&root, "emuwiz-cli", 4_970_001, "81");
                    closed = true;
                }
            }))
        });
    }
    {
        let (waits, root) = (waits.clone(), root.clone());
        gate_pause::hooks::ON_WAIT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                waits.set(waits.get() + 1);
                let _ = std::fs::remove_dir_all(root.join("4970001"));
            }))
        });
    }
    let pause = gate_pause::GatePause {
        bound: std::time::Duration::from_secs(20),
        poll: std::time::Duration::from_millis(100),
        ..Default::default()
    };
    let undone = gate_pause::during(pause, || {
        super::game_rename::undo_rename_group(&lib.journal(), &id, &no_cancel())
    });
    gate_pause::hooks::BEFORE_CHECKPOINT.with(|hook| *hook.borrow_mut() = None);
    gate_pause::hooks::ON_WAIT.with(|hook| *hook.borrow_mut() = None);
    writer_gate::set_process_root_for_this_thread(None);
    undone.unwrap_or_else(|why| panic!("Undo: {why}"));
    assert!(waits.get() >= 1, "it waited");
    assert_eq!(snapshot(&lib.root.join("nes")), before);
}

/// Refused before the first file moved: nothing was changed, so nothing is
/// said to be waiting, and the refusal does not guess the other one's version.
#[test]
fn a_refusal_before_the_first_move_leaves_nothing_waiting_to_follow() {
    use super::playlist_follow::{clear_follow_pending, pending_follow_count};
    use crate::dat::rename_apply::writer_gate;
    let second = std::time::Duration::from_secs(1);
    let (lib, olds, before, result, _, _table) =
        one_step_with_gate_closing(second, false, |_, _| true, |_, _| false);
    let refused = match result {
        Err(stopped) => stopped.message,
        Ok(id) => panic!("renamed: {id}"),
    };
    assert!(refused.contains("Nothing was changed"), "{refused}");
    assert!(
        refused.contains("could write to this library's folders"),
        "{refused}"
    );
    assert!(!refused.contains("older version"), "{refused}");
    assert!(olds.iter().all(|old| old.exists()));
    assert_eq!(snapshot(&lib.root.join("nes")), before);
    assert_eq!(pending_follow_count(&lib.journal()), 0);

    // An Undo refused before its first file adds nothing to what was owed.
    let (lib, _, _, result, _, table) =
        one_step_with_gate_closing_mid_way(std::time::Duration::from_secs(20), true);
    let id = result.expect("renamed");
    for owed in [1, 0] {
        if owed == 0 {
            clear_follow_pending(&lib.journal(), &id);
        }
        assert_eq!(pending_follow_count(&lib.journal()), owed);
        writer_gate::tests::add_process(table.path(), "emuwiz-cli", 4_970_002, "82");
        writer_gate::set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let undone = super::game_rename::undo_rename_group(&lib.journal(), &id, &no_cancel());
        writer_gate::set_process_root_for_this_thread(None);
        std::fs::remove_dir_all(table.path().join("4970002")).unwrap();
        assert!(undone.is_err());
        assert_eq!(pending_follow_count(&lib.journal()), owed);
    }
}

/// A CD32 game with its NVRAM save in RetroArch's save
/// folder was refused ("could belong to another game"), although no other
/// game is named like it. The save now goes with the game, undoably.
#[test]
fn a_cd32_nvram_save_in_the_save_folder_goes_with_its_game() {
    let lib = Lib::new("Space Game (1994).zip", Some("cd32"));
    let ra = lib.temp.path().join("ra-saves");
    std::fs::create_dir_all(&ra).unwrap();
    std::fs::write(ra.join("Space Game (1994).nvr"), b"nvram").unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "Space Game (Europe)", 1, &saves_in(&ra))
        .expect("a CD32 NVRAM save is this game's save");
    assert_eq!(preview.saves.len(), 1);
    assert_eq!(
        preview.saves[0].destination,
        ra.join("Space Game (Europe).nvr")
    );
    // Still refused when another library game has the same name.
    let twin = lib.root.join("cd32-copy").join("Space Game (1994).zip");
    std::fs::create_dir_all(twin.parent().unwrap()).unwrap();
    std::fs::write(&twin, b"PK synthetic twin").unwrap();
    let mut db = crate::Database::open_or_create(lib.temp.path().join("library.sqlite3")).unwrap();
    let folder_id = db.list_source_folders().unwrap()[0].id;
    let archive = crate::Archive::from_path_in_root(&twin, &lib.root).unwrap();
    db.upsert_archive(folder_id, &lib.root, &archive).unwrap();
    let error = preview_game_rename(&lib.db, &lib.game, "Space Game (Europe)", 1, &saves_in(&ra))
        .unwrap_err();
    assert!(error.contains("cannot be told apart"), "{error}");
    assert_eq!(
        std::fs::read(ra.join("Space Game (1994).nvr")).unwrap(),
        b"nvram"
    );
}

/// A Neo Geo Pocket game's flash save (`.ngf`) in the save folder goes with
/// it, as the save code already treats it as a battery save.
#[test]
fn a_neo_geo_pocket_flash_save_goes_with_its_game() {
    let lib = Lib::new("Pocket Game (Japan).zip", Some("Neo Geo Pocket Color"));
    let ra = lib.temp.path().join("ra-saves");
    std::fs::create_dir_all(&ra).unwrap();
    std::fs::write(ra.join("Pocket Game (Japan).ngf"), b"flash").unwrap();
    let preview = preview_game_rename(&lib.db, &lib.game, "Pocket Game (World)", 1, &saves_in(&ra))
        .expect("an NGP flash save is this game's save");
    assert_eq!(preview.saves.len(), 1);
    assert_eq!(
        preview.saves[0].destination,
        ra.join("Pocket Game (World).ngf")
    );
}

/// Where a save's owner cannot be told, the one-game Rename offers to keep
/// the save where it is, skip the game, or rename the save too after an
/// explicit tick; journalled and undoable.
#[test]
fn a_save_whose_owner_cannot_be_told_is_kept_or_taken_by_choice_and_undone() {
    use super::game_rename::{
        UNCERTAIN_SAVES_UNCHOSEN, UncertainSaveChoice, preview_game_rename_asking,
    };
    let setup = || {
        let lib = Lib::new("Zelda.nes", Some("nes"));
        let ra = lib.temp.path().join("ra-saves");
        std::fs::create_dir_all(&ra).unwrap();
        std::fs::write(ra.join("Zelda.srm"), b"sure").unwrap();
        std::fs::write(ra.join("Zelda.Quest.srm"), b"whose?").unwrap();
        (lib, ra)
    };
    let undo = |lib: &Lib, outcome: &crate::dat::rename_apply::ApplyOutcome, root: &Path| {
        let mut reopened =
            super::open_history_transaction_for_undo(&lib.journal(), &outcome.transaction).unwrap();
        let undone =
            rollback_organisation_transaction(&mut reopened, &lib.journal(), &no_cancel(), root)
                .unwrap();
        assert_eq!(undone.rollback.result, RollbackResult::FullyRolledBack);
    };
    // The ordinary preview still refuses; the asking one lists the save.
    let (lib, ra) = setup();
    let error =
        preview_game_rename(&lib.db, &lib.game, "Zelda (USA)", 1, &saves_in(&ra)).unwrap_err();
    assert!(error.contains("could belong to another game"), "{error}");
    let mut preview =
        preview_game_rename_asking(&lib.db, &lib.game, "Zelda (USA)", 1, &saves_in(&ra), false)
            .unwrap();
    assert_eq!(preview.saves.len(), 1);
    assert_eq!(preview.uncertain_saves.len(), 1);
    assert_eq!(
        preview.uncertain_saves[0].source,
        ra.join("Zelda.Quest.srm")
    );
    // Skip = no choice: Apply changes nothing.
    let error = apply_game_rename(
        &preview,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &saves_in(&ra),
    )
    .unwrap_err();
    assert_eq!(error, UNCERTAIN_SAVES_UNCHOSEN);
    assert!(lib.game.exists());
    assert!(ra.join("Zelda.srm").exists());

    // Keep the save where it is: the game and its sure save are renamed.
    preview
        .choose_for_uncertain_saves(UncertainSaveChoice::LeaveInPlace)
        .unwrap();
    assert!(
        preview
            .choose_for_uncertain_saves(UncertainSaveChoice::RenameWithGame)
            .is_err()
    );
    let outcome = apply_game_rename(
        &preview,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &saves_in(&ra),
    )
    .unwrap();
    assert!(lib.root.join("nes").join("Zelda (USA).nes").exists());
    assert_eq!(std::fs::read(ra.join("Zelda (USA).srm")).unwrap(), b"sure");
    assert_eq!(
        std::fs::read(ra.join("Zelda.Quest.srm")).unwrap(),
        b"whose?"
    );
    undo(&lib, &outcome, &preview.source_root);
    assert!(lib.game.exists());
    assert_eq!(std::fs::read(ra.join("Zelda.srm")).unwrap(), b"sure");
    assert_eq!(
        std::fs::read(ra.join("Zelda.Quest.srm")).unwrap(),
        b"whose?"
    );

    // Ticked "this is this game's save": renamed with it, Undo puts it back.
    let (lib, ra) = setup();
    let mut preview =
        preview_game_rename_asking(&lib.db, &lib.game, "Zelda (USA)", 1, &saves_in(&ra), false)
            .unwrap();
    preview
        .choose_for_uncertain_saves(UncertainSaveChoice::RenameWithGame)
        .unwrap();
    let outcome = apply_game_rename(
        &preview,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &saves_in(&ra),
    )
    .unwrap();
    assert_eq!(
        std::fs::read(ra.join("Zelda (USA).Quest.srm")).unwrap(),
        b"whose?"
    );
    assert!(!ra.join("Zelda.Quest.srm").exists());
    undo(&lib, &outcome, &preview.source_root);
    assert_eq!(
        std::fs::read(ra.join("Zelda.Quest.srm")).unwrap(),
        b"whose?"
    );
    assert_eq!(std::fs::read(ra.join("Zelda.srm")).unwrap(), b"sure");
    assert!(lib.game.exists());

    // A choice made after the approval makes it a different preview.
    let (lib, ra) = setup();
    let mut preview =
        preview_game_rename_asking(&lib.db, &lib.game, "Zelda (USA)", 1, &saves_in(&ra), false)
            .unwrap();
    let early = approve_preview(&[&preview], ApprovalSurface::RenamePageButton);
    preview
        .choose_for_uncertain_saves(UncertainSaveChoice::RenameWithGame)
        .unwrap();
    let error = super::game_rename::apply_game_rename(
        &preview,
        &early,
        &lib.db,
        &lib.journal(),
        &no_cancel(),
        &saves_in(&ra),
    )
    .unwrap_err();
    assert!(error.contains("different preview"), "{error}");
    assert_eq!(
        std::fs::read(ra.join("Zelda.Quest.srm")).unwrap(),
        b"whose?"
    );
}

/// A preview reads no game, however large: Rename reads each file, once.
#[test]
fn a_preview_reads_no_game_however_large() {
    use crate::dat::rename_apply::identity::full_reads;
    let lib = Lib::new("Old.nes", Some("nes"));
    // 64 GiB without a byte on disk: reading it would take minutes.
    let big = lib.root.join("nes").join("Big.iso");
    let file = std::fs::File::create(&big).unwrap();
    file.set_len(64 * 1024 * 1024 * 1024).unwrap();
    drop(file);
    let mut db = crate::Database::open_existing(lib.db.path()).unwrap();
    let folder = db.list_source_folders().unwrap()[0].id;
    let archive = crate::Archive::from_path_in_root(&big, &lib.root).unwrap();
    let id = db
        .upsert_archive(folder, &lib.root, &archive)
        .unwrap()
        .archive_id;
    db.set_manual_platform(id, "ps2").unwrap();
    let before = full_reads();
    let preview = preview_game_rename(&lib.db, &big, "Bigger", 1, &none()).unwrap();
    assert_eq!(preview.new_file_name, "Bigger.iso");
    assert_eq!(full_reads(), before);
}

#[test]
fn a_disc_sets_preview_reads_none_of_its_files() {
    use crate::dat::rename_apply::identity::full_reads;
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let before = full_reads();
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Final Fantasy", 1, &none()).unwrap();
    assert_eq!(full_reads(), before);
    // A track changed since, though its size and times look the same.
    let track = lib.root.join("nes").join("Final (Disc 2).bin");
    rewrite_unseen(&track, b"TRACK DATA 2");
    let refused =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap_err();
    assert!(refused.contains("changed since"), "{refused}");
    assert!(m3u.exists() && track.exists());
}

/// Writes other bytes of the same length and puts the modified time back.
fn rewrite_unseen(path: &Path, bytes: &[u8]) {
    let before = std::fs::metadata(path).unwrap();
    assert_eq!(before.len(), bytes.len() as u64);
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(path, bytes).unwrap();
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(before.modified().unwrap())
        .unwrap();
}

#[test]
fn a_game_rewritten_after_the_preview_is_refused_though_its_size_and_time_are_the_same() {
    let lib = Lib::new("Old.nes", Some("nes"));
    let preview = preview_game_rename(&lib.db, &lib.game, "New", 1, &none()).unwrap();
    let other = b"NES\x1a SYNTHETIC ROM";
    rewrite_unseen(&lib.game, other);
    let refused =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap_err();
    assert!(refused.contains("changed since"), "{refused}");
    assert_eq!(std::fs::read(&lib.game).unwrap(), other);
    assert!(!lib.root.join("nes").join("New.nes").exists());
}

/// The library is asked again at Rename: an entry that is no longer the one
/// the preview showed refuses it.
#[test]
fn a_library_entry_changed_since_the_preview_refuses_the_rename() {
    let lib = Lib::new("Old.nes", Some("nes"));
    let mut preview = preview_game_rename(&lib.db, &lib.game, "New", 1, &none()).unwrap();
    let binding = preview.plan.entries[0].catalogue_binding.as_mut().unwrap();
    binding["archive"] = serde_json::json!(lib.id + 1);
    let refused =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap_err();
    assert!(refused.contains("changed since the preview"), "{refused}");
    assert!(lib.game.exists());
}

/// One saved check of `path`, as an audit stores it; returns its row.
fn saved_check(lib: &Lib, path: &Path) -> i64 {
    use crate::identity_source::hashing::FileFingerprint;
    let facts = serde_json::json!({
        "audit_file": FileFingerprint::observe(path).unwrap(),
        "disc_members": [],
        "archive_member": null,
    });
    let c = rusqlite::Connection::open(lib.db.path()).unwrap();
    c.execute(
        "INSERT INTO library_dat_identities(archive_id,dat_source_id,verification_state,completeness,audited_at,facts_json,created_at,updated_at) \
         VALUES(?1,'fixture','verified_single_match','exhaustive','t',?2,'t','t')",
        rusqlite::params![lib.id_at(path).unwrap(), serde_json::to_vec(&facts).unwrap()],
    )
    .unwrap();
    c.last_insert_rowid()
}

/// The file a saved check names, and whether that file is still as checked.
fn check_names(lib: &Lib, row: i64) -> (PathBuf, bool) {
    use crate::dat::library_identity_summary::DiscFileState;
    use crate::identity_source::hashing::FileFingerprint;
    let c = rusqlite::Connection::open(lib.db.path()).unwrap();
    let facts: Vec<u8> = c
        .query_row(
            "SELECT facts_json FROM library_dat_identities WHERE id=?1",
            [row],
            |r| r.get(0),
        )
        .unwrap();
    let facts: serde_json::Value = serde_json::from_slice(&facts).unwrap();
    let file: FileFingerprint = serde_json::from_value(facts["audit_file"].clone()).unwrap();
    let current = DiscFileState::of(&file) == DiscFileState::Unchanged;
    (file.path, current)
}

/// A set previewed without reading it renames and undoes whole, whether the
/// library lists its tracks as games or not, and their saved checks follow.
#[test]
fn a_disc_set_renames_with_and_without_library_rows_for_its_tracks() {
    for listed in [true, false] {
        let mut lib = Lib::new("other.nes", Some("nes"));
        let m3u = multi_disc_set(&mut lib);
        let dir = lib.root.join("nes");
        let tracks = [1, 2].map(|disc| dir.join(format!("Final (Disc {disc}).bin")));
        let mut checks = Vec::new();
        if listed {
            for (track, disc) in tracks.iter().zip(1..) {
                let name = format!("Final (Disc {disc}).bin");
                let text = format!("track data {disc}");
                add_disc_file(&mut lib, &name, &text, Some("psx"));
                checks.push(saved_check(&lib, track));
            }
        }
        let before = snapshot(&dir);
        let preview = preview_disc_set_rename(&lib.db, &m3u, "Fantasy", 1, &none()).unwrap();
        let outcome =
            apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
        let renamed = [1, 2].map(|disc| dir.join(format!("Fantasy (Disc {disc}).bin")));
        for path in &renamed {
            assert!(path.exists());
            assert_eq!(lib.id_at(path).is_some(), listed);
        }
        assert!(lib.id_at(&dir.join("Fantasy (Disc 1).cue")).is_some());
        for (row, path) in checks.iter().zip(&renamed) {
            assert_eq!(check_names(&lib, *row), (path.clone(), true));
        }
        let mut transaction = outcome.transaction;
        let undo = rollback_organisation_transaction(
            &mut transaction,
            &lib.journal(),
            &no_cancel(),
            &lib.root,
        )
        .unwrap();
        assert_eq!(undo.rollback.result, RollbackResult::FullyRolledBack);
        assert_eq!(snapshot(&dir), before);
        for (row, path) in checks.iter().zip(&tracks) {
            assert_eq!(check_names(&lib, *row), (path.clone(), true));
        }
    }
}

#[test]
fn a_file_touched_or_replaced_since_the_preview_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    for replaced in [false, true] {
        let lib = Lib::new("Old.nes", Some("nes"));
        let preview = preview_game_rename(&lib.db, &lib.game, "New", 1, &none()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        if replaced {
            // The same bytes and time, in another file.
            let time = std::fs::metadata(&lib.game).unwrap().modified().unwrap();
            let other = lib.temp.path().join("other");
            std::fs::copy(&lib.game, &other).unwrap();
            let file = std::fs::File::options().write(true).open(&other).unwrap();
            file.set_modified(time).unwrap();
            std::fs::rename(&other, &lib.game).unwrap();
        } else {
            // Only the change time moves.
            let mode = std::fs::Permissions::from_mode(0o600);
            std::fs::set_permissions(&lib.game, mode).unwrap();
        }
        let refused = apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none())
            .unwrap_err();
        assert!(refused.contains("changed since"), "{refused}");
        assert!(lib.game.exists());
    }
}

/// Where a change could go unseen (a USB stick, a network drive) the preview
/// still reads the game, and Rename compares what it read.
#[test]
fn storage_that_hides_changes_is_still_read_at_the_preview() {
    use crate::dat::rename_apply::identity::full_reads;
    use crate::identity_source::hashing::FILESYSTEM_TYPE;
    struct Real;
    impl Drop for Real {
        fn drop(&mut self) {
            FILESYSTEM_TYPE.with(|kind| kind.set(None));
        }
    }
    let lib = Lib::new("Old.nes", Some("nes"));
    let _real = Real;
    FILESYSTEM_TYPE.with(|kind| kind.set(Some(0x4d44)));
    let before = full_reads();
    let preview = preview_game_rename(&lib.db, &lib.game, "New", 1, &none()).unwrap();
    assert!(full_reads() > before);
    assert!(preview.plan.entries[0].deferred_capture.is_none());
    rewrite_unseen(&lib.game, b"NES\x1a SYNTHETIC ROM");
    assert!(apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).is_err());
    assert!(lib.game.exists() && !lib.root.join("nes").join("New.nes").exists());
}

#[test]
fn a_game_no_longer_in_the_library_is_not_renamed() {
    let lib = Lib::new("Old.nes", Some("nes"));
    let preview = preview_game_rename(&lib.db, &lib.game, "New", 1, &none()).unwrap();
    rusqlite::Connection::open(lib.db.path())
        .unwrap()
        .execute_batch("PRAGMA foreign_keys=OFF; DELETE FROM archives;")
        .unwrap();
    assert!(apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).is_err());
    assert!(lib.game.exists());
}

/// The hashes an audit saves for `bytes`, as far as these tests need them.
fn saved_hashes(bytes: &[u8]) -> serde_json::Value {
    serde_json::json!({
        "size_bytes": bytes.len(),
        "crc32": null,
        "md5": null,
        "sha1": null,
        "sha256": crate::dat::rename_apply::sheet_text::digest(bytes),
    })
}

/// A saved check of a whole disc: its sheet and that sheet's track.
fn saved_disc_check(lib: &Lib, cue: &Path) -> i64 {
    use crate::identity_source::hashing::FileFingerprint;
    let files = [cue.to_path_buf(), cue.with_extension("bin")];
    let observed: Vec<_> = files
        .iter()
        .map(|path| FileFingerprint::observe(path).unwrap())
        .collect();
    let hashes: Vec<_> = files
        .iter()
        .map(|path| saved_hashes(&std::fs::read(path).unwrap()))
        .collect();
    let facts = serde_json::json!({
        "audit_file": observed[0],
        "audited_hashes": hashes[0],
        "disc_members": observed,
        "disc_member_hashes": hashes,
        "untouched": "every other fact stays as it was",
    });
    let c = rusqlite::Connection::open(lib.db.path()).unwrap();
    c.execute(
        "INSERT INTO library_dat_identities(archive_id,dat_source_id,verification_state,completeness,audited_at,facts_json,created_at,updated_at) \
         VALUES(?1,'fixture','verified_single_match','exhaustive','t',?2,'t','t')",
        rusqlite::params![lib.id_at(cue).unwrap(), serde_json::to_vec(&facts).unwrap()],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn saved_facts(lib: &Lib, row: i64) -> serde_json::Value {
    let c = rusqlite::Connection::open(lib.db.path()).unwrap();
    let facts: Vec<u8> = c
        .query_row(
            "SELECT facts_json FROM library_dat_identities WHERE id=?1",
            [row],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_slice(&facts).unwrap()
}

/// The saved check vouches for the disc of `cue` as it is on the disk now.
fn assert_disc_checked(lib: &Lib, row: i64, cue: &Path) {
    use crate::dat::library_identity_summary::DiscFileState;
    use crate::identity_source::hashing::FileFingerprint;
    let facts = saved_facts(lib, row);
    let files = [cue.to_path_buf(), cue.with_extension("bin")];
    let recorded: Vec<FileFingerprint> =
        serde_json::from_value(facts["disc_members"].clone()).unwrap();
    assert_eq!(recorded.len(), files.len());
    for ((recorded, file), hashes) in recorded
        .iter()
        .zip(&files)
        .zip(facts["disc_member_hashes"].as_array().unwrap())
    {
        assert_eq!(&recorded.path, file);
        assert_eq!(DiscFileState::of(recorded), DiscFileState::Unchanged);
        assert_eq!(hashes, &saved_hashes(&std::fs::read(file).unwrap()));
    }
    assert_eq!(facts["audit_file"], facts["disc_members"][0]);
    assert_eq!(facts["audited_hashes"], facts["disc_member_hashes"][0]);
    assert_eq!(facts["untouched"], "every other fact stays as it was");
}

fn undo_set(lib: &Lib, outcome: crate::dat::rename_apply::ApplyOutcome) -> RollbackResult {
    let mut transaction = outcome.transaction;
    rollback_organisation_transaction(&mut transaction, &lib.journal(), &no_cancel(), &lib.root)
        .unwrap()
        .rollback
        .result
}

/// Renaming a disc writes its new names into its sheets. The discs are the
/// ones that were checked, so their saved checks follow, for each disc of a
/// playlist, and go back with Undo: nothing has to be checked again.
#[test]
fn saved_disc_checks_follow_the_sheets_a_rename_rewrites_and_undo() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let dir = lib.root.join("nes");
    let cues = [1, 2].map(|disc| dir.join(format!("Final (Disc {disc}).cue")));
    let checks = [&cues[0], &cues[1]].map(|cue| saved_disc_check(&lib, cue));
    let before = checks.map(|row| saved_facts(&lib, row)["disc_member_hashes"].clone());
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Fantasy", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    for (row, disc) in checks.iter().zip(1..) {
        let cue = dir.join(format!("Fantasy (Disc {disc}).cue"));
        let text = std::fs::read_to_string(&cue).unwrap();
        assert!(text.contains("Fantasy (Disc"), "{text}");
        assert_disc_checked(&lib, *row, &cue);
    }
    assert_eq!(undo_set(&lib, outcome), RollbackResult::FullyRolledBack);
    for ((row, cue), hashes) in checks.iter().zip(&cues).zip(before) {
        assert_disc_checked(&lib, *row, cue);
        assert_eq!(saved_facts(&lib, *row)["disc_member_hashes"], hashes);
    }
}

/// Where the audited file is a track, the audited hashes are that track's: a
/// rewritten sheet changes only its own entry among the disc's files.
#[test]
fn a_rewritten_sheet_leaves_another_audited_files_hashes_alone() {
    use crate::identity_source::hashing::FileFingerprint;
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let dir = lib.root.join("nes");
    let cue = dir.join("Final (Disc 1).cue");
    let row = saved_disc_check(&lib, &cue);
    let track = cue.with_extension("bin");
    let mut facts = saved_facts(&lib, row);
    facts["audit_file"] = serde_json::to_value(FileFingerprint::observe(&track).unwrap()).unwrap();
    facts["audited_hashes"] = saved_hashes(&std::fs::read(&track).unwrap());
    rusqlite::Connection::open(lib.db.path())
        .unwrap()
        .execute(
            "UPDATE library_dat_identities SET facts_json=?1 WHERE id=?2",
            rusqlite::params![serde_json::to_vec(&facts).unwrap(), row],
        )
        .unwrap();
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Fantasy", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let renamed = std::fs::read(dir.join("Fantasy (Disc 1).cue")).unwrap();
    let after = saved_facts(&lib, row);
    assert_eq!(after["audited_hashes"], facts["audited_hashes"]);
    assert_eq!(after["disc_member_hashes"][0], saved_hashes(&renamed));
    assert_eq!(undo_set(&lib, outcome), RollbackResult::FullyRolledBack);
    let undone = saved_facts(&lib, row);
    assert_eq!(undone["audited_hashes"], facts["audited_hashes"]);
    assert_eq!(undone["disc_member_hashes"], facts["disc_member_hashes"]);
}

/// A check that was out of date before the rename is not made good by it.
#[test]
fn a_stale_disc_check_is_not_made_current_by_a_rename() {
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let dir = lib.root.join("nes");
    let cue = dir.join("Final (Disc 1).cue");
    let row = saved_disc_check(&lib, &cue);
    rewrite_unseen(&dir.join("Final (Disc 1).bin"), b"TRACK DATA 1");
    let before = saved_facts(&lib, row);
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Fantasy", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    assert_eq!(saved_facts(&lib, row), before);
    assert_eq!(undo_set(&lib, outcome), RollbackResult::FullyRolledBack);
    assert_eq!(saved_facts(&lib, row), before);
}

/// A sheet or track someone changed after the rename keeps the check out of
/// date: only the rename's own rewrite is known to leave the disc as it was.
#[test]
fn a_disc_changed_after_the_rename_is_not_called_checked() {
    use crate::dat::library_identity_summary::DiscFileState;
    use crate::identity_source::hashing::FileFingerprint;
    let mut lib = Lib::new("other.nes", Some("nes"));
    let m3u = multi_disc_set(&mut lib);
    let dir = lib.root.join("nes");
    let row = saved_disc_check(&lib, &dir.join("Final (Disc 1).cue"));
    let preview = preview_disc_set_rename(&lib.db, &m3u, "Fantasy", 1, &none()).unwrap();
    let outcome =
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
    let cue = dir.join("Fantasy (Disc 1).cue");
    let mut text = std::fs::read(&cue).unwrap();
    text.extend_from_slice(b"REM edited\n");
    std::fs::write(&cue, text).unwrap();
    // Asked again, the rename's own step does not vouch for the edit either.
    let followed =
        crate::database::organisation_paths::follow_rewritten_sheets(&outcome.transaction);
    assert_eq!(followed, 0);
    let recorded: Vec<FileFingerprint> =
        serde_json::from_value(saved_facts(&lib, row)["disc_members"].clone()).unwrap();
    assert_ne!(DiscFileState::of(&recorded[0]), DiscFileState::Unchanged);
}

/// Adds a library game named `file` next to the others and returns its path.
fn add_named_game(lib: &mut Lib, file: &str) -> PathBuf {
    let folder = lib.db.list_source_folders().unwrap()[0].id;
    let path = lib.root.join("nes").join(file);
    std::fs::write(&path, format!("NES\x1a game {file}")).unwrap();
    let archive = crate::Archive::from_path_in_root(&path, &lib.root).unwrap();
    lib.db.upsert_archive(folder, &lib.root, &archive).unwrap();
    path
}

/// A list of proposals does not follow a link the library knows as a file (it
/// can lead to remote storage, and one folder can hold a thousand); a link it
/// does not know is still followed, and Apply follows every link itself.
#[test]
fn a_list_of_names_does_not_follow_links_to_known_games_but_apply_does() {
    use super::name_sources::{NameSource, RuleGame, preview_by_rule};
    let (mut lib, games, _) = three_games();
    let away = lib.root.parent().unwrap().join("away");
    std::fs::create_dir_all(away.join("folder")).unwrap();
    std::fs::write(away.join("Linked.nes"), "NES\x1a linked").unwrap();
    let link = lib.root.join("nes/Linked.nes");
    std::os::unix::fs::symlink(away.join("Linked.nes"), &link).unwrap();
    let archive = crate::Archive::from_path_in_root(&link, &lib.root).unwrap();
    let folder = lib.db.list_source_folders().unwrap()[0].id;
    lib.db.upsert_archive(folder, &lib.root, &archive).unwrap();
    assert_eq!(
        lib.db
            .paths_recorded_as_files(&[link.clone(), lib.root.join("nes/unknown.nes")])
            .unwrap(),
        [link.clone()].into()
    );
    // It leads to a folder now, which only following it can show.
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(away.join("folder"), &link).unwrap();

    let list = |lib: &Lib| {
        let chosen = [RuleGame {
            path: games[0].0.clone(),
            title: "A".into(),
            platform: "NES".into(),
        }];
        preview_by_rule(
            &lib.db,
            &chosen,
            &NameSource::FindReplace {
                find: "A".into(),
                replace: "A new".into(),
                case_sensitive: true,
            },
            &Default::default(),
            &Default::default(),
            1,
            &none(),
            false,
        )
    };
    let rows = list(&lib);
    assert!(rows[0].preview.is_ok(), "{rows:?}");
    let done = apply_by_rule_ok(&rows, &lib, &none(), false);
    let refused = done[0].1.as_ref().unwrap_err().to_string();
    assert!(refused.contains("is a linked folder"), "{refused}");
    assert!(games[0].0.exists(), "nothing was renamed");

    std::os::unix::fs::symlink(away.join("folder"), lib.root.join("nes/other")).unwrap();
    let why = list(&lib)[0].preview.as_ref().unwrap_err().clone();
    assert!(why.contains("other is a linked folder"), "{why}");
}

/// The names answered inside a scope (read once, binary search) are exactly
/// those the library's own query answers: a longer stem that starts with the
/// shorter one is found, a name that only shares letters or differs in case is
/// not, and the order is the library's.
#[test]
fn scoped_same_name_lookups_match_the_library_query() {
    let (mut lib, _, _) = three_games();
    for file in [
        "Bros.nes",
        "Bros. 3.nes",
        "Bros. 3 (USA).nes",
        "Brosx.nes",
        "bros.nes",
        "Bro.nes",
    ] {
        add_named_game(&mut lib, file);
    }
    for stem in [
        "Bros", "Bros. 3", "bros", "Bro", "B", "Brosx", "Nothing", "",
    ] {
        let direct = lib.db.present_archive_paths_named_after(stem).unwrap();
        let scoped = super::run_cache::scoped(|| {
            super::run_cache::present_paths_named_after(&lib.db, stem).unwrap()
        });
        assert_eq!(direct, scoped, "stem {stem:?}");
    }
    let names = |stem: &str| -> Vec<String> {
        super::run_cache::scoped(|| {
            super::run_cache::present_paths_named_after(&lib.db, stem).unwrap()
        })
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
    };
    assert_eq!(
        names("Bros"),
        ["Bros.nes", "Bros. 3.nes", "Bros. 3 (USA).nes"]
    );
    // "Bros. 3 (USA)" does not start with "Bros. 3." (a space, not a dot).
    assert_eq!(names("Bros. 3"), ["Bros. 3.nes"]);
    assert_eq!(names("bros"), ["bros.nes"]);
}

/// A scope answers from the library as it was when the scope began; the next
/// scope, and a question outside any scope, see a file added since.
#[test]
fn scoped_same_name_lookups_are_not_carried_to_the_next_scope() {
    let (mut lib, _, _) = three_games();
    add_named_game(&mut lib, "Bros.nes");
    let ask = |lib: &Lib| super::run_cache::present_paths_named_after(&lib.db, "Bros").unwrap();
    let mut added = None;
    let inside = super::run_cache::scoped(|| {
        let first = ask(&lib);
        added = Some(add_named_game(&mut lib, "Bros. 3.nes"));
        (first, ask(&lib))
    });
    assert_eq!(inside.0.len(), 1);
    assert_eq!(inside.1, inside.0, "one scope reads the names once");
    let next = super::run_cache::scoped(|| ask(&lib));
    assert_eq!(next.len(), 2);
    assert!(next.contains(added.as_ref().unwrap()));
    assert_eq!(
        ask(&lib),
        next,
        "outside a scope it asks the library directly"
    );
}

/// One Apply keeps one file-name index across its batches: a second batch
/// sees the first batch's new names without the library being read again, and
/// a batch that changed nothing (failed and put back) leaves the index
/// matching the library.
#[test]
fn an_operations_name_index_follows_each_batchs_renames() {
    let (mut lib, games, _) = three_games();
    add_named_game(&mut lib, "Bros.nes");
    add_named_game(&mut lib, "Bros. 3.nes");
    let (b_path, _, b_id) = games[1].clone();
    let ask = |lib: &Lib, stem: &str| {
        let mut files: Vec<String> = super::run_cache::present_paths_named_after(&lib.db, stem)
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        files.sort();
        files
    };
    super::run_cache::with_operation_names(|| {
        assert_eq!(ask(&lib, "Bros"), ["Bros. 3.nes", "Bros.nes"]);
        assert_eq!(ask(&lib, "B"), ["B.nes"]);
        // A game added after the list was read is not in it: it is not read again.
        let late = add_named_game(&mut lib, "Bros. 9.nes");
        let late_id = lib
            .db
            .find_archive_id_by_absolute_path(&late)
            .unwrap()
            .unwrap();
        assert_eq!(
            ask(&lib, "Bros"),
            ["Bros. 3.nes", "Bros.nes"],
            "the list is not read again"
        );
        // Batch one renames B to "Bros. 2" and tells the index.
        let preview = preview_game_rename(&lib.db, &b_path, "Bros. 2", 1, &none()).unwrap();
        apply_game_rename(&preview, &lib.db, &lib.journal(), &no_cancel(), &none()).unwrap();
        super::run_cache::names_changed(
            &lib.db,
            &[
                (b_id, vec![b"B.nes".to_vec(), b"Bros. 2.nes".to_vec()]),
                (late_id, vec![b"Bros. 9.nes".to_vec()]),
            ],
        );
        // Batch two's previews see batch one's names (and the late game), no rebuild.
        assert_eq!(ask(&lib, "B"), Vec::<String>::new());
        assert_eq!(
            ask(&lib, "Bros"),
            ["Bros. 2.nes", "Bros. 3.nes", "Bros. 9.nes", "Bros.nes"]
        );
        // A batch that changed nothing: the index still equals the library.
        super::run_cache::names_changed(
            &lib.db,
            &[(b_id, vec![b"Bros. 2.nes".to_vec(), b"Zzz.nes".to_vec()])],
        );
        for stem in ["Bros", "B", "Bros. 2", "Bros. 3", "Bros. 9", "Zzz"] {
            let mut direct: Vec<String> = lib
                .db
                .present_archive_paths_named_after(stem)
                .unwrap()
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            direct.sort();
            assert_eq!(ask(&lib, stem), direct, "stem {stem:?}");
        }
    });
    // The next operation reads the library afresh.
    super::run_cache::with_operation_names(|| {
        assert_eq!(ask(&lib, "Bros. 2"), ["Bros. 2.nes"]);
    });
}

/// A taken name is judged by what the last checks read of both files: no
/// file is read again for it. A file changed since, or never checked, is.
#[test]
fn a_taken_name_is_judged_by_the_saved_checks_and_read_only_without_them() {
    use super::game_rename::{COMPARED, RefusalKind, preview_rename_refusal};
    use crate::dat::library_identity_summary::*;
    use crate::identity_source::hashing::FileFingerprint;
    let mut lib = Lib::new("Game copy.nes", Some("nes"));
    let bytes = std::fs::read(&lib.game).unwrap();
    let held = lib.root.join("nes").join("Game (USA).nes");
    std::fs::write(&held, &bytes).unwrap();
    let folder = lib.db.list_source_folders().unwrap()[0].id;
    let archive = crate::Archive::from_path_in_root(&held, &lib.root).unwrap();
    let held_id = lib
        .db
        .upsert_archive(folder, &lib.root, &archive)
        .unwrap()
        .archive_id;
    lib.db.set_manual_platform(held_id, "nes").unwrap();
    let check = |lib: &mut Lib, id: i64, path: &Path, sha1: &str| {
        let saved = PersistedLibraryDatIdentity {
            verification_state: DatVerificationState::VerifiedSingleMatch {
                algorithm: "SHA-1".into(),
            },
            source: DatSourceProvenance {
                source_id: "fixture".into(),
                source_name: "Fixture".into(),
                ecosystem: None,
                variant: None,
                source_revision: None,
                catalogue_sha256: None,
                author: None,
                configured_platform: Some("nes".into()),
                catalogue_names: vec!["Fixture".into()],
                dat_path: "/dats/fixture.dat".into(),
            },
            canonical: DatCanonicalIdentity {
                canonical_dat_name: Some("Game (USA)".into()),
                canonical_rom_name: Some("Game (USA).nes".into()),
                region: None,
                revision: None,
            },
            hash_evidence: DatHashEvidenceSummary {
                matched_algorithm: Some("SHA-1".into()),
                matched_value: Some(sha1.into()),
                available_algorithms: vec!["SHA-1".into()],
            },
            ambiguous_candidates: Vec::new(),
            candidate_provenance: Vec::new(),
            matched_entries: Vec::new(),
            audited_hashes: LibraryItemHashes {
                size_bytes: None,
                crc32: None,
                md5: None,
                sha1: Some(sha1.into()),
                sha256: None,
            },
            audited_at: "2027-01-01T00:00:00Z".into(),
            completeness: DatAuditCompleteness::Exhaustive,
            archive_member: None,
            disc_members: Vec::new(),
            disc_member_hashes: Vec::new(),
            audit_file: Some(FileFingerprint::observe(path).unwrap()),
            raw_disks_as_dim: false,
            also_listed_as: Vec::new(),
            person_choice: None,
            saved_without_read_at: None,
        };
        lib.db.persist_library_dat_identity(id, &saved).unwrap();
    };
    let ask = |lib: &Lib| {
        COMPARED.with(|compared| compared.set(0));
        let refused = preview_rename_refusal(&lib.db, &lib.game, "Game (USA)", 1, &none(), false)
            .expect_err("the name is taken");
        (refused.kind, COMPARED.with(std::cell::Cell::get))
    };
    let conflict = Some(RefusalKind::Conflict(
        super::model::ConflictKind::DestinationExists,
    ));
    // No saved checks: both files are read.
    assert_eq!(ask(&lib), (Some(RefusalKind::ExtraCopy), 1));
    let (one, other) = ("a".repeat(40), "b".repeat(40));
    let (id, game) = (lib.id, lib.game.clone());
    check(&mut lib, id, &game, &one);
    assert_eq!(ask(&lib), (Some(RefusalKind::ExtraCopy), 1), "one check");
    // Both checked and unchanged: their checks answer, either way.
    check(&mut lib, held_id, &held, &one.to_uppercase());
    assert_eq!(ask(&lib), (Some(RefusalKind::ExtraCopy), 0));
    check(&mut lib, held_id, &held, &other);
    assert_eq!(ask(&lib), (conflict, 0));
    // The holder was written again, to the same size: its check says nothing
    // about it now, so the files are read.
    check(&mut lib, held_id, &held, &one);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let mut changed = bytes;
    changed[5] ^= 1;
    std::fs::write(&held, changed).unwrap();
    assert_eq!(ask(&lib), (conflict, 1));
    // Too large for a clean-up to compare: the same by both checks is only a
    // candidate for Duplicates, and different by both checks is a conflict.
    for path in [&game, &held] {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_len(256 * 1024 * 1024 + 1).unwrap();
    }
    check(&mut lib, id, &game, &one);
    check(&mut lib, held_id, &held, &one);
    assert_eq!(ask(&lib), (Some(RefusalKind::PossibleExtraCopy), 0));
    check(&mut lib, held_id, &held, &other);
    assert_eq!(ask(&lib), (conflict, 0));
}

#[test]
fn a_name_held_by_the_same_bytes_is_an_extra_copy_and_anything_else_is_not() {
    use super::game_rename::same_bytes_elsewhere;
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("Game (USA).gb");
    let copy = temp.path().join("Game (USA) copy.gb");
    let other = temp.path().join("Other.gb");
    let longer = temp.path().join("Longer.gb");
    std::fs::write(&first, vec![7u8; 200_000]).unwrap();
    std::fs::write(&copy, vec![7u8; 200_000]).unwrap();
    let mut changed = vec![7u8; 200_000];
    changed[150_000] = 8;
    std::fs::write(&other, changed).unwrap();
    std::fs::write(&longer, vec![7u8; 200_001]).unwrap();
    assert!(same_bytes_elsewhere(&first, &copy));
    assert!(!same_bytes_elsewhere(&first, &other), "one byte differs");
    assert!(!same_bytes_elsewhere(&first, &longer), "another size");
    assert!(
        !same_bytes_elsewhere(&first, &first),
        "the same file is not a copy"
    );
    assert!(!same_bytes_elsewhere(
        &first,
        &temp.path().join("absent.gb")
    ));
    let link = temp.path().join("link.gb");
    std::os::unix::fs::symlink(&first, &link).unwrap();
    assert!(
        !same_bytes_elsewhere(&first, &link),
        "a link is never proof"
    );
}

// --- Files RetroArch keeps by a game's file name (cheats `.cht`, play-time
// logs `.lrtl`) that are not saves: they follow a rename and its Undo, and
// never stop either.

/// One core's folder of such files, beside a library of one game.
struct ByName {
    lib: Lib,
    places: Vec<FilesByName>,
}

impl ByName {
    fn new(ending: &'static str, plays: &[&str]) -> Self {
        let lib = Lib::new("Zelda.nes", Some("nes"));
        let folder = lib.temp.path().join("by-name").join("Core");
        std::fs::create_dir_all(&folder).unwrap();
        let places = vec![FilesByName {
            folder,
            ending,
            plays: plays.iter().map(|one| (*one).to_string()).collect(),
        }];
        Self { lib, places }
    }

    fn file(&self, stem: &str) -> PathBuf {
        self.places[0]
            .folder
            .join(format!("{stem}.{}", self.places[0].ending))
    }

    fn read(&self, stem: &str) -> Option<String> {
        std::fs::read_to_string(self.file(stem)).ok()
    }

    /// Renames the game to `Zelda (USA)`; `.1` is what was said of the files.
    fn rename(&self, retroarch_open: bool) -> (Renamed, Option<String>) {
        let locations = RetroArchSaveLocations {
            by_name: self.places.clone(),
            ..Default::default()
        };
        let preview =
            preview_game_rename(&self.lib.db, &self.lib.game, "Zelda (USA)", 1, &locations)
                .unwrap();
        assert!(preview.saves.is_empty(), "never counted as saves");
        let outcome = apply_game_rename(
            &preview,
            &self.lib.db,
            &self.lib.journal(),
            &no_cancel(),
            &locations,
        )
        .unwrap();
        assert_eq!(outcome.transaction.state, TransactionState::Applied);
        let renamed = Renamed {
            root: preview.source_root.clone(),
            applied: outcome.transaction,
        };
        let said = self.follow(&renamed, retroarch_open);
        (renamed, said)
    }

    fn follow(&self, renamed: &Renamed, retroarch_open: bool) -> Option<String> {
        let moves = super::playlist_follow::applied_moves(&renamed.applied);
        assert!(!moves.is_empty());
        super::by_name_follow::follow(
            &self.places,
            retroarch_open,
            &self.lib.journal(),
            &[(renamed.applied.transaction_id.as_str(), &moves)],
            super::playlist_follow::FollowKind::Follow,
        )
    }

    /// Undo of that rename: the game always has its old name back.
    fn undo(&self, renamed: &Renamed) -> Option<String> {
        let mut reopened =
            super::open_history_transaction_for_undo(&self.lib.journal(), &renamed.applied)
                .unwrap();
        let before = reopened.clone();
        let undo = rollback_organisation_transaction(
            &mut reopened,
            &self.lib.journal(),
            &no_cancel(),
            &renamed.root,
        )
        .unwrap();
        assert_eq!(undo.rollback.result, RollbackResult::FullyRolledBack);
        assert!(self.lib.game.exists());
        let moves = super::playlist_follow::undone_moves(&before, &undo.rollback.transaction);
        assert!(!moves.is_empty());
        super::by_name_follow::follow(
            &self.places,
            false,
            &self.lib.journal(),
            &[(renamed.applied.transaction_id.as_str(), &moves)],
            super::playlist_follow::FollowKind::Undo,
        )
    }
}

struct Renamed {
    root: PathBuf,
    applied: crate::dat::rename_apply::model::RenameTransaction,
}

/// Owner, 2027-01-01: cheats and play history survive a rename. The file goes
/// with the game, is played with (so it changes), and Undo brings it back.
#[test]
fn a_rename_carries_the_cheat_file_and_the_play_time_log_and_undo_puts_them_back() {
    for ending in ["cht", "lrtl"] {
        let bench = ByName::new(ending, &["nes"]);
        std::fs::write(bench.file("Zelda"), "mine").unwrap();
        // History is told, or it would keep what it read just before.
        let seen = super::by_name_follow::changes();
        let (renamed, said) = bench.rename(false);
        assert!(super::by_name_follow::changes() > seen);
        assert!(said.unwrap().starts_with("1 RetroArch cheat file"));
        assert_eq!(bench.read("Zelda"), None);
        assert_eq!(bench.read("Zelda (USA)").unwrap(), "mine");
        // Asked again (a catch-up at the next start): nothing more to do.
        assert_eq!(bench.follow(&renamed, false), None);

        std::fs::write(bench.file("Zelda (USA)"), "mine, and played since").unwrap();
        bench.undo(&renamed);
        assert_eq!(bench.read("Zelda").unwrap(), "mine, and played since");
        assert_eq!(bench.read("Zelda (USA)"), None);
    }
}

/// A log made by the first play after the rename goes back with the game; a
/// file that already had the new name before the rename is not this game's.
#[test]
fn undo_takes_back_what_was_made_since_and_leaves_what_stood_there_before() {
    let bench = ByName::new("lrtl", &["nes"]);
    let (renamed, said) = bench.rename(false);
    assert_eq!(said, None);
    std::fs::write(bench.file("Zelda (USA)"), "first play").unwrap();
    bench.undo(&renamed);
    assert_eq!(bench.read("Zelda").unwrap(), "first play");

    let bench = ByName::new("lrtl", &["nes"]);
    std::fs::write(bench.file("Zelda (USA)"), "was there").unwrap();
    let (renamed, _) = bench.rename(false);
    bench.undo(&renamed);
    assert_eq!(bench.read("Zelda"), None);
    assert_eq!(bench.read("Zelda (USA)").unwrap(), "was there");
}

/// The same name on another system says nothing: that game renames, plays and
/// undoes as if the other were not there.
#[test]
fn a_game_of_the_same_name_on_another_system_changes_nothing() {
    let mut bench = ByName::new("lrtl", &["nes", "fds"]);
    add_game(&mut bench.lib, "Zelda.gb");
    add_game(&mut bench.lib, "Zelda (USA).gb");
    std::fs::write(bench.file("Zelda"), "mine").unwrap();
    let (renamed, _) = bench.rename(false);
    assert_eq!(bench.read("Zelda (USA)").unwrap(), "mine");
    std::fs::write(bench.file("Zelda (USA)"), "played").unwrap();
    bench.undo(&renamed);
    assert_eq!(bench.read("Zelda").unwrap(), "played");
}

/// Another copy the same core plays could use the file as well: the game is
/// renamed all the same, and the one file stays and is named.
#[test]
fn a_file_another_game_could_use_stays_and_is_named_and_the_game_is_renamed() {
    let mut bench = ByName::new("cht", &["nes", "fds"]);
    add_game(&mut bench.lib, "Zelda.fds");
    std::fs::write(bench.file("Zelda"), "whose").unwrap();
    let (renamed, said) = bench.rename(false);
    let said = said.unwrap();
    assert!(
        said.contains("Zelda.cht keeps its name") && said.contains("Zelda.fds"),
        "{said}"
    );
    assert_eq!(bench.read("Zelda").unwrap(), "whose");
    assert_eq!(bench.undo(&renamed), None);
    assert_eq!(bench.read("Zelda").unwrap(), "whose");
}

/// A taken name, at the rename and at its Undo: nothing is overwritten, the
/// game goes on, and the line names the file and both names.
#[test]
fn a_taken_name_keeps_both_files_and_says_so_and_never_stops_the_game() {
    let bench = ByName::new("cht", &["nes"]);
    std::fs::write(bench.file("Zelda"), "mine").unwrap();
    std::fs::write(bench.file("Zelda (USA)"), "someone else's").unwrap();
    let (renamed, said) = bench.rename(false);
    let said = said.unwrap();
    assert!(
        said.contains("Zelda.cht keeps its name") && said.contains("Zelda (USA).cht"),
        "{said}"
    );
    bench.undo(&renamed);
    assert_eq!(bench.read("Zelda").unwrap(), "mine");
    assert_eq!(bench.read("Zelda (USA)").unwrap(), "someone else's");

    let bench = ByName::new("lrtl", &["nes"]);
    std::fs::write(bench.file("Zelda"), "mine").unwrap();
    let (renamed, _) = bench.rename(false);
    std::fs::write(bench.file("Zelda"), "came since").unwrap();
    let said = bench.undo(&renamed).unwrap();
    assert!(
        said.contains("Zelda (USA).lrtl keeps its name") && said.contains("called Zelda.lrtl"),
        "{said}"
    );
    assert_eq!(bench.read("Zelda").unwrap(), "came since");
    assert_eq!(bench.read("Zelda (USA)").unwrap(), "mine");
}

/// RetroArch writes these files itself when it closes: while it is open they
/// wait, and the catch-up finishes them.
#[test]
fn while_retroarch_is_open_the_files_wait_and_follow_later() {
    let bench = ByName::new("lrtl", &["nes"]);
    std::fs::write(bench.file("Zelda"), "mine").unwrap();
    let (renamed, said) = bench.rename(true);
    assert!(said.unwrap().contains("RetroArch is open"));
    assert_eq!(bench.read("Zelda").unwrap(), "mine");
    let id = renamed.applied.transaction_id.as_str();
    assert!(super::by_name_follow::waits(&bench.lib.journal(), &[id]));
    bench.follow(&renamed, false);
    assert!(!super::by_name_follow::waits(&bench.lib.journal(), &[id]));
    assert_eq!(bench.read("Zelda (USA)").unwrap(), "mine");
}

/// A file of the same name in a folder that is no core's (the downloaded
/// collection) or whose core does not play this game stays where it is.
#[test]
fn a_same_named_cheat_file_elsewhere_or_for_another_system_is_left_alone() {
    let bench = ByName::new("cht", &["nes"]);
    let database = bench.lib.temp.path().join("by-name").join("Nintendo - NES");
    std::fs::create_dir_all(&database).unwrap();
    std::fs::write(database.join("Zelda.cht"), "database").unwrap();
    bench.rename(false);
    assert!(database.join("Zelda.cht").exists());

    let bench = ByName::new("cht", &["gb", "gbc"]);
    std::fs::write(bench.file("Zelda"), "gb").unwrap();
    assert_eq!(bench.rename(false).1, None);
    assert_eq!(bench.read("Zelda").unwrap(), "gb");
}

/// Undo while RetroArch still holds the files back, and Undo of a rename one
/// of whose files went along and one did not: everything is exactly where it
/// was before the rename.
#[test]
fn undo_of_a_waiting_or_partly_done_follow_puts_every_file_where_it_was() {
    let bench = ByName::new("lrtl", &["nes"]);
    std::fs::write(bench.file("Zelda"), "mine").unwrap();
    let (renamed, _) = bench.rename(true);
    bench.undo(&renamed);
    assert_eq!(bench.read("Zelda").unwrap(), "mine");
    assert_eq!(bench.read("Zelda (USA)"), None);
    let id = renamed.applied.transaction_id.as_str();
    assert!(!super::by_name_follow::waits(&bench.lib.journal(), &[id]));
    assert_eq!(
        super::by_name_follow::account(&bench.lib.journal(), &[id]),
        None
    );

    let mut bench = ByName::new("cht", &["nes"]);
    let other = bench.lib.temp.path().join("by-name").join("Other core");
    std::fs::create_dir_all(&other).unwrap();
    bench.places.push(FilesByName {
        folder: other.clone(),
        ending: "cht",
        plays: vec!["nes".into()],
    });
    std::fs::write(bench.file("Zelda"), "goes along").unwrap();
    std::fs::write(other.join("Zelda.cht"), "stays").unwrap();
    std::fs::write(other.join("Zelda (USA).cht"), "stranger").unwrap();
    let (renamed, _) = bench.rename(false);
    assert_eq!(bench.read("Zelda (USA)").unwrap(), "goes along");
    // History names the one that stayed, from its record alone.
    let id = renamed.applied.transaction_id.as_str();
    let history = super::by_name_follow::account(&bench.lib.journal(), &[id]).unwrap();
    assert!(history.contains("Zelda.cht keeps its name"), "{history}");
    bench.undo(&renamed);
    assert_eq!(bench.read("Zelda").unwrap(), "goes along");
    assert_eq!(bench.read("Zelda (USA)"), None);
    let read = |name: &str| std::fs::read_to_string(other.join(name)).unwrap();
    assert_eq!(read("Zelda.cht"), "stays");
    assert_eq!(read("Zelda (USA).cht"), "stranger");
}

/// Two games of one rename, the second taking the name the first leaves:
/// each keeps its own file, and Undo sorts them back.
#[test]
fn a_name_passed_on_within_one_rename_takes_each_file_with_its_own_game() {
    use crate::dat::rename_apply::model::EntryState;
    let bench = ByName::new("cht", &["nes"]);
    std::fs::write(bench.file("Zelda"), "mine").unwrap();
    let (renamed, _) = bench.rename(false);
    // The same record with a second game: "Other" became "Zelda".
    let mut transaction = renamed.applied.clone();
    transaction.transaction_id = "1-77".into();
    let mut second = transaction.entries[0].clone();
    let at = |name: &str| bench.lib.game.with_file_name(name);
    second.source_path = at("Other.nes");
    second.destination_path = at("Zelda.nes");
    second.state = EntryState::Applied;
    transaction.entries.push(second);
    crate::dat::rename_apply::journal::write_journal(&bench.lib.journal(), &transaction).unwrap();
    std::fs::rename(bench.file("Zelda (USA)"), bench.file("Zelda")).unwrap();
    std::fs::write(bench.file("Other"), "other's").unwrap();
    let forward: std::collections::BTreeMap<PathBuf, PathBuf> = [
        (at("Other.nes"), at("Zelda.nes")),
        (at("Zelda.nes"), at("Zelda (USA).nes")),
    ]
    .into();
    let go = |open: bool, moves: &std::collections::BTreeMap<PathBuf, PathBuf>, kind| {
        super::by_name_follow::follow(
            &bench.places,
            open,
            &bench.lib.journal(),
            &[("1-77", moves)],
            kind,
        )
    };
    use super::playlist_follow::FollowKind::{Follow, Undo};
    go(false, &forward, Follow);
    assert_eq!(bench.read("Zelda (USA)").unwrap(), "mine");
    assert_eq!(bench.read("Zelda").unwrap(), "other's");
    let back = forward
        .iter()
        .map(|(a, b)| (b.clone(), a.clone()))
        .collect();
    go(false, &back, Undo);
    assert_eq!(bench.read("Zelda").unwrap(), "mine");
    assert_eq!(bench.read("Other").unwrap(), "other's");

    // The first game has no file, and the follow waits for RetroArch. What
    // then comes by the shared name is the second game's, and stays there.
    std::fs::remove_file(bench.file("Zelda")).unwrap();
    transaction.transaction_id = "1-78".into();
    crate::dat::rename_apply::journal::write_journal(&bench.lib.journal(), &transaction).unwrap();
    let go = |open: bool| {
        super::by_name_follow::follow(
            &bench.places,
            open,
            &bench.lib.journal(),
            &[("1-78", &forward)],
            Follow,
        )
    };
    go(true);
    std::fs::rename(bench.file("Other"), bench.file("Zelda")).unwrap();
    go(false);
    assert_eq!(bench.read("Zelda").unwrap(), "other's");
    assert_eq!(bench.read("Zelda (USA)"), None);
}

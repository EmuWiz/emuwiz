use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::super::{MIGRATIONS, Migration, latest_known_version};
use super::*;

const ROOT: &str = "/profiles/rpcs3/dev_hdd0/game";

fn open(path: &Path) -> Database {
    Database::open_or_create(path).unwrap()
}

fn identity(title_id: &str) -> InstalledGameIdentity {
    InstalledGameIdentity {
        installer: InstallerKind::Rpcs3,
        platform: "PS3".into(),
        stable_id: title_id.into(),
    }
}

fn game_in(root: &Path, title_id: &str, title: &str) -> InstalledGameRecord {
    InstalledGameRecord {
        identity: identity(title_id),
        title: Some(title.into()),
        version: Some("01.00".into()),
        install_folder: root.join(title_id),
        startable: Ok(()),
    }
}

fn game(title_id: &str, title: &str) -> InstalledGameRecord {
    game_in(Path::new(ROOT), title_id, title)
}

fn sync(database: &mut Database, records: &[InstalledGameRecord]) -> InstalledSyncOutcome {
    database
        .sync_installed_games(
            Path::new(ROOT),
            InstallerKind::Rpcs3,
            InstalledInventory::Read(records),
        )
        .unwrap()
}

fn library_titles(database: &Database) -> Vec<String> {
    database
        .load_library_archives()
        .unwrap()
        .into_iter()
        .map(|row| row.display_name)
        .collect()
}

fn row_of(database: &Database, title_id: &str) -> InstalledGameRow {
    database
        .installed_game_rows()
        .unwrap()
        .into_iter()
        .find(|row| row.identity.stable_id == title_id)
        .unwrap_or_else(|| panic!("{title_id} has no row"))
}

#[test]
fn installed_games_are_library_rows_that_the_planners_loader_never_returns() {
    let dir = tempfile::tempdir().unwrap();
    let mut database = open(&dir.path().join("library.sqlite3"));
    let mut classic = game("NPEE00006", "A PS1 Classic");
    classic.startable = Err("Installed. RPCS3 cannot start this: it is a PS1 Classic.".into());
    let outcome = sync(
        &mut database,
        &[
            game("NPEB00747", "A Game"),
            game("NP00PKGI3", "A Homebrew App"),
            // Not something to play: never a Library entry.
            classic,
            // Not inside the folder this inventory is about.
            game_in(Path::new("/elsewhere"), "NPUB30196", "Elsewhere"),
        ],
    );
    assert_eq!(
        outcome,
        InstalledSyncOutcome {
            added: 2,
            ..Default::default()
        }
    );
    // The loader every file-management planner reads is blind to them.
    assert!(database.load_archives().unwrap().is_empty());
    // The Library asks for them explicitly.
    let rows = database.load_library_archives().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(database.shown_installed_games().unwrap(), 2);
    for row in &rows {
        assert!(row.is_installed_game());
        assert_eq!(row.archive_kind, INSTALLED_GAME_ARCHIVE_KIND);
        assert_eq!(row.platform.as_deref(), Some("PS3"));
        assert_eq!(
            row.platform_source.as_deref(),
            Some(INSTALLED_GAME_PLATFORM_SOURCE)
        );
        assert!(row.absolute_path.starts_with(ROOT));
        // Nothing of the installation was measured, hashed or judged.
        assert_eq!(row.size_bytes, None);
        assert_eq!(row.last_verified_missing_at, None);
    }
    let stored = row_of(&database, "NPEB00747");
    assert_eq!(stored.identity, identity("NPEB00747"));
    assert_eq!(stored.title, "A Game");
    assert_eq!(stored.install_folder, Path::new(ROOT).join("NPEB00747"));
    assert_eq!(stored.last_check, InstalledCheck::Installed);
    assert!(!stored.hidden);
    // The installer's folder is not one of the player's source folders: it
    // is never listed for scanning.
    assert!(database.list_source_folders().unwrap().is_empty());
    assert_eq!(database.installed_game_source_ids().unwrap().len(), 1);
    // A row by id still says what it is (the second line of defence).
    let by_id = database.load_archive(stored.archive_id).unwrap().unwrap();
    assert!(by_id.is_installed_game());
    // An empty inventory for a folder never seen records nothing at all.
    let untouched = database
        .sync_installed_games(
            Path::new("/another/dev_hdd0/game"),
            InstallerKind::Rpcs3,
            InstalledInventory::Read(&[]),
        )
        .unwrap();
    assert_eq!(untouched, InstalledSyncOutcome::default());
    assert_eq!(database.installed_game_source_ids().unwrap().len(), 1);
}

/// Every path under `root` with its size and modification time.
fn snapshot(root: &Path) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    let mut out = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(&folder).unwrap().flatten() {
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            if metadata.is_dir() {
                pending.push(path.clone());
            }
            out.push((path, metadata.len(), metadata.modified().unwrap()));
        }
    }
    out.sort();
    out
}

#[test]
fn a_full_rescan_and_a_restart_keep_installed_rows_and_their_identity() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    let database_path = dir.path().join("library.sqlite3");
    fs::write(
        &config_path,
        format!(
            "mount_root = \"{}\"\nratarmount_bin = \"ratarmount\"\n",
            dir.path().join("mounts").display()
        ),
    )
    .unwrap();
    let games = dir.path().join("games");
    fs::create_dir_all(&games).unwrap();
    fs::write(games.join("a.zip"), b"a").unwrap();
    fs::write(games.join("b.zip"), b"b").unwrap();
    crate::add_source_folder_at(&config_path, &database_path, &games).unwrap();
    crate::scan_all_enabled_sources_at(&config_path, &database_path, "test").unwrap();
    // A real installation folder on disk, so a rescan could see it if it
    // ever looked.
    let install_root = dir.path().join("rpcs3/dev_hdd0/game");
    let installed = install_root.join("NPEB00747");
    fs::create_dir_all(installed.join("USRDIR")).unwrap();
    fs::write(installed.join("PARAM.SFO"), b"sfo").unwrap();
    fs::write(installed.join("USRDIR/EBOOT.BIN"), b"self").unwrap();
    let before_files = snapshot(&install_root);
    let before = {
        let mut database = open(&database_path);
        database
            .sync_installed_games(
                &install_root,
                InstallerKind::Rpcs3,
                InstalledInventory::Read(&[game_in(&install_root, "NPEB00747", "A Game")]),
            )
            .unwrap();
        row_of(&database, "NPEB00747")
    };
    // Two full rescans of every source folder, with one scanned file gone
    // in between (so the scanner has something to reconcile).
    crate::scan_all_enabled_sources_at(&config_path, &database_path, "test").unwrap();
    fs::remove_file(games.join("a.zip")).unwrap();
    crate::scan_all_enabled_sources_at(&config_path, &database_path, "test").unwrap();
    // A new connection: a restart.
    let database = open(&database_path);
    let after = row_of(&database, "NPEB00747");
    assert_eq!(after, before);
    assert_eq!(after.last_check, InstalledCheck::Installed);
    let library = database.load_library_archives().unwrap();
    let installed_row = library
        .iter()
        .find(|row| row.is_installed_game())
        .expect("the installed game is still a Library row");
    assert_eq!(installed_row.id, before.archive_id);
    assert_eq!(installed_row.absolute_path, installed);
    assert_eq!(installed_row.last_verified_missing_at, None);
    // The planners' loader returns the scanned rows only.
    let scanned = database.load_archives().unwrap();
    assert_eq!(scanned.len(), 2);
    assert!(scanned.iter().all(|row| !row.is_installed_game()));
    // The installer's folder never became a source folder, and neither
    // full scan was given it: it has no scan on record and is still outside
    // the configuration.
    let sources = database.list_source_folders().unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].path, games);
    let (scanned_at, outside_configuration): (Option<String>, bool) = database
        .connection
        .query_row(
            "SELECT last_scan_at, removed_from_config_at IS NOT NULL \
             FROM source_folders WHERE source_role = ?1",
            [INSTALLED_GAMES_SOURCE_ROLE],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(scanned_at, None);
    assert!(outside_configuration);
    // Nothing in the installation was written, renamed or removed.
    assert_eq!(snapshot(&install_root), before_files);
}

#[test]
fn an_unreadable_inventory_keeps_every_entry_as_could_not_be_checked() {
    let dir = tempfile::tempdir().unwrap();
    let mut database = open(&dir.path().join("library.sqlite3"));
    sync(
        &mut database,
        &[game("NPEB00747", "A Game"), game("NPUB30196", "Another")],
    );
    let before = row_of(&database, "NPEB00747");
    let outcome = database
        .sync_installed_games(
            Path::new(ROOT),
            InstallerKind::Rpcs3,
            InstalledInventory::CouldNotBeRead,
        )
        .unwrap();
    assert_eq!(outcome.could_not_be_checked, 2);
    assert_eq!(outcome.no_longer_installed, 0);
    let unchecked = row_of(&database, "NPEB00747");
    assert_eq!(unchecked.last_check, InstalledCheck::CouldNotBeChecked);
    assert_eq!(unchecked.archive_id, before.archive_id);
    assert_eq!(unchecked.identity, before.identity);
    // Both are still Library entries.
    assert_eq!(library_titles(&database), ["A Game", "Another"]);
    // Read again: installed, the same entries.
    let outcome = sync(
        &mut database,
        &[game("NPEB00747", "A Game"), game("NPUB30196", "Another")],
    );
    assert_eq!(outcome.refreshed, 2);
    assert_eq!(outcome.added, 0);
    assert_eq!(row_of(&database, "NPEB00747"), before);
}

#[test]
fn only_a_read_inventory_says_a_game_is_gone_and_it_returns_as_the_same_entry() {
    let dir = tempfile::tempdir().unwrap();
    let mut database = open(&dir.path().join("library.sqlite3"));
    sync(
        &mut database,
        &[game("NPEB00747", "A Game"), game("NPUB30196", "Another")],
    );
    let before = row_of(&database, "NPUB30196");
    // Uninstalled in RPCS3.
    let outcome = sync(&mut database, &[game("NPEB00747", "A Game")]);
    assert_eq!(outcome.no_longer_installed, 1);
    assert_eq!(library_titles(&database), ["A Game"]);
    let gone = row_of(&database, "NPUB30196");
    assert_eq!(gone.last_check, InstalledCheck::NotInstalled);
    assert_eq!(gone.archive_id, before.archive_id);
    // An unreadable inventory does not bring it back, nor count it again.
    let outcome = database
        .sync_installed_games(
            Path::new(ROOT),
            InstallerKind::Rpcs3,
            InstalledInventory::CouldNotBeRead,
        )
        .unwrap();
    assert_eq!(outcome.could_not_be_checked, 1);
    assert_eq!(
        row_of(&database, "NPUB30196").last_check,
        InstalledCheck::NotInstalled
    );
    // Installed again, under a new display title: the same entry and id.
    let outcome = sync(
        &mut database,
        &[
            game("NPEB00747", "A Game"),
            game("NPUB30196", "Another (v2)"),
        ],
    );
    assert_eq!(outcome.added, 0);
    let back = row_of(&database, "NPUB30196");
    assert_eq!(back.archive_id, before.archive_id);
    assert_eq!(back.last_check, InstalledCheck::Installed);
    assert_eq!(library_titles(&database), ["A Game", "Another (v2)"]);
}

/// The library file and any journal beside it, byte for byte.
fn database_files(path: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let mut name = path.as_os_str().to_os_string();
        name.push(suffix);
        let file = PathBuf::from(name);
        if let Ok(bytes) = fs::read(&file) {
            files.push((file, bytes));
        }
    }
    files
}

#[test]
fn a_library_load_that_finds_nothing_changed_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.sqlite3");
    let installed = [game("NPEB00747", "A Game"), game("NPUB30196", "Another")];
    let mut gone = installed.to_vec();
    gone.pop();
    {
        let mut database = open(&path);
        sync(&mut database, &installed);
        // One game uninstalled, then a look that could not read the folder:
        // the states a later unchanged look has to leave alone.
        sync(&mut database, &gone);
        database
            .sync_installed_games(
                Path::new(ROOT),
                InstallerKind::Rpcs3,
                InstalledInventory::CouldNotBeRead,
            )
            .unwrap();
        sync(&mut database, &gone);
    }
    let before = database_files(&path);
    {
        // The same look again, as every Library load makes it.
        let mut database = Database::open_existing(&path).unwrap();
        let outcome = sync(&mut database, &gone);
        assert_eq!(outcome, InstalledSyncOutcome::default());
        let outcome = database
            .sync_installed_game_folders(
                InstallerKind::Rpcs3,
                &[InstalledFolderReport {
                    install_root: PathBuf::from(ROOT),
                    listed: true,
                    complete: true,
                    not_judged: Vec::new(),
                    records: gone.clone(),
                }],
            )
            .unwrap();
        assert_eq!(outcome, InstalledSyncOutcome::default());
        assert_eq!(
            row_of(&database, "NPEB00747").last_check,
            InstalledCheck::Installed
        );
        assert_eq!(
            row_of(&database, "NPUB30196").last_check,
            InstalledCheck::NotInstalled
        );
    }
    assert_eq!(
        database_files(&path),
        before,
        "an unchanged installed-games look rewrote the library database"
    );
}

#[test]
fn remove_from_emuwiz_hides_by_identity_survives_rescans_and_show_again_restores() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.sqlite3");
    let mut database = open(&path);
    let records = [game("NPEB00747", "A Game"), game("NPUB30196", "Another")];
    sync(&mut database, &records);
    let before = row_of(&database, "NPEB00747");
    database
        .set_installed_game_hidden(&identity("NPEB00747"), true)
        .unwrap();
    // Asking twice is the same as asking once.
    database
        .set_installed_game_hidden(&identity("NPEB00747"), true)
        .unwrap();
    assert_eq!(library_titles(&database), ["Another"]);
    assert!(row_of(&database, "NPEB00747").hidden);
    assert!(!row_of(&database, "NPUB30196").hidden);
    // The inventory is read again, the profile is unreadable once, and
    // EmuWiz restarts: still hidden, still the same row.
    sync(&mut database, &records);
    database
        .sync_installed_games(
            Path::new(ROOT),
            InstallerKind::Rpcs3,
            InstalledInventory::CouldNotBeRead,
        )
        .unwrap();
    sync(&mut database, &records);
    drop(database);
    let mut database = open(&path);
    assert_eq!(library_titles(&database), ["Another"]);
    let hidden = row_of(&database, "NPEB00747");
    assert!(hidden.hidden);
    assert_eq!(hidden.archive_id, before.archive_id);
    assert_eq!(hidden.last_check, InstalledCheck::Installed);
    // Show again.
    database
        .set_installed_game_hidden(&identity("NPEB00747"), false)
        .unwrap();
    assert_eq!(library_titles(&database), ["A Game", "Another"]);
    assert_eq!(row_of(&database, "NPEB00747"), before);
}

#[test]
fn registering_the_configured_folders_never_returns_or_revives_the_installers_folder() {
    let dir = tempfile::tempdir().unwrap();
    let mut database = open(&dir.path().join("library.sqlite3"));
    sync(&mut database, &[game("NPEB00747", "A Game")]);
    let folder = dir.path().join("games");
    fs::create_dir_all(&folder).unwrap();
    // What every scan does first, twice over.
    for _ in 0..2 {
        let registered = database
            .register_source_folders(std::slice::from_ref(&folder))
            .unwrap();
        assert_eq!(registered.len(), 1);
        assert_eq!(registered[0].path, folder);
    }
    let listed = database.list_source_folders().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path, folder);
    // The installer's folder is still known, still outside the configuration.
    let installers = database.installed_game_source_ids().unwrap();
    assert_eq!(installers.len(), 1);
    assert_ne!(installers[0], listed[0].id);
    assert_eq!(library_titles(&database), ["A Game"]);
}

#[test]
fn one_of_the_players_own_game_folders_is_never_listed_as_an_installation() {
    let dir = tempfile::tempdir().unwrap();
    let mut database = open(&dir.path().join("library.sqlite3"));
    let folder = dir.path().join("games");
    fs::create_dir_all(&folder).unwrap();
    database
        .register_source_folders(std::slice::from_ref(&folder))
        .unwrap();
    let refused = database.sync_installed_games(
        &folder,
        InstallerKind::Rpcs3,
        InstalledInventory::Read(&[game_in(&folder, "NPEB00747", "A Game")]),
    );
    assert!(refused.is_err());
    assert!(database.installed_game_rows().unwrap().is_empty());
    assert!(database.load_library_archives().unwrap().is_empty());
}

/// Every statement in core that selects Library rows, counted per file.
/// Each was read when installed games were added: it selects by row id, by
/// a scanned source folder, by a path it is about to use, through tables an
/// installed game never has rows in (hashes, catalogue checks, Missing
/// marks), or it excludes `installed_game` itself. A NEW statement must be
/// checked the same way before its file's count is changed here: it must
/// not be able to plan a change to an installed game.
const REVIEWED_ROW_SELECTIONS: &[(&str, usize)] = &[
    // Counts the games a list of extras could name, for a card that plans no change; read-only,
    // excludes archive_kind 'installed_game', and the card's apply path writes only the catalogue setup.
    ("dat/extras_lists.rs", 1),
    // Test-only helpers that list a scratch library's scanned games to build rule games.
    // (3 with the ignored scale benchmark, which reads a scratch library.)
    ("dat/rom_organisation/name_sources.rs", 3),
    // Read only, on a read-only connection: the recorded Switch packages (.nsp), to tell an
    // update or DLC from its game by what the file says of itself.
    ("dat/rom_organisation/switch_contents.rs", 1),
    // 39th: the MAME ZIP set audit lookup; read-only and `archive_kind = 'zip'`.
    // 40th: `reported_as_xbox`, read-only and by one archive id, deciding only
    // whether a scan reads an Xbox disc's title ID again.
    // 41st: a person's title choice keeps the result it was made from in
    // history; the archive path sub-select is by that archive's own id.
    // 39 since the source-folder record removal moved to
    // database/source_records_removal.rs (its select and delete went with it).
    // +1: the places of the saved games of a check (read only, `games_now_share_a_place`, by
    // path and id, installed games excluded).
    // +3 2026-12-28 (CALIBURN's commit-wait tests, inside database.rs's own #[cfg(test)]):
    // two `SELECT COUNT(*) FROM archives` that make a reader hold the library, and one
    // `SELECT display_name FROM archives WHERE id = ?1` that reads a name back by id.
    // Test code only; none plans a change to any game.
    // 44th: test code only, a scratch library set back to an earlier version's Xbox filing.
    // 45th to 47th: read only, for one run of renames: the names of the present files once, and a
    // name or path read back by id. They answer the question reviewed above (which present files
    // have the same name, so that a rename never shares a save); none plans a change.
    // 48th: one package's own path, by its id, read only. 49th: whether given paths are recorded
    // as files, read only, for the rename preview; it returns paths and plans no change.
    // 50th: whether one record is marked to be read again, by its id, read only.
    ("database.rs", 50),
    ("database/amiga_adf_identity.rs", 1),
    // The missing files of one scanned source folder, read only; no installed game is in one.
    ("database/arrivals.rs", 1),
    ("database/attention.rs", 6),
    ("database/authority.rs", 3),
    ("database/bounded_import.rs", 1),
    // Records filed as Amiga disks by their own header; an installed game is none. Only the
    // system filed for them changes.
    ("database/cd32_installs.rs", 1),
    // 4th: `games_found_in`, read-only: which listed games are in the folder as it is now;
    // installed games excluded.
    ("database/catalogue_health.rs", 4),
    // The saved checks and the identity facts of one scanned source folder, neither of which an
    // installed game has. Only the drive number recorded in them is changed, by their own key;
    // no Library row and no file is.
    ("database/checks_follow_drive.rs", 2),
    ("database/collection_records.rs", 2),
    ("database/collections.rs", 6),
    // The games of a folder (installed games excluded), and the read-only count of present games
    // that tells Detect Systems whether the library changed since its last look.
    // 3rd: the size and date of a folder's present files, read only, to see whether a re-mounted
    // archive folder is the one that was confirmed; it returns no record id and plans no change.
    // 4th: whether a list of its system names one game, by its id, read only.
    ("database/confirmed_folders.rs", 4),
    // 9th: one game's path, by its id, for the history row kept when a result ends.
    ("database/dat_current.rs", 9),
    // Read-only, by archive id: the saved archive-member identity.
    ("database/member_key.rs", 1),
    // Read only: the games listed beneath one mounted archive of one scanned source folder.
    ("database/mount_looks.rs", 1),
    // Read only, by id: the path a number belongs to now (3); the other two are test code.
    ("database/name_candidates.rs", 5),
    ("database/discovery_import.rs", 4),
    // Two more, by archive id only: the re-check at apply of a file listed twice inside a game
    // folder, reading that row and its folder's row again before anything is taken off.
    // Two more: the records a clean-up must keep, which names every installed game as one of
    // them; and one record's own path, by its id.
    ("database/forget_missing.rs", 11),
    // Folder clean-up reads, read only: every record id (narrowing Forget's own plan, which
    // decides what an installed game may be), records by id, and the records a scan added and
    // those sharing their file name or at an old place (they feed the relocation rows, where
    // an installed game is never on either side of a pair). None plans a change itself.
    // 6th to 8th, read only: the files listed in ScummVM games' folders (two in one statement) and
    // those that are games of their own; installed games excluded in both.
    ("database/folder_cleanup_reads.rs", 8),
    // Read only: size and date of the listed files, to see whether a title read from inside a
    // file still belongs to it. Only the title store outside the Library is written.
    ("database/inside_titles.rs", 2),
    // Clean Up Library's duplicate files, read only: the present files of the game folders in
    // the settings (installed games left out by kind), never planning a change.
    // 2nd: test code only, the made-up folder a test takes out of the settings.
    ("database/duplicate_files_reads.rs", 2),
    // Removing a source folder's records when the person chose it: the folder's own
    // records are selected and deleted by source_folder_id (installed games have their
    // own installer source, never a game folder); the other two are its test fixture.
    ("database/source_records_removal.rs", 4),
    ("database/missing_cleanup.rs", 9),
    // The listed games of one scanned, enabled game folder (an installed game belongs to its own
    // `installed_games` source, never to one), split into those inside a folder just taken out.
    ("database/new_folder.rs", 1),
    ("database/organisation_leftover.rs", 5),
    ("database/organisation_paths.rs", 10),
    // Read only: the saved checks of one path a rename is put back from.
    ("database/organisation_paths_reattest.rs", 1),
    // Packages whose system EmuWiz itself filed, chosen by that assignment's own source, and
    // the one whose filed system is put back, by its id. Only the filed system changes.
    ("database/package_put_back.rs", 3),
    ("database/platform_corrections.rs", 3),
    ("database/preservation_fingerprint.rs", 4),
    // Read only: present files of given sizes, to find what a set-aside copy is a copy of, and
    // the collections one record is in, by its id.
    ("database/quarantined_copies.rs", 2),
    ("database/reconciliation.rs", 1),
    ("database/restore.rs", 2),
    // Counts games that vanished at once to hold back removals; installed games excluded.
    ("database/storage_away.rs", 1),
    // Combine Records and Clean Up: every statement reads or removes rows BY ID, for a pair that
    // classification produced and that `still_a_pair` re-read in the same transaction: classify
    // never puts an installed_game record on either side, and `still_a_pair` refuses a pair
    // where either record has archive_kind 'installed_game'. Statements: the pair re-read (3),
    // the twin's path/name/date sub-selects for the copies (4, by twin id), the delete of the
    // old record (1) and Undo's collision checks (3, read only). 12th: a pair proven by
    // EmuWiz's rename history re-reads both records' paths by their own ids.
    // 13th and 14th (2026-12-28): carrying the title the person gave across a combine reads a
    // record's names by its own id, and the update that writes it looks up the record's source
    // folder and path by id inside the same statement. Neither selects a set of rows, so
    // neither can plan a change to an installed game.
    // 15th: read only, inside the transaction: whether another present file has the contents of
    // a game to combine; installed games excluded.
    // 16th: when each record was made, read only. 17th and 18th: a loose file of a ScummVM game
    // and that game, re-read by their ids in the transaction; installed games excluded.
    ("database/combine_records.rs", 18),
    // Read only: saved size, date and checksum of present files, so an unchanged file is not
    // read again when files are compared.
    ("database/compared_files.rs", 1),
    // Read-only by id: names the path of the record a kept result belonged to, as a line of
    // the history row written before a relink moves the result to another list; it selects no
    // set of library rows and plans no change to any game.
    // 2nd: the same line, by the same id, for a result kept because its entry is unchanged.
    // 3rd: the same path, by the same id, inside the history row kept before an update.
    ("database/dat_relink.rs", 3),
    // `archive_kind = 'zip'` only, and only the system filed for them changes.
    ("database/disc_layout.rs", 1),
    // Read-only: the count of games per system for the Catalogues page, and the file names of
    // one system's games (to learn which file formats the person owns); neither plans a change.
    // 3rd: the count of files with a result for each provider, read only.
    ("database/library_platforms.rs", 3),
    // Title-only changes: every statement reads BY ID; an installed game is refused before
    // any change (a library load takes its title from the install record).
    // +1 2026-12-25: reading back a title by id after a refused write (read only).
    ("database/library_titles.rs", 4),
    // Read-only: the games whose current system is the person's own choice, with their ids, so
    // a batch can be listed and taken back; the undo itself clears by id after re-checking it.
    ("database/system_choices.rs", 1),
    ("database/tosec_disk_identity.rs", 1),
    // `archive_kind = 'zip'` only: takes the "could not be read" mark off, by id, and no more.
    ("database/unread_marks.rs", 1),
    ("lib.rs", 1),
    // Read only, inside the transaction that removes: which records still hold nothing.
    // Installed games excluded.
    ("library_cleanup/empty_records.rs", 1),
    // Read only, on a read-only connection: where the listed games are, to mend playlists.
    ("playlist_repair/library.rs", 1),
];

fn count_row_selections(folder: &Path, root: &Path, found: &mut BTreeMap<String, usize>) {
    for entry in fs::read_dir(folder).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" {
                count_row_selections(&path, root, found);
            }
            continue;
        }
        if !name.ends_with(".rs")
            || name.ends_with("tests.rs")
            || name.starts_with("installed_games")
        {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        let count = text.matches("FROM archives").count() + text.matches("JOIN archives").count();
        if count > 0 {
            found.insert(
                path.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                count,
            );
        }
    }
}

#[test]
fn every_selection_of_library_rows_in_core_was_reviewed_for_installed_games() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = BTreeMap::new();
    count_row_selections(&root, &root, &mut found);
    let reviewed: BTreeMap<String, usize> = REVIEWED_ROW_SELECTIONS
        .iter()
        .map(|(file, count)| ((*file).to_string(), *count))
        .collect();
    assert_eq!(
        found, reviewed,
        "a statement that selects Library rows was added or removed: make sure it cannot plan \
         a change to an installed game (select by id or scanned source, or exclude \
         archive_kind 'installed_game'), then update REVIEWED_ROW_SELECTIONS"
    );
}

fn report(
    listed: bool,
    complete: bool,
    titles: &[&str],
    not_judged: &[&str],
) -> InstalledFolderReport {
    InstalledFolderReport {
        install_root: ROOT.into(),
        listed,
        complete,
        records: titles.iter().map(|id| game(id, id)).collect(),
        not_judged: not_judged.iter().map(|id| (*id).to_string()).collect(),
    }
}

fn check_of(database: &Database, title_id: &str) -> InstalledCheck {
    row_of(database, title_id).last_check
}

#[test]
fn a_game_is_taken_to_be_gone_only_when_the_listing_could_judge_it() {
    use InstalledCheck::{CouldNotBeChecked, Installed, NotInstalled};
    let dir = tempfile::tempdir().unwrap();
    let mut database = open(&dir.path().join("library.sqlite3"));
    let all = ["NPEB00001", "NPEB00002", "NPEB00003"];
    let look = |database: &mut Database, folders: &[InstalledFolderReport]| {
        database
            .sync_installed_game_folders(InstallerKind::Rpcs3, folders)
            .unwrap()
    };
    assert_eq!(
        look(&mut database, &[report(true, true, &all, &[])]).added,
        3
    );
    // The folder could not be listed at all: nothing is said.
    let outcome = look(&mut database, &[report(false, true, &[], &[])]);
    assert_eq!(outcome.could_not_be_checked, 3);
    assert_eq!(outcome.no_longer_installed, 0);
    assert_eq!(library_titles(&database).len(), 3);
    look(&mut database, &[report(true, true, &all, &[])]);
    // The look did not reach the folder (RPCS3 or its disk not found).
    let outcome = look(&mut database, &[]);
    assert_eq!(outcome.could_not_be_checked, 3);
    assert_eq!(library_titles(&database).len(), 3);
    look(&mut database, &[report(true, true, &all, &[])]);
    // One game's folder is there but could not be read; another is gone.
    let outcome = look(
        &mut database,
        &[report(true, true, &["NPEB00001"], &["NPEB00002", "$locks"])],
    );
    assert_eq!(outcome.could_not_be_checked, 1);
    assert_eq!(outcome.no_longer_installed, 1);
    assert_eq!(check_of(&database, "NPEB00001"), Installed);
    assert_eq!(check_of(&database, "NPEB00002"), CouldNotBeChecked);
    assert_eq!(check_of(&database, "NPEB00003"), NotInstalled);
    look(&mut database, &[report(true, true, &all, &[])]);
    // The listing stopped early: a game it did not reach is not gone.
    let outcome = look(&mut database, &[report(true, false, &["NPEB00001"], &[])]);
    assert_eq!(outcome.no_longer_installed, 0);
    assert_eq!(check_of(&database, "NPEB00002"), CouldNotBeChecked);
    assert_eq!(check_of(&database, "NPEB00003"), CouldNotBeChecked);
    assert_eq!(library_titles(&database).len(), 3);
    // Every row kept its identity throughout.
    assert_eq!(database.installed_game_rows().unwrap().len(), 3);
    assert_eq!(
        database.installed_game_roots().unwrap(),
        [PathBuf::from(ROOT)]
    );
}

#[test]
fn the_migration_adds_both_tables_and_an_older_build_refuses_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.sqlite3");
    let database = open(&path);
    assert_eq!(
        database.schema_version().unwrap(),
        crate::latest_schema_version()
    );
    let tables: i64 = database
        .connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' \
             AND name IN ('installed_games', 'installed_game_hidden')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 2);
    // The build installed before this one knows the migrations up to 30.
    // Meeting this database it refuses to read it and to write it, through
    // the newer-schema check, and says nothing was changed.
    let older: Vec<Migration> = MIGRATIONS
        .iter()
        .filter(|migration| migration.version <= 30)
        .map(|migration| Migration {
            version: migration.version,
            description: migration.description,
            sql: migration.sql,
        })
        .collect();
    assert_eq!(latest_known_version(&older), 30);
    let read = super::super::newer_schema::check_readable(&database.connection, 31, &older)
        .unwrap_err()
        .to_string();
    assert!(read.contains("needs at least schema 31"), "{read}");
    assert!(read.contains("Nothing was changed"), "{read}");
    let write = super::super::newer_schema::write_refusal(&database.connection, 31, &older);
    assert!(write.contains("needs at least schema 31"), "{write}");
    assert!(!write.contains("can show it"), "{write}");
}

fn count(connection: &rusqlite::Connection, table: &str) -> i64 {
    connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[test]
fn upgrading_from_30_to_31_first_makes_a_verified_backup_that_the_older_build_can_open() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    let path = dir.path().join("library.sqlite3");
    fs::write(
        &config_path,
        format!(
            "mount_root = \"{}\"\nratarmount_bin = \"ratarmount\"\n",
            dir.path().join("mounts").display()
        ),
    )
    .unwrap();
    let games = dir.path().join("games");
    fs::create_dir_all(&games).unwrap();
    fs::write(games.join("a.zip"), b"a").unwrap();
    fs::write(games.join("b.zip"), b"b").unwrap();
    crate::add_source_folder_at(&config_path, &path, &games).unwrap();
    crate::scan_all_enabled_sources_at(&config_path, &path, "test").unwrap();
    // Take the library back to exactly what a schema-30 build leaves.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "DROP TABLE installed_games; DROP TABLE installed_game_hidden; \
             DROP INDEX archives_title_order; DELETE FROM schema_migrations WHERE version=33; DELETE FROM schema_migrations WHERE version=32; DROP INDEX archives_absolute_path; DELETE FROM schema_migrations WHERE version=31; PRAGMA user_version=30;",
        )
        .unwrap();
    let before = {
        let connection = rusqlite::Connection::open(&path).unwrap();
        (
            count(&connection, "archives"),
            count(&connection, "source_folders"),
            count(&connection, "scan_runs"),
        )
    };
    assert_eq!(before.0, 2);
    // This build does not open it until it is upgraded.
    assert!(Database::open_or_create(&path).is_err());

    let report = super::super::upgrade_library_database(&path).unwrap();
    assert_eq!((report.from_version, report.to_version), (30, 33));
    assert_eq!(report.applied_versions, vec![31, 32, 33]);
    // Where the backup is and what it is called: beside the library, named
    // after it, with its ownership receipt next to it.
    assert_eq!(
        report.backup_path,
        dir.path()
            .join("library.sqlite3.schema-30-before-33.backup")
    );
    assert!(super::super::backup_ownership::receipt_path_for(&report.backup_path).is_file());
    // The backup was made and verified before the migration ran.
    assert!(matches!(
        super::super::inspect_upgrade_backups(&path).unwrap()[0].state,
        crate::UpgradeBackupState::Verified {
            from_version: 30,
            to_version: 33,
            ..
        }
    ));
    // The build installed before this one knows the migrations up to 30.
    let older: Vec<Migration> = MIGRATIONS
        .iter()
        .filter(|migration| migration.version <= 30)
        .map(|migration| Migration {
            version: migration.version,
            description: migration.description,
            sql: migration.sql,
        })
        .collect();
    // The backup is a whole schema-30 library of that build's own lineage,
    // with the same rows and neither new table: the older build opens it.
    let backup = rusqlite::Connection::open(&report.backup_path).unwrap();
    let version: i64 = backup
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, latest_known_version(&older));
    super::super::verify_migration_lineage(&backup, &older).unwrap();
    let check: String = backup
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(check, "ok");
    assert_eq!(
        (
            count(&backup, "archives"),
            count(&backup, "source_folders"),
            count(&backup, "scan_runs"),
        ),
        before
    );
    let new_tables: i64 = backup
        .query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE name LIKE 'installed_game%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(new_tables, 0);
    drop(backup);
    // The upgraded library keeps every row, and the older build refuses it
    // in plain words, changing nothing.
    let upgraded = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(count(&upgraded, "archives"), before.0);
    let refusal = super::super::newer_schema::check_readable(&upgraded, 31, &older)
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains("this library database was made by a newer EmuWiz (schema 31"),
        "{refusal}"
    );
    assert!(refusal.contains("needs at least schema 31"), "{refusal}");
    assert!(
        refusal.contains("Nothing was changed; open it with the newer EmuWiz."),
        "{refusal}"
    );
    drop(upgraded);
    // And this build opens the upgraded library as usual.
    assert_eq!(
        open(&path).schema_version().unwrap(),
        crate::latest_schema_version()
    );
}

#[test]
fn the_path_index_is_added_and_the_build_before_it_can_still_read_the_library() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.sqlite3");
    let database = open(&path);
    let indexed: i64 = database
        .connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_index_list('archives') WHERE name = 'archives_absolute_path'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(indexed, 1);
    // A path lookup uses it instead of reading the table.
    let plan: String = database
        .connection
        .prepare("EXPLAIN QUERY PLAN SELECT id FROM archives WHERE absolute_path_cached = x'2f61'")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .join(" ");
    assert!(plan.contains("archives_absolute_path"), "{plan}");
    // The build installed before this one knows migrations up to 31 and may
    // still read (never write) a schema-32 library.
    let older: Vec<Migration> = MIGRATIONS
        .iter()
        .filter(|migration| migration.version <= 31)
        .map(|migration| Migration {
            version: migration.version,
            description: migration.description,
            sql: migration.sql,
        })
        .collect();
    super::super::newer_schema::check_readable(&database.connection, 32, &older).unwrap();
    let write = super::super::newer_schema::write_refusal(&database.connection, 32, &older);
    assert!(write.contains("can show it"), "{write}");
}

/// The library the version before made: everything but the path index.
fn without_the_path_index(path: &Path) {
    drop(open(path));
    let raw = rusqlite::Connection::open(path).unwrap();
    raw.execute_batch(
        "DROP INDEX archives_absolute_path; DROP INDEX archives_title_order; DELETE FROM schema_migrations WHERE version=33; DELETE FROM schema_migrations WHERE version=32; \
         PRAGMA user_version=31;",
    )
    .unwrap();
}

#[test]
fn a_library_missing_only_an_index_is_read_as_it_is_until_upgraded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.sqlite3");
    without_the_path_index(&path);
    let before = std::fs::read(&path).unwrap();
    Database::open_read_only(&path)
        .unwrap()
        .load_library_archives()
        .unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "reading changes nothing"
    );
    assert!(
        Database::open_existing(&path).is_err(),
        "not written as it is"
    );

    assert_eq!(crate::pending_index_only_upgrade(&path), Some(31));
    crate::upgrade_library_database(&path).unwrap();
    Database::open_existing(&path).unwrap();
    assert_eq!(crate::pending_index_only_upgrade(&path), None);
    assert!(
        std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .contains("schema-31-before-33")),
        "the usual backup is kept"
    );
}

/// The list of index-only migrations is checked against what they really do.
#[test]
fn index_only_migrations_only_create_indexes() {
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| super::super::INDEX_ONLY_MIGRATIONS.contains(&migration.version))
    {
        let statements: Vec<String> = migration
            .sql
            .lines()
            .filter(|line| !line.trim_start().starts_with("--"))
            .collect::<Vec<_>>()
            .join(" ")
            .split(';')
            .map(|statement| statement.trim().to_uppercase())
            .filter(|statement| !statement.is_empty())
            .collect();
        assert!(
            statements
                .iter()
                .all(|statement| statement.starts_with("CREATE INDEX")),
            "{statements:?}"
        );
    }
}

/// Upgrades a COPY of a library an older EmuWiz really made (not a fixture
/// taken backwards), and says what happened. `EMUWIZ_UPGRADE_COPY` names a
/// scratch directory holding `library.sqlite3`; it is never run by default.
#[test]
#[ignore = "needs EMUWIZ_UPGRADE_COPY: a scratch dir holding a library made by an older build"]
fn upgrade_a_library_made_by_an_older_build() {
    let dir = std::path::PathBuf::from(std::env::var("EMUWIZ_UPGRADE_COPY").unwrap());
    let path = dir.join("library.sqlite3");
    let before = std::time::Instant::now();
    let report = super::super::upgrade_library_database(&path).unwrap();
    eprintln!(
        "UPGRADE {} -> {} applied {:?} in {:?}; backup {}",
        report.from_version,
        report.to_version,
        report.applied_versions,
        before.elapsed(),
        report.backup_path.display()
    );
    assert_eq!(report.to_version, crate::latest_schema_version());
}

/// Trying a failing upgrade again and again keeps one copy, not one each time.
#[test]
fn a_repeated_failed_upgrade_keeps_one_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.sqlite3");
    drop(open(&path));
    // Marked as the version before, but the index is already there, so the
    // migration that creates it fails.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP INDEX archives_title_order; DELETE FROM schema_migrations WHERE version=33; DELETE FROM schema_migrations WHERE version=32; PRAGMA user_version=31;")
        .unwrap();
    for _ in 0..3 {
        let error = crate::upgrade_library_database(&path)
            .unwrap_err()
            .to_string();
        assert!(error.contains("recoverable from"), "{error}");
    }
    let backups = crate::database::inspect_upgrade_backups(&path).unwrap();
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert!(Path::new(&backups[0].backup_path).is_file());
}

/// A library another writer holds is refused before any backup is made, however
/// often the upgrade is tried.
#[test]
fn an_upgrade_that_cannot_write_makes_no_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.sqlite3");
    without_the_path_index(&path);
    let backups = || {
        std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .contains("schema-31-before-33")
            })
            .count()
    };
    let other = rusqlite::Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    for _ in 0..3 {
        assert!(crate::upgrade_library_database(&path).is_err());
    }
    assert_eq!(backups(), 0);
    other.execute_batch("ROLLBACK").unwrap();
    drop(other);
    crate::upgrade_library_database(&path).unwrap();
    assert!(backups() > 0, "it upgrades once the writer has let go");
}

#[test]
fn the_first_page_reads_the_title_order_index_and_keeps_its_order() {
    let temp = tempfile::tempdir().unwrap();
    let mut database = open(&temp.path().join("library.sqlite3"));
    sync(
        &mut database,
        &[
            game("BLES00003", "charlie"),
            game("BLES00001", "Alpha"),
            game("BLES00004", "bravo"),
            game("BLES00002", "Delta"),
        ],
    );
    let plan = database.first_page_plan();
    assert!(
        plan.iter()
            .any(|step| step.contains("USING INDEX archives_title_order")),
        "the first page walks the title order index: {plan:?}"
    );
    assert!(
        !plan.iter().any(|step| step.contains("TEMP B-TREE")),
        "no sort of every row: {plan:?}"
    );
    let first = database.library_first_page_ids(2).unwrap();
    let titles: Vec<String> = (database.load_library_archives().unwrap().into_iter())
        .filter(|row| first.contains(&row.id))
        .map(|row| row.display_name)
        .collect();
    assert_eq!(first.len(), 2);
    let mut sorted = titles.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        ["Alpha", "bravo"],
        "case folded, the first two only"
    );
}

#[test]
fn a_library_from_the_version_before_the_title_index_is_read_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.sqlite3");
    drop(open(&path));
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "DROP INDEX archives_title_order; DELETE FROM schema_migrations WHERE version=33; \
             PRAGMA user_version=32;",
        )
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    Database::open_read_only(&path)
        .unwrap()
        .library_first_page_ids(10)
        .unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "reading changes nothing"
    );
    assert_eq!(crate::pending_index_only_upgrade(&path), Some(32));
    crate::upgrade_library_database(&path).unwrap();
    assert_eq!(crate::pending_index_only_upgrade(&path), None);
    assert!(
        Database::open_existing(&path)
            .unwrap()
            .first_page_plan()
            .iter()
            .any(|step| step.contains("USING INDEX archives_title_order"))
    );
}

//! Tests of Clean Up Library (a child module of `library_cleanup`, kept in its own file).

use super::*;

/// Eight games in a folder that is then renamed, all with one platform
/// recorded, so every moved game has one clear twin.
fn renamed_folder_library() -> (tempfile::TempDir, Database, std::path::PathBuf) {
    use crate::{Config, scan_and_persist};
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let games = root.join("games");
    fs::create_dir_all(games.join("old-name")).unwrap();
    for number in 0..8 {
        fs::write(
            games.join("old-name").join(format!("game {number}.zip")),
            format!("game {number}"),
        )
        .unwrap();
    }
    let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![games.clone()],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    scan_and_persist(&mut db, &config, "first").unwrap();
    fs::rename(games.join("old-name"), games.join("new-name")).unwrap();
    scan_and_persist(&mut db, &config, "second").unwrap();
    db.connection_for_tests()
            .execute(
                "INSERT INTO platform_assignments (archive_id,platform,source,confidence,is_current,assigned_at) \
                 SELECT id,'gb','folder_alias','high',1,'t' FROM archives",
                [],
            )
            .unwrap();
    (dir, db, games)
}

#[test]
fn moved_games_are_combined_with_one_backup_and_undo_puts_everything_back() {
    let (_dir, mut db, games) = renamed_folder_library();
    let cancel = AtomicBool::new(false);
    let gate = PathGate::new();
    let count = |db: &Database| -> i64 {
        db.connection_for_tests()
            .query_row("SELECT count(*) FROM archives", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(count(&db), 16);
    let files_before: Vec<_> = std::fs::read_dir(games.join("new-name"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();

    let summary = summarize_library_cleanup(&db, &gate, &cancel).unwrap();
    assert_eq!(
        (summary.relocated.clear, summary.relocated.probable),
        (0, 8),
        "{summary:?}"
    );
    let plan = preview_cleanup(&db, &gate, CleanupGroup::RelocatedProbable, &cancel).unwrap();
    assert_eq!(plan.counts.combine, 8);
    assert!(
        plan.sample
            .iter()
            .all(|pair| pair.reason.contains("not content-checked"))
    );

    // A plan for another state of the library is refused, nothing changes.
    let mut stale = plan.clone();
    stale.token = PlanToken("0".repeat(64));
    assert!(apply_cleanup(&mut db, &stale, &mut |_| {}, &cancel).is_err());
    assert_eq!(count(&db), 16);

    let mut steps = Vec::new();
    let receipt = apply_cleanup(&mut db, &plan, &mut |p| steps.push(p), &cancel).unwrap();
    assert_eq!(receipt.merged, 8);
    assert_eq!(count(&db), 8);
    assert!(receipt.backup.exists(), "the one verified backup is named");
    assert!(steps.iter().any(|p| p.step.contains("safe copy")));
    // The moved folder's files were never touched.
    let files_after: Vec<_> = std::fs::read_dir(games.join("new-name"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(files_before.len(), files_after.len());
    // Nothing is left to combine.
    let again = summarize_library_cleanup(&db, &gate, &cancel).unwrap();
    assert_eq!(again.relocated.probable, 0);

    assert_eq!(undo_cleanup(&mut db, &receipt, &cancel).unwrap(), 8);
    assert_eq!(count(&db), 16);
}

#[test]
fn groups_that_cannot_be_applied_yet_say_so_and_change_nothing() {
    let (_dir, mut db, _games) = renamed_folder_library();
    let cancel = AtomicBool::new(false);
    let err =
        preview_cleanup(&db, &PathGate::new(), CleanupGroup::MissingFiles, &cancel).unwrap_err();
    assert!(err.to_string().contains("Nothing was changed"), "{err}");
    let plan = CleanupPlan {
        group: CleanupGroup::ObsoleteRecords,
        counts: CleanupCounts::default(),
        sample: Vec::new(),
        token: PlanToken::default(),
    };
    assert!(apply_cleanup(&mut db, &plan, &mut |_| {}, &cancel).is_err());
}

#[test]
fn the_summary_tells_moved_games_from_gone_ones_and_never_counts_unavailable_storage_as_missing() {
    use crate::{Config, scan_and_persist};
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let games = root.join("games");
    fs::create_dir(&games).unwrap();
    let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    let fill = |folder: &str, count: usize| {
        fs::create_dir_all(games.join(folder)).unwrap();
        for number in 0..count {
            fs::write(
                games
                    .join(folder)
                    .join(format!("{folder} game {number}.zip")),
                format!("{folder} {number}"),
            )
            .unwrap();
        }
    };
    fill("old-name", 8);
    fill("doomed", 5);
    fill("steady", 40);
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![games.clone()],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    scan_and_persist(&mut db, &config, "first").unwrap();
    // One folder was renamed, one deleted.
    fs::rename(games.join("old-name"), games.join("new-name")).unwrap();
    fs::remove_dir_all(games.join("doomed")).unwrap();
    scan_and_persist(&mut db, &config, "second").unwrap();

    let cancel = AtomicBool::new(false);
    let summary = summarize_library_cleanup(&db, &PathGate::new(), &cancel).unwrap();
    // The renamed folder's games have a twin each (clear or, with no platform
    // known, ambiguous): they are never "missing files".
    let moved = summary.relocated.clear
        + summary.relocated.probable
        + summary.relocated.ambiguous
        + summary.relocated.name_size_only;
    assert_eq!(moved, 8, "{summary:?}");
    // The deleted folder is gone for real, and its directory too.
    assert_eq!(summary.missing_files, 5, "{summary:?}");
    assert_eq!(summary.relocated.no_twin, 5);
    assert_eq!(summary.missing_directories, 1);
    assert_eq!(summary.missing_in_gone_folders, 5);
    assert_eq!(summary.old_records(), 13, "each record once: {summary:?}");
    assert!(summary.temporarily_unavailable.is_empty());
    assert!(summary.relocated.sample.len() <= SAMPLE_PAIRS);
}

#[test]
fn a_record_whose_data_disagrees_with_its_twin_is_held_back_and_runs_are_listed() {
    let (_dir, mut db, _games) = renamed_folder_library();
    let cancel = AtomicBool::new(false);
    let gate = PathGate::new();
    // The person chose another system for one old record.
    db.connection_for_tests()
        .execute_batch(
            "UPDATE platform_assignments SET source='manual', platform='gbc' WHERE archive_id=\
             (SELECT min(id) FROM archives WHERE last_verified_missing_at IS NOT NULL)",
        )
        .unwrap();
    let summary = summarize_library_cleanup(&db, &gate, &cancel).unwrap();
    assert_eq!(summary.relocated.probable, 7, "{summary:?}");
    let plan = preview_cleanup(&db, &gate, CleanupGroup::RelocatedProbable, &cancel).unwrap();
    let receipt = apply_cleanup(&mut db, &plan, &mut |_| {}, &cancel).unwrap();
    assert_eq!(receipt.merged, 7);
    let database = receipt.path.parent().unwrap().join("library.sqlite3");
    let runs = combine_runs(&database);
    assert_eq!((runs.len(), runs[0].records, runs[0].undone), (1, 7, false));
    undo_cleanup(&mut db, &receipt, &cancel).unwrap();
    assert!(combine_runs(&database)[0].undone);
}

/// Trial on a COPY of a real library: `EMUWIZ_CLEANUP_TRIAL_DB=<copy> cargo test
/// ... -- --ignored cleanup_trial_on_a_copy --nocapture`. Refuses any path
/// that is not inside the scratch folder. Prints counts only.
#[test]
#[ignore = "needs a scratch copy of a real library"]
fn cleanup_trial_on_a_copy_of_a_real_library() {
    let path = std::path::PathBuf::from(std::env::var("EMUWIZ_CLEANUP_TRIAL_DB").unwrap());
    let scratch = std::path::PathBuf::from(std::env::var("EMUWIZ_CLEANUP_TRIAL_SCRATCH").unwrap())
        .canonicalize()
        .unwrap();
    let path = path.canonicalize().unwrap();
    assert!(
        path.starts_with(&scratch),
        "the database must be inside the scratch folder"
    );
    let mut db = Database::open_or_create(&path).unwrap();
    let tables = [
        "archives",
        "game_collection_items",
        "library_dat_identities",
        "verified_identity_facts",
        "screenscraper_enrichments",
        "platform_assignments",
        "library_dat_identity_history",
        "discovery_import_records",
    ];
    let snapshot = |db: &Database| -> Vec<(String, i64, i64)> {
        tables
            .iter()
            .map(|t| {
                let (n, sum): (i64, Option<i64>) = db
                    .connection_for_tests()
                    .query_row(&format!("SELECT count(*), sum(rowid) FROM {t}"), [], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })
                    .unwrap();
                (t.to_string(), n, sum.unwrap_or(0))
            })
            .collect()
    };
    let cancel = AtomicBool::new(false);
    let gate = PathGate::new();
    let before = snapshot(&db);
    let summary = summarize_library_cleanup(&db, &gate, &cancel).unwrap();
    println!("SUMMARY {summary:?}");
    let plan = preview_cleanup(&db, &gate, CleanupGroup::RelocatedProbable, &cancel).unwrap();
    println!(
        "PLAN combine={} sample={}",
        plan.counts.combine,
        plan.sample.len()
    );
    for pair in plan.sample.iter().take(3) {
        println!(
            "PAIR {} -> {} ({})",
            pair.old_path.display(),
            pair.new_path.display(),
            pair.reason
        );
    }
    let started = std::time::Instant::now();
    let receipt = apply_cleanup(&mut db, &plan, &mut |_| {}, &cancel).unwrap();
    println!(
        "APPLIED merged={} in {:?} backup={}",
        receipt.merged,
        started.elapsed(),
        receipt.backup.display()
    );
    let after = snapshot(&db);
    for ((t, n0, _), (_, n1, _)) in before.iter().zip(&after) {
        println!("TABLE {t}: {n0} -> {n1}");
    }
    let integrity: String = db
        .connection_for_tests()
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    println!("INTEGRITY after apply: {integrity}");
    let orphans: i64 = db
            .connection_for_tests()
            .query_row(
                "SELECT (SELECT count(*) FROM game_collection_items WHERE archive_id NOT IN (SELECT id FROM archives)) \
                 + (SELECT count(*) FROM library_dat_identities WHERE archive_id NOT IN (SELECT id FROM archives)) \
                 + (SELECT count(*) FROM platform_assignments WHERE archive_id NOT IN (SELECT id FROM archives))",
                [],
                |r| r.get(0),
            )
            .unwrap();
    println!("ORPHAN rows after apply: {orphans}");
    let again = summarize_library_cleanup(&db, &gate, &cancel).unwrap();
    println!("SUMMARY after apply {again:?}");
    let started = std::time::Instant::now();
    let restored = undo_cleanup(&mut db, &receipt, &cancel).unwrap();
    println!("UNDONE restored={restored} in {:?}", started.elapsed());
    let undone = snapshot(&db);
    println!(
        "UNDO EXACT (counts and row-id sums equal): {}",
        undone == before
    );
    assert_eq!(undone, before);
}

/// The collection was moved to another library folder and the old one taken
/// out: its records are offered only while the old folder can be seen to no
/// longer hold the file.
#[test]
fn games_moved_out_of_a_removed_folder_are_offered_only_while_it_can_be_read() {
    use std::os::unix::ffi::OsStrExt;
    let (_dir, db, games) = renamed_folder_library();
    let elsewhere = games.parent().unwrap().join("removed");
    std::fs::create_dir_all(&elsewhere).unwrap();
    db.connection_for_tests()
        .execute(
            "INSERT INTO source_folders (id,path,source_role,removed_from_config_at,first_seen_at,last_seen_in_config_at) \
             SELECT 99,?1,source_role,'t',first_seen_at,last_seen_in_config_at FROM source_folders LIMIT 1",
            [elsewhere.as_os_str().as_bytes()],
        )
        .unwrap();
    // An earlier scan recorded the storage; without that nothing is counted.
    let storage = crate::catalogue_health::SourceRootBinding::inspect(&elsewhere).unwrap();
    db.connection_for_tests()
        .execute(
            "INSERT INTO source_scan_bindings(source_folder_id,root_identity_json,generation) \
             VALUES(99,?1,1)",
            [serde_json::to_string(&storage).unwrap()],
        )
        .unwrap();
    db.connection_for_tests()
        .execute(
            "UPDATE archives SET source_folder_id=99, \
             absolute_path_cached=CAST(replace(CAST(absolute_path_cached AS TEXT),?1,?2) AS BLOB) \
             WHERE last_verified_missing_at IS NOT NULL",
            [
                games.to_string_lossy().into_owned(),
                elsewhere.to_string_lossy().into_owned(),
            ],
        )
        .unwrap();
    let probable = |db: &Database| {
        let gate = PathGate::default();
        summarize_library_cleanup(db, &gate, &AtomicBool::new(false))
            .unwrap()
            .relocated
            .probable
    };
    // Empty, so it cannot be told from a drive that is not mounted.
    assert_eq!(probable(&db), 0);
    std::fs::write(elsewhere.join("something else"), "x").unwrap();
    assert_eq!(probable(&db), 8);
    // The same eight records are the removed folder's records: counted once.
    let summary =
        summarize_library_cleanup(&db, &PathGate::default(), &AtomicBool::new(false)).unwrap();
    assert_eq!(
        (
            summary.obsolete_records,
            summary.obsolete_also_moved,
            summary.old_records(),
            summary.resolvable_total,
        ),
        (8, 8, 8, 8),
        "{summary:?}"
    );
    // The folder is named; no stored checksum, so none is called proven.
    assert_eq!(
        summary.removed_folders,
        [RemovedFolder {
            folder: elsewhere,
            records: 8,
            same_name_and_size: 8,
            ..RemovedFolder::default()
        }]
    );
}

/// A content digest of every ordinary table, row by row and column by column.
pub(super) fn content_digest(db: &Database) -> std::collections::BTreeMap<String, (i64, u64)> {
    use std::hash::{Hash, Hasher};
    let conn = db.connection_for_tests();
    let mut names = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap();
    let tables: Vec<String> = names
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|name| name.unwrap())
        .collect();
    let mut out = std::collections::BTreeMap::new();
    for table in tables {
        // A change counter that every write bumps; it holds no library data.
        if table == "catalogue_health_epoch" {
            continue;
        }
        let Ok(mut stmt) = conn.prepare(&format!("SELECT * FROM \"{table}\" ORDER BY rowid"))
        else {
            continue;
        };
        let columns = stmt.column_count();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        let mut rows = 0i64;
        let Ok(mut cursor) = stmt.query([]) else {
            continue;
        };
        while let Ok(Some(row)) = cursor.next() {
            rows += 1;
            for column in 0..columns {
                format!("{:?}", row.get_ref(column).unwrap()).hash(&mut hasher);
            }
        }
        out.insert(table, (rows, hasher.finish()));
    }
    out
}

/// Apply in one process (`EMUWIZ_CLEANUP_TRIAL_PHASE=apply`), then Undo from a
/// run listed in History in a second, fresh process (`undo`): the whole
/// content of every table must come back, not just the counts.
#[test]
#[ignore = "needs a copy of a real library; see EMUWIZ_CLEANUP_TRIAL_*"]
fn cleanup_trial_undo_after_restart_restores_all_content() {
    let path = std::path::PathBuf::from(std::env::var("EMUWIZ_CLEANUP_TRIAL_DB").unwrap())
        .canonicalize()
        .unwrap();
    let scratch = std::path::PathBuf::from(std::env::var("EMUWIZ_CLEANUP_TRIAL_SCRATCH").unwrap())
        .canonicalize()
        .unwrap();
    assert!(
        path.starts_with(&scratch),
        "the database must be inside the scratch folder"
    );
    let digest_file = scratch.join("content-digest-before.txt");
    let cancel = AtomicBool::new(false);
    let mut db = Database::open_or_create(&path).unwrap();
    match std::env::var("EMUWIZ_CLEANUP_TRIAL_PHASE")
        .unwrap()
        .as_str()
    {
        "apply" => {
            let before = content_digest(&db);
            std::fs::write(&digest_file, format!("{before:?}")).unwrap();
            let gate = PathGate::new();
            let plan =
                preview_cleanup(&db, &gate, CleanupGroup::RelocatedProbable, &cancel).unwrap();
            let receipt = apply_cleanup(&mut db, &plan, &mut |_| {}, &cancel).unwrap();
            println!("APPLIED merged={}", receipt.merged);
            assert_ne!(content_digest(&db), before);
        }
        "undo" => {
            let before = std::fs::read_to_string(&digest_file).unwrap();
            let runs = combine_runs(&path);
            println!("RUNS listed after restart: {}", runs.len());
            let run = runs.iter().find(|run| !run.undone).expect("a run to undo");
            println!("RUN records={} undone={}", run.records, run.undone);
            let restored = db.undo_combine_records(&run.receipt, &cancel).unwrap();
            println!("UNDONE restored={restored}");
            let after = content_digest(&db);
            let same = format!("{after:?}") == before;
            println!("ALL TABLE CONTENT IDENTICAL TO BEFORE: {same}");
            if !same {
                println!("DIFFERENT: {before}\nVS {after:?}");
            }
            assert!(same);
            assert!(combine_runs(&path).iter().all(|run| run.undone));
        }
        other => panic!("unknown phase {other}"),
    }
}

/// A game EmuWiz itself renamed leaves an old record under the old name: the
/// rename history proves the move, so it is offered with the proven moves,
/// combined with Undo, and refused once the history no longer records it.
#[test]
fn a_game_emuwiz_renamed_is_offered_as_a_proven_move_and_checked_again_when_combined() {
    use crate::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY;
    use crate::dat::rename_apply::journal::write_journal;
    use crate::{Config, scan_and_persist};
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let games = root.join("games");
    fs::create_dir_all(&games).unwrap();
    fs::write(games.join("pacman.zip"), "a game").unwrap();
    fs::write(games.join("other.zip"), "another game").unwrap();
    let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![games.clone()],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    scan_and_persist(&mut db, &config, "first").unwrap();
    let (from, to) = (games.join("pacman.zip"), games.join("Pac-Man (World).zip"));
    fs::rename(&from, &to).unwrap();
    scan_and_persist(&mut db, &config, "second").unwrap();
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    let count = |db: &Database| -> i64 {
        db.connection_for_tests()
            .query_row("SELECT count(*) FROM archives", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(count(&db), 3);
    // Without the history the names differ: nothing is offered.
    let before = summarize_library_cleanup(&db, &gate, &cancel).unwrap();
    assert_eq!(before.relocated.clear + before.relocated.probable, 0);

    let journals = root.join(RENAME_TRANSACTIONS_DIRECTORY);
    let record: crate::dat::rename_apply::model::RenameTransaction =
        serde_json::from_value(serde_json::json!({
            "transaction_id": "1-0", "plan_generation": 0, "created_at_unix": 1,
            "source_scan_root": games, "state": "applied",
            "entries": [{
                "source_path": from, "destination_path": to,
                "original_basename": "pacman.zip", "proposed_basename": "Pac-Man (World).zip",
                "identity": {"size_bytes": 6, "modified_unix": 1, "kind": "regular_file"},
                "state": "applied"
            }]
        }))
        .unwrap();
    write_journal(&journals, &record).unwrap();
    let summary = summarize_library_cleanup(&db, &gate, &cancel).unwrap();
    assert_eq!(
        (summary.relocated.clear, summary.relocated.probable),
        (1, 0),
        "{summary:?}"
    );
    let plan = preview_cleanup(&db, &gate, CleanupGroup::RelocatedClear, &cancel).unwrap();
    assert_eq!(plan.counts.combine, 1);
    assert!(
        plan.sample[0].reason.contains("rename history"),
        "{:?}",
        plan.sample
    );

    let receipt = apply_cleanup(&mut db, &plan, &mut |_| {}, &cancel).unwrap();
    assert_eq!((receipt.merged, count(&db)), (1, 2));
    assert_eq!(undo_cleanup(&mut db, &receipt, &cancel).unwrap(), 1);
    assert_eq!(count(&db), 3);

    // The history no longer records the move: the reviewed plan is refused.
    for entry in fs::read_dir(&journals).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            fs::remove_file(path).unwrap();
        }
    }
    assert!(apply_cleanup(&mut db, &plan, &mut |_| {}, &cancel).is_err());
    assert_eq!(count(&db), 3);
}

/// Only what the person picked is combined; a system that differs is shown
/// and stays out of every count and group that acts by itself.
#[test]
fn only_picked_probable_matches_are_combined_and_other_systems_are_only_shown() {
    let (_dir, mut db, _games) = renamed_folder_library();
    let cancel = AtomicBool::new(false);
    let gate = PathGate::new();
    let first_old = "(SELECT min(id) FROM archives WHERE last_verified_missing_at IS NOT NULL)";
    db.connection_for_tests()
        .execute_batch(&format!(
            "UPDATE platform_assignments SET platform='gbc' WHERE archive_id={first_old}"
        ))
        .unwrap();
    let summary = summarize_library_cleanup(&db, &gate, &cancel).unwrap();
    assert_eq!(summary.relocated.probable, 7);
    let shown = probable_matches(&db, &gate).unwrap();
    assert_eq!(shown.len(), 8);
    assert!(shown.iter().all(|m| m.old_folder.ends_with("old-name")));
    assert!(shown.iter().all(|m| m.new_folder.ends_with("new-name")));
    let deep = system_folder(Some(&"/g".into()), std::path::Path::new("/g/snes/A/A.zip"));
    assert_eq!(deep, PathBuf::from("/g/snes"));
    let top = system_folder(Some(&"/g".into()), std::path::Path::new("/g/A.zip"));
    assert_eq!(top, PathBuf::from("/g"));
    let differs: Vec<_> = shown
        .iter()
        .filter(|m| m.old_system != m.new_system)
        .collect();
    assert_eq!(differs.len(), 1);
    assert_eq!(differs[0].old_system.as_deref(), Some("gbc"));
    assert_eq!(differs[0].new_system.as_deref(), Some("gb"));
    assert_eq!(differs[0].removed_folder, None);
    let proven = preview_cleanup(&db, &gate, CleanupGroup::RelocatedClear, &cancel).unwrap();
    assert_eq!(proven.counts.combine, 0);

    let records = |db: &Database| -> i64 {
        db.connection_for_tests()
            .query_row("SELECT count(*) FROM archives", [], |r| r.get(0))
            .unwrap()
    };
    let before = records(&db);
    let picked = [differs[0].clone(), shown[7].clone()];
    let mut stale = picked.clone();
    stale[0].new_path = "/elsewhere/game.zip".into();
    assert!(combine_chosen(&mut db, &stale, &[], &mut |_| {}, &cancel).is_err());
    assert!(combine_chosen(&mut db, &[], &[], &mut |_| {}, &cancel).is_err());
    assert_eq!(records(&db), before);

    let receipt = combine_chosen(&mut db, &picked, &[], &mut |_| {}, &cancel).unwrap();
    assert_eq!((receipt.merged, records(&db)), (2, before - 2));
    let left = probable_matches(&db, &gate).unwrap();
    assert_eq!(left.len(), 6);
    assert!(left.iter().all(|m| picked.iter().all(|p| p.old != m.old)));
    undo_cleanup(&mut db, &receipt, &cancel).unwrap();
    assert_eq!(probable_matches(&db, &gate).unwrap(), shown);
}

/// No scan looks at a removed folder again: its records are found by looking
/// for the files, offered only while the folder answers and they are gone.
#[test]
fn a_removed_folders_unmarked_records_are_reviewed_only_when_the_files_are_seen_gone() {
    use crate::{Config, scan_and_persist};
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (before, now) = (root.join("before"), root.join("now"));
    fs::create_dir_all(&before).unwrap();
    fs::create_dir_all(&now).unwrap();
    for name in ["moved.zip", "kept.zip"] {
        fs::write(before.join(name), name).unwrap();
    }
    let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    let config = |folder: &PathBuf| Config {
        configured_source_roots: None,
        source_folders: vec![folder.clone()],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    scan_and_persist(&mut db, &config(&before), "first").unwrap();
    for name in ["moved.zip", "kept.zip"] {
        fs::copy(before.join(name), now.join(name)).unwrap();
    }
    fs::remove_file(before.join("moved.zip")).unwrap();
    scan_and_persist(&mut db, &config(&now), "second").unwrap();
    db.connection_for_tests()
        .execute(
            "UPDATE source_folders SET removed_from_config_at='t' \
             WHERE id=(SELECT source_folder_id FROM archives ORDER BY id LIMIT 1)",
            [],
        )
        .unwrap();
    db.connection_for_tests()
        .execute(
            "UPDATE archives SET last_verified_missing_at=NULL WHERE source_folder_id=\
             (SELECT id FROM source_folders WHERE removed_from_config_at IS NOT NULL)",
            [],
        )
        .unwrap();
    let cancel = AtomicBool::new(false);
    let gate = PathGate::new();
    let summary = summarize_library_cleanup(&db, &gate, &cancel).unwrap();
    assert_eq!(
        (summary.relocated.clear, summary.relocated.probable),
        (0, 0)
    );
    let shown = probable_matches(&db, &gate).unwrap();
    assert_eq!(
        shown.len(),
        1,
        "the file still there is no match: {shown:?}"
    );
    assert_eq!(shown[0].old_path, before.join("moved.zip"));
    assert_eq!(shown[0].removed_folder.as_ref(), Some(&before));
    assert!(!shown[0].storage_unknown, "the scan recorded its storage");
    // Another drive at that place now: nothing there is known to be gone.
    let source: i64 = db
        .connection_for_tests()
        .query_row(
            "SELECT id FROM source_folders WHERE removed_from_config_at IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let (recorded, _) = db.catalogue_source_binding(source).unwrap().unwrap();
    let record = |db: &Database, json: &str| {
        db.connection_for_tests()
            .execute(
                "UPDATE source_scan_bindings SET root_identity_json=?1 WHERE source_folder_id=?2",
                (json, source),
            )
            .unwrap();
    };
    let mut other: crate::catalogue_health::SourceRootBinding =
        serde_json::from_str(&recorded).unwrap();
    other.inode += 1;
    record(&db, &serde_json::to_string(&other).unwrap());
    assert!(probable_matches(&db, &gate).unwrap().is_empty());
    // No storage was ever recorded: listed as unknown, and combined only
    // when the person answers for that folder.
    record(&db, "{}");
    let unknown = probable_matches(&db, &gate).unwrap();
    assert!(unknown.len() == 1 && unknown[0].storage_unknown);
    // Nothing that acts by itself counts or offers it, a proven move included.
    db.connection_for_tests()
        .execute(
            "UPDATE archives SET archive_hash=?1, last_verified_missing_at=\
             CASE WHEN source_folder_id=?2 THEN 't' END WHERE file_name_cached LIKE 'moved%'",
            ("a".repeat(64), source),
        )
        .unwrap();
    let summary = summarize_library_cleanup(&db, &gate, &cancel).unwrap();
    assert_eq!(
        (summary.relocated.clear, summary.relocated.probable),
        (0, 0)
    );
    db.connection_for_tests()
        .execute(
            "UPDATE archives SET archive_hash=NULL, last_verified_missing_at=NULL",
            [],
        )
        .unwrap();
    let folder = std::slice::from_ref(&before);
    assert!(combine_chosen(&mut db, &unknown, &[], &mut |_| {}, &cancel).is_err());
    let receipt = combine_chosen(&mut db, &unknown, folder, &mut |_| {}, &cancel).unwrap();
    assert_eq!(receipt.merged, 1);
    let run = combine_runs(db.path()).into_iter().find(|run| !run.undone);
    let answer = run.unwrap().answer.expect("the person's answer is kept");
    assert_eq!(
        (answer.said_gone, answer.other_system),
        (vec![before.clone()], 0)
    );
    undo_cleanup(&mut db, &receipt, &cancel).unwrap();
    record(&db, &recorded);
    let receipt = combine_chosen(&mut db, &shown, &[], &mut |_| {}, &cancel).unwrap();
    assert_eq!(receipt.merged, 1);
    undo_cleanup(&mut db, &receipt, &cancel).unwrap();
    assert_eq!(probable_matches(&db, &gate).unwrap(), shown);
    // A folder that is empty or gone answers nothing for certain.
    fs::remove_file(before.join("kept.zip")).unwrap();
    assert!(probable_matches(&db, &gate).unwrap().is_empty());
}

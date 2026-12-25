use super::*;
use crate::catalogue_health::{ScanCoverageState, SourceRootBinding, SourceScanCoverage};

fn config(roots: Vec<PathBuf>, temp: &Path) -> Config {
    Config {
        configured_source_roots: None,
        source_folders: roots,
        mount_root: temp.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    }
}

#[test]
fn targeted_platform_scan_preserves_unattempted_sources() {
    let temp = tempfile::tempdir().unwrap();
    let roots: Vec<_> = ["arcade", "snes", "ps2"]
        .into_iter()
        .map(|n| temp.path().join(n))
        .collect();
    let mut db = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
    for root in &roots {
        fs::create_dir_all(root).unwrap();
        fs::write(root.join("game.zip"), b"game").unwrap();
    }
    scan_and_persist(&mut db, &config(roots.clone(), temp.path()), "initial").unwrap();
    let before = db.load_archives().unwrap();
    for root in &roots[1..] {
        fs::remove_file(root.join("game.zip")).unwrap();
    }
    let folders = db.register_source_folders(&roots).unwrap();
    let scan = scan_and_persist_folders(&mut db, &folders[..1], "targeted").unwrap();
    let coverage = db.scan_coverage(scan.scan_run_id).unwrap();
    assert_eq!(
        coverage
            .iter()
            .filter(|c| c.state == ScanCoverageState::NotAttempted)
            .count(),
        2
    );
    assert_eq!(
        db.discovery_run_status(scan.scan_run_id).unwrap(),
        Some(DiscoveryRunStatus::Partial)
    );
    assert_eq!(db.load_archives().unwrap()[1..], before[1..]);
}

#[test]
fn a_scan_stopped_after_the_first_source_keeps_it_and_leaves_the_rest_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let roots: Vec<_> = ["arcade", "snes", "ps2"]
        .into_iter()
        .map(|n| temp.path().join(n))
        .collect();
    let mut db = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
    for root in &roots {
        fs::create_dir_all(root).unwrap();
        fs::write(root.join("game.zip"), b"game").unwrap();
    }
    scan_and_persist(&mut db, &config(roots.clone(), temp.path()), "initial").unwrap();
    let before = db.load_archives().unwrap();
    fs::write(roots[0].join("new.zip"), b"new game").unwrap();
    for root in &roots[1..] {
        fs::remove_file(root.join("game.zip")).unwrap();
    }
    let folders = db.register_source_folders(&roots).unwrap();

    // Stop is pressed just as the first source's walk finishes.
    let cancel: &'static std::sync::atomic::AtomicBool =
        Box::leak(Box::new(std::sync::atomic::AtomicBool::new(false)));
    nested_scan::test_hook::after_discovery(|| {
        cancel.store(true, std::sync::atomic::Ordering::Relaxed)
    });
    let mut seen = Vec::new();
    let mut sink = |progress: crate::job_progress::JobProgress| seen.push(progress);
    let mut control = crate::ScanControl::new(cancel, &mut sink);
    let scan = scan_and_persist_folders_controlled(
        &mut db,
        &folders,
        "stopped",
        &[],
        Path::new(""),
        &mut control,
    )
    .unwrap();
    // Where Resume carries on: exactly the two sources not reached.
    assert_eq!(
        control.stopped_at,
        Some(crate::ScanStoppedAt::Sources(roots[1..].to_vec()))
    );
    drop(control);

    // Only the first source was read: its place among the three, its name,
    // and the files looked at when its walk began (none) and when it ended
    // (its two games). Reading never gives a total, so never a percentage.
    let reading: Vec<_> = seen
        .iter()
        .filter_map(|p| p.reading_folder_now().map(|now| (now, p.total)))
        .collect();
    assert_eq!(
        reading.first(),
        Some(&(("Reading folder 1 of 3: arcade", 0), None))
    );
    assert_eq!(
        reading.last(),
        Some(&(("Reading folder 1 of 3: arcade", 2), None))
    );
    assert!(
        reading.iter().all(
            |((folder, _), total)| *folder == "Reading folder 1 of 3: arcade" && total.is_none()
        ),
        "{reading:?}"
    );
    assert_eq!(seen.last().unwrap().phase, "Saving the library");
    let coverage = db.scan_coverage(scan.scan_run_id).unwrap();
    let states: Vec<_> = coverage.iter().map(|c| c.state).collect();
    assert_eq!(
        states
            .iter()
            .filter(|s| **s == ScanCoverageState::NotAttempted)
            .count(),
        2
    );
    assert!(
        coverage
            .iter()
            .any(|c| c.root == roots[0] && c.state == ScanCoverageState::Complete)
    );
    // The finished source was saved; the others were never marked missing.
    let after = db.load_archives().unwrap();
    assert!(
        after
            .iter()
            .any(|a| a.relative_path == Path::new("new.zip"))
    );
    for archive in before
        .iter()
        .filter(|a| !a.absolute_path.starts_with(&roots[0]))
    {
        assert!(after.contains(archive), "{archive:?}");
    }
}

#[test]
fn a_long_scan_says_how_many_files_it_has_looked_at_and_how_many_games_it_has_saved() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("snes");
    fs::create_dir_all(&root).unwrap();
    for name in ["a.zip", "b.zip", "c.zip"] {
        fs::write(root.join(name), name.as_bytes()).unwrap();
    }
    let mut db = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
    let folders = db
        .register_source_folders(std::slice::from_ref(&root))
        .unwrap();

    // Both the walk and the save take longer than the half second between
    // two reports: the walk waits once, after the first game it finds, and
    // the save waits before its first game.
    let slow = std::time::Duration::from_millis(600);
    let mut waited = false;
    crate::scan_test_hook::on_archive_found(move || {
        if !std::mem::replace(&mut waited, true) {
            std::thread::sleep(slow);
        }
    });
    nested_scan::test_hook::before_persist(move || std::thread::sleep(slow));
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut seen = Vec::new();
    let mut sink = |progress: crate::job_progress::JobProgress| seen.push(progress);
    let mut control = crate::ScanControl::new(&cancel, &mut sink);
    let scan = scan_and_persist_folders_controlled(
        &mut db,
        &folders,
        "watched",
        &[],
        Path::new(""),
        &mut control,
    );
    crate::scan_test_hook::clear();
    let scan = scan.unwrap();
    drop(control);
    assert_eq!(scan.counts.archives_added, 3);

    // Reading: none when the walk began, one while it was still reading
    // (told by the walk itself), all three when it had ended.
    let reading: Vec<_> = seen.iter().filter_map(|p| p.reading_folder_now()).collect();
    let folder = "Reading folder 1 of 1: snes";
    assert_eq!(reading.first(), Some(&(folder, 0)));
    assert!(reading.contains(&(folder, 1)), "{reading:?}");
    assert_eq!(reading.last(), Some(&(folder, 3)));
    assert!(
        reading.windows(2).all(|pair| pair[0].1 <= pair[1].1),
        "{reading:?}"
    );
    // No total is known while reading, so nothing can show a percentage.
    assert!(
        seen.iter()
            .filter(|p| p.reading_folder_now().is_some())
            .all(|p| p.total.is_none() && p.percent().is_none())
    );

    // Between the two: the folder has been read, with its three files, told
    // once, after the last reading report and before the first saving one.
    let recording: Vec<_> = seen
        .iter()
        .enumerate()
        .filter_map(|(at, p)| p.recording_folder_now().map(|now| (at, now)))
        .collect();
    let [(told_at, told)] = recording.as_slice() else {
        panic!("{recording:?}");
    };
    assert_eq!(*told, ("Folder 1 of 1: snes", 3));
    assert!(seen[*told_at].total.is_none() && seen[*told_at].percent().is_none());
    assert!(
        seen[..*told_at]
            .iter()
            .all(|p| p.saving_folder_now().is_none())
    );
    assert!(
        seen[*told_at..]
            .iter()
            .all(|p| p.reading_folder_now().is_none())
    );

    // Saving: how many of the three games found are saved so far.
    let saving: Vec<_> = seen.iter().filter_map(|p| p.saving_folder_now()).collect();
    assert_eq!(
        saving.first(),
        Some(&("Saving folder 1 of 1: snes", 0, 3)),
        "{saving:?}"
    );
    assert!(
        saving.iter().all(
            |(folder, saved, games)| *folder == "Saving folder 1 of 1: snes"
                && saved <= games
                && *games == 3
        ),
        "{saving:?}"
    );
    // Reading comes before saving, and the scan still ends by saving the library.
    let first_saving = seen
        .iter()
        .position(|p| p.saving_folder_now().is_some())
        .unwrap();
    assert!(
        seen[first_saving..]
            .iter()
            .all(|p| p.reading_folder_now().is_none())
    );
    assert_eq!(seen.last().unwrap().phase, "Saving the library");
}

#[test]
fn a_scan_paused_inside_a_source_saves_what_it_reached_and_resume_finishes_it() {
    let temp = tempfile::tempdir().unwrap();
    let roots: Vec<_> = ["snes", "ps2"]
        .into_iter()
        .map(|n| temp.path().join(n))
        .collect();
    let mut db = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
    for root in &roots {
        fs::create_dir_all(root).unwrap();
        fs::write(root.join("game.zip"), b"game").unwrap();
    }
    scan_and_persist(&mut db, &config(roots.clone(), temp.path()), "initial").unwrap();
    let before = db.load_archives().unwrap();
    // The first source changed: one game went, three arrived. The second
    // lost its game too, but is never reached.
    fs::remove_file(roots[0].join("game.zip")).unwrap();
    for name in ["new1.zip", "new2.zip", "new3.zip"] {
        fs::write(roots[0].join(name), name.as_bytes()).unwrap();
    }
    fs::remove_file(roots[1].join("game.zip")).unwrap();
    let folders = db.register_source_folders(&roots).unwrap();

    // Pause is pressed as soon as the walk has found its first new game.
    let cancel: &'static std::sync::atomic::AtomicBool =
        Box::leak(Box::new(std::sync::atomic::AtomicBool::new(false)));
    crate::scan_test_hook::on_archive_found(|| {
        cancel.store(true, std::sync::atomic::Ordering::Relaxed)
    });
    let mut seen = Vec::new();
    let mut sink = |progress: crate::job_progress::JobProgress| seen.push(progress);
    let mut control = crate::ScanControl::new(cancel, &mut sink);
    let scan = scan_and_persist_folders_controlled(
        &mut db,
        &folders,
        "paused",
        &[],
        Path::new(""),
        &mut control,
    );
    crate::scan_test_hook::clear();
    let scan = scan.unwrap();
    let stopped_at = control.stopped_at.clone().unwrap();
    drop(control);
    // The walk was stopped part-way, so nothing says the folder was read.
    assert!(
        seen.iter().all(|p| p.recording_folder_now().is_none()),
        "{seen:?}"
    );
    let crate::ScanStoppedAt::WithinSource {
        source,
        entries_checked,
        later,
    } = &stopped_at
    else {
        panic!("{stopped_at:?}");
    };
    assert_eq!(source, &roots[0]);
    assert_eq!(later, &roots[1..]);
    assert!((1..=3).contains(entries_checked), "{entries_checked}");
    assert_eq!(stopped_at.sources_left(), roots);

    let coverage = db.scan_coverage(scan.scan_run_id).unwrap();
    let state = |root: &Path| coverage.iter().find(|c| c.root == root).unwrap().state;
    assert_eq!(state(&roots[0]), ScanCoverageState::Partial);
    assert_eq!(state(&roots[1]), ScanCoverageState::NotAttempted);
    // Exactly the game reached is saved; the removed game and the other
    // source are kept exactly as they were (never marked missing).
    let after = db.load_archives().unwrap();
    let new_saved = |archives: &[PersistedArchive]| {
        archives
            .iter()
            .filter(|a| a.relative_path.to_string_lossy().starts_with("new"))
            .count()
    };
    assert_eq!(new_saved(&after), 1);
    for archive in &before {
        assert!(after.contains(archive), "{archive:?}");
    }

    // Resume walks the part-scanned source again from the saved state and
    // finishes it; now the removed game is known to be gone.
    let left = stopped_at.sources_left();
    let resumed: Vec<_> = folders
        .iter()
        .filter(|f| left.contains(&f.path))
        .cloned()
        .collect();
    let scan = scan_and_persist_folders(&mut db, &resumed, "resumed").unwrap();
    let after = db.load_archives().unwrap();
    assert_eq!(new_saved(&after), 3);
    let coverage = db.scan_coverage(scan.scan_run_id).unwrap();
    assert!(
        coverage
            .iter()
            .all(|c| c.state == ScanCoverageState::Complete)
    );
    assert!(!after.iter().any(|a| before.contains(a)));
}

#[test]
fn missing_authority_reservation_serializes_source_removal_until_commit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("games");
    fs::create_dir(&root).unwrap();
    let mut db = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
    let source = db.register_source_folders(&[root]).unwrap().remove(0);
    let path = db.path().to_path_buf();
    let tx = db.connection.savepoint().unwrap();
    catalogue_health::lock_missing_authority(&tx).unwrap();

    let other = Connection::open(path).unwrap();
    other.busy_timeout(Duration::from_millis(25)).unwrap();
    let blocked = other.execute(
        "UPDATE source_folders SET removed_from_config_at='race' WHERE id=?1",
        [source.id],
    );
    assert!(
        blocked.is_err(),
        "another connection changed source authority while reserved"
    );
    assert_eq!(
        other
            .query_row(
                "SELECT removed_from_config_at IS NOT NULL FROM source_folders WHERE id=?1",
                [source.id],
                |r| r.get::<_, bool>(0),
            )
            .unwrap(),
        false,
    );
    tx.commit().unwrap();
    other
        .execute(
            "UPDATE source_folders SET removed_from_config_at='after-commit' WHERE id=?1",
            [source.id],
        )
        .unwrap();
}

#[test]
fn missing_authority_is_rechecked_when_source_is_removed_after_preflight() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("games");
    fs::create_dir(&root).unwrap();
    let archive_path = root.join("game.zip");
    fs::write(&archive_path, b"fixture").unwrap();
    let mut db = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
    let source = db
        .register_source_folders(std::slice::from_ref(&root))
        .unwrap()
        .remove(0);
    db.upsert_archive(
        source.id,
        &root,
        &Archive::from_path(&archive_path).unwrap(),
    )
    .unwrap();
    let run = scan_and_persist(
        &mut db,
        &config(vec![root.clone()], temp.path()),
        "complete",
    )
    .unwrap()
    .scan_run_id;
    fs::remove_file(&archive_path).unwrap();
    let binding = crate::catalogue_health::SourceRootBinding::inspect(&root).unwrap();

    // This is the public path's early authority check, before filesystem
    // probes. A concurrent configuration write lands before its write boundary.
    catalogue_health::assert_missing_authority(
        &db.connection,
        source.id,
        run,
        root.as_os_str().as_bytes(),
        &binding,
    )
    .unwrap();
    let other = Connection::open(db.path()).unwrap();
    other
        .execute(
            "UPDATE source_folders SET removed_from_config_at='raced' WHERE id=?1",
            [source.id],
        )
        .unwrap();

    let tx = db.connection.savepoint().unwrap();
    catalogue_health::lock_missing_authority(&tx).unwrap();
    assert!(
        catalogue_health::assert_missing_authority(
            &tx,
            source.id,
            run,
            root.as_os_str().as_bytes(),
            &binding,
        )
        .is_err()
    );
    assert_eq!(
        tx.query_row(
            "SELECT last_verified_missing_at IS NOT NULL FROM archives WHERE source_folder_id=?1",
            [source.id],
            |r| r.get::<_, bool>(0),
        )
        .unwrap(),
        false,
    );
}

#[test]
fn partial_platform_proof_cannot_authorize_missing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("games");
    fs::create_dir(&root).unwrap();
    let path = root.join("game.zip");
    fs::write(&path, b"game").unwrap();
    let mut db = Database::open_or_create(temp.path().join("db")).unwrap();
    let source = db
        .register_source_folders(std::slice::from_ref(&root))
        .unwrap()
        .remove(0);
    let id = db
        .upsert_archive(source.id, &root, &Archive::from_path(&path).unwrap())
        .unwrap()
        .archive_id;
    fs::remove_file(path).unwrap();
    let run = db.start_scan_run("partial-platform", None).unwrap();
    db.record_scan_coverage(
        run,
        &SourceScanCoverage {
            source_id: source.id,
            root_identity: crate::catalogue_health::source_root_identity(&root),
            root,
            state: ScanCoverageState::Partial,
            excluded_roots: vec![],
            diagnostic: Some("only Arcade was enumerated".into()),
        },
    )
    .unwrap();
    assert_eq!(
        db.mark_unseen_archives_missing(run, source.id, &[], &[])
            .unwrap(),
        0
    );
    assert!(
        db.load_archives()
            .unwrap()
            .iter()
            .find(|a| a.id == id)
            .unwrap()
            .last_verified_missing_at
            .is_none()
    );
}

#[test]
fn complete_scan_does_not_call_an_existing_unseen_file_missing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("games");
    fs::create_dir(&root).unwrap();
    let path = root.join("game.zip");
    fs::write(&path, b"game").unwrap();
    let mut db = Database::open_or_create(temp.path().join("db")).unwrap();
    let source = db
        .register_source_folders(std::slice::from_ref(&root))
        .unwrap()
        .remove(0);
    let binding = crate::catalogue_health::SourceRootBinding::inspect(&root).unwrap();
    // Model the normal first-scan capture before catalogue rows establish history.
    assert!(
        db.bind_scan_source(source.id, (binding.device, binding.inode))
            .unwrap()
    );
    db.upsert_archive(source.id, &root, &Archive::from_path(&path).unwrap())
        .unwrap();
    let run = db.start_scan_run("complete", None).unwrap();
    db.record_scan_coverage(
        run,
        &SourceScanCoverage {
            source_id: source.id,
            root_identity: crate::catalogue_health::source_root_identity(&root),
            root,
            state: ScanCoverageState::Complete,
            excluded_roots: vec![],
            diagnostic: None,
        },
    )
    .unwrap();
    assert_eq!(
        db.mark_unseen_archives_missing(run, source.id, &[], &[])
            .unwrap(),
        0
    );
    assert!(
        db.load_archives().unwrap()[0]
            .last_verified_missing_at
            .is_none()
    );
}

#[test]
fn excluded_nested_source_is_not_reconciled_by_parent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("games");
    let child = root.join("snes");
    fs::create_dir_all(&child).unwrap();
    let path = child.join("game.zip");
    fs::write(&path, b"game").unwrap();
    let mut db = Database::open_or_create(temp.path().join("db")).unwrap();
    let folders = db
        .register_source_folders(&[root.clone(), child.clone()])
        .unwrap();
    db.upsert_archive(folders[0].id, &root, &Archive::from_path(&path).unwrap())
        .unwrap();
    fs::remove_file(path).unwrap();
    let scan = scan_and_persist_folders(&mut db, &folders[..1], "parent-only").unwrap();
    assert_eq!(scan.counts.archives_missing, 0);
    assert!(
        db.load_archives().unwrap()[0]
            .last_verified_missing_at
            .is_none()
    );
}

#[test]
fn recoverable_walk_error_withholds_missing_state() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("games");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("gone.zip"), b"game").unwrap();
    let mut db = Database::open_or_create(temp.path().join("db")).unwrap();
    let config = config(vec![root.clone()], temp.path());
    scan_and_persist(&mut db, &config, "initial").unwrap();
    fs::remove_file(root.join("gone.zip")).unwrap();
    let mut deep = root.clone();
    for _ in 0..130 {
        deep = deep.join("a");
        fs::create_dir(&deep).unwrap();
    }
    let scan = scan_and_persist(&mut db, &config, "depth-bound").unwrap();
    assert_eq!(
        db.scan_coverage(scan.scan_run_id).unwrap()[0].state,
        ScanCoverageState::Partial
    );
    assert!(
        db.load_archives().unwrap()[0]
            .last_verified_missing_at
            .is_none()
    );
}

#[test]
fn replaced_source_root_invalidates_coverage_proof() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("games");
    fs::create_dir(&root).unwrap();
    let path = root.join("game.zip");
    fs::write(&path, b"game").unwrap();
    let mut db = Database::open_or_create(temp.path().join("db")).unwrap();
    let source = db
        .register_source_folders(std::slice::from_ref(&root))
        .unwrap()
        .remove(0);
    db.upsert_archive(source.id, &root, &Archive::from_path(&path).unwrap())
        .unwrap();
    let run = db.start_scan_run("complete", None).unwrap();
    db.record_scan_coverage(
        run,
        &SourceScanCoverage {
            source_id: source.id,
            root_identity: crate::catalogue_health::source_root_identity(&root),
            root: root.clone(),
            state: ScanCoverageState::Complete,
            excluded_roots: vec![],
            diagnostic: None,
        },
    )
    .unwrap();
    fs::rename(&root, temp.path().join("previous-root")).unwrap();
    fs::create_dir(&root).unwrap();
    assert!(
        db.mark_unseen_archives_missing(run, source.id, &[], &[])
            .is_err()
    );
    assert!(
        db.load_archives().unwrap()[0]
            .last_verified_missing_at
            .is_none()
    );
}

#[test]
fn failed_run_cannot_use_a_prior_complete_coverage_proof() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("games");
    fs::create_dir(&root).unwrap();
    let path = root.join("game.zip");
    fs::write(&path, b"game").unwrap();
    let mut db = Database::open_or_create(temp.path().join("db")).unwrap();
    let source = db
        .register_source_folders(std::slice::from_ref(&root))
        .unwrap()
        .remove(0);
    db.upsert_archive(source.id, &root, &Archive::from_path(&path).unwrap())
        .unwrap();
    let run = db.start_scan_run("complete", None).unwrap();
    db.record_scan_coverage(
        run,
        &SourceScanCoverage {
            source_id: source.id,
            root_identity: crate::catalogue_health::source_root_identity(&root),
            root,
            state: ScanCoverageState::Complete,
            excluded_roots: vec![],
            diagnostic: None,
        },
    )
    .unwrap();
    fs::remove_file(path).unwrap();
    db.fail_scan_run(run, "failed before completion").unwrap();
    assert_eq!(
        db.mark_unseen_archives_missing(run, source.id, &[], &[])
            .unwrap(),
        0
    );
    assert!(
        db.load_archives().unwrap()[0]
            .last_verified_missing_at
            .is_none()
    );
}

#[test]
fn migration_safety_bookkeeping_is_additive_idempotent_and_atomic() {
    let temp = tempfile::tempdir().unwrap();
    // The contract is "every migration, in order, once": the newest schema,
    // not a number frozen when this test was written.
    let latest = MIGRATIONS.last().unwrap().version;
    // 24 is the schema before discovery-import history (migration 25).
    for version in [16, 21, 22, 24] {
        let path = temp.path().join(format!("schema-{version}"));
        let mut connection = open_connection(&path).unwrap();
        apply_migrations(&mut connection, &MIGRATIONS[..version]).unwrap();
        connection.execute("INSERT INTO source_folders(id,path,first_seen_at,last_seen_in_config_at) VALUES(1,?1,'old','old')",[b"/historical/source".as_slice()]).unwrap();
        connection.execute("INSERT INTO archives(id,source_folder_id,relative_path,absolute_path_cached,file_name_cached,archive_kind,display_name,normalized_name,first_seen_at,last_seen_at,last_verified_missing_at,created_at,updated_at) VALUES(1,1,X'61',X'62',X'61','zip','a','a','old','old','missing','old','old')",[]).unwrap();
        // From schema 23 the epoch triggers already count the fixture rows;
        // later migrations must leave that count as it is.
        let epoch_before: i64 = if version >= 23 {
            connection
                .query_row("SELECT revision FROM catalogue_health_epoch", [], |r| {
                    r.get(0)
                })
                .unwrap()
        } else {
            0
        };
        if version == 22 {
            connection.execute_batch("CREATE TRIGGER reject_23 BEFORE INSERT ON schema_migrations WHEN NEW.version=23 BEGIN SELECT RAISE(ABORT,'injected bookkeeping failure'); END;").unwrap();
            assert!(apply_migrations(&mut connection, MIGRATIONS).is_err());
            assert_eq!(
                connection
                    .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                    .unwrap(),
                22
            );
            assert_eq!(connection.query_row("SELECT count(*) FROM sqlite_master WHERE name IN ('source_scan_bindings','catalogue_health_epoch')",[],|r|r.get::<_,i64>(0)).unwrap(),0);
            connection.execute_batch("DROP TRIGGER reject_23").unwrap();
        }
        if version == 24 {
            // Migration 25's bookkeeping failing rolls its tables back too.
            connection.execute_batch("CREATE TRIGGER reject_25 BEFORE INSERT ON schema_migrations WHEN NEW.version=25 BEGIN SELECT RAISE(ABORT,'injected bookkeeping failure'); END;").unwrap();
            assert!(apply_migrations(&mut connection, MIGRATIONS).is_err());
            assert_eq!(
                connection
                    .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                    .unwrap(),
                24
            );
            assert_eq!(connection.query_row("SELECT count(*) FROM sqlite_master WHERE name IN ('discovery_import_operations','discovery_import_records')",[],|r|r.get::<_,i64>(0)).unwrap(),0);
            connection.execute_batch("DROP TRIGGER reject_25").unwrap();
        }
        apply_migrations(&mut connection, MIGRATIONS).unwrap();
        apply_migrations(&mut connection, MIGRATIONS).unwrap();
        assert_eq!(
            connection
                .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            latest
        );
        // Bookkeeping: exactly one row per migration, in order, none skipped.
        let recorded: Vec<i64> = connection
            .prepare("SELECT version FROM schema_migrations ORDER BY version")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            recorded,
            MIGRATIONS.iter().map(|m| m.version).collect::<Vec<_>>()
        );
        assert_eq!(recorded, (1..=latest).collect::<Vec<_>>());
        // Migration 25 is additive: its history starts empty and the
        // pre-existing archive row is untouched.
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM discovery_import_records", [], |r| r
                    .get::<_, i64>(
                    0
                ))
                .unwrap(),
            0
        );
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM archives", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT last_verified_missing_at FROM archives WHERE id=1",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "missing"
        );
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM source_scan_bindings", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            connection
                .query_row("SELECT revision FROM catalogue_health_epoch", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            epoch_before
        );
        assert_eq!(
            connection
                .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
        assert!(
            connection
                .prepare("PRAGMA foreign_key_check")
                .unwrap()
                .query([])
                .unwrap()
                .next()
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn root_changed_after_folder_persistence_refuses_the_outer_commit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("games");
    fs::create_dir(&root).unwrap();
    let path = root.join("game.zip");
    fs::write(&path, b"fixture").unwrap();
    let mut db = Database::open_or_create(temp.path().join("db")).unwrap();
    let source = db
        .register_source_folders(std::slice::from_ref(&root))
        .unwrap()
        .remove(0);
    let id = db
        .upsert_archive(source.id, &root, &Archive::from_path(&path).unwrap())
        .unwrap()
        .archive_id;
    db.begin_catalogue_refresh().unwrap();
    let run = db.start_scan_run("late root change", None).unwrap();
    let identity = crate::catalogue_health::source_root_identity(&root).unwrap();
    assert!(db.bind_scan_source(source.id, identity).unwrap());
    db.record_scan_coverage(
        run,
        &SourceScanCoverage {
            source_id: source.id,
            root_identity: Some(identity),
            root: root.clone(),
            state: ScanCoverageState::Complete,
            excluded_roots: vec![],
            diagnostic: None,
        },
    )
    .unwrap();
    db.connection
        .execute(
            "UPDATE archives SET last_verified_missing_at='staged-before-outer-commit' WHERE id=?1",
            [id],
        )
        .unwrap();
    fs::rename(&root, temp.path().join("original")).unwrap();
    fs::create_dir(&root).unwrap();
    assert!(db.validate_scan_source_commit(run).is_err());
    db.rollback_catalogue_refresh();
    assert_eq!(
        db.load_archives().unwrap()[0].last_verified_missing_at,
        None
    );
    assert_eq!(
        fs::read(temp.path().join("original/game.zip")).unwrap(),
        b"fixture"
    );
}

#[test]
fn virgin_source_binding_requires_explicit_fresh_review_before_bounded_import() {
    use crate::ingestion::{
        bounded_import::{begin_bounded_preview, prepare_bounded_import},
        preview::preview_media,
    };
    use std::sync::atomic::AtomicBool;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("zxs");
    fs::create_dir(&root).unwrap();
    let cfg = temp.path().join("config.toml");
    let database = temp.path().join("library.sqlite3");
    crate::add_source_folder_at(&cfg, &database, &root).unwrap();
    let mut db = Database::open_or_create(&database).unwrap();
    let source = db.list_source_folders().unwrap().remove(0);
    let before = fs::read(&database).unwrap();
    let review = db.review_source_rebind(source.id).unwrap();
    assert_eq!(review.generation, 0);
    assert_eq!(review.archive_count, 0);
    assert!(db.source_binding(source.id).unwrap().is_none());
    assert_eq!(
        fs::read(&database).unwrap(),
        before,
        "assessment must not write"
    );
    let mut bytes = vec![0; 49182];
    bytes[7] = 128;
    bytes[29] = 1;
    fs::write(root.join("new.z80"), bytes).unwrap();
    let report = preview_media(
        &config(vec![root.clone()], temp.path()),
        &[],
        &[],
        &[],
        &AtomicBool::new(false),
        &mut |_, _| {},
    )
    .unwrap();
    assert!(prepare_bounded_import(&report, begin_bounded_preview(&db, &cfg).unwrap()).is_err());
    db.confirm_source_rebind(&review).unwrap();
    assert!(db.source_binding_current(source.id, &root).unwrap());
    assert!(db.load_archives().unwrap().is_empty());
    assert_eq!(
        db.connection
            .query_row("SELECT COUNT(*) FROM scan_runs", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(prepare_bounded_import(&report, begin_bounded_preview(&db, &cfg).unwrap()).is_ok());
    assert!(
        db.confirm_source_rebind(&review).is_err(),
        "a confirmed review is not replayable"
    );
}

#[test]
fn virgin_source_binding_refuses_changed_root_and_changed_catalogue_epoch() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("games");
    fs::create_dir(&root).unwrap();
    let mut db = Database::open_or_create(temp.path().join("db")).unwrap();
    let source = db
        .register_source_folders(std::slice::from_ref(&root))
        .unwrap()
        .remove(0);
    let review = db.review_source_rebind(source.id).unwrap();
    fs::rename(&root, temp.path().join("old")).unwrap();
    fs::create_dir(&root).unwrap();
    assert!(db.confirm_source_rebind(&review).is_err());
    assert!(db.source_binding(source.id).unwrap().is_none());
    let review = db.review_source_rebind(source.id).unwrap();
    db.connection
        .execute(
            "UPDATE source_folders SET source_role='firmware' WHERE id=?1",
            [source.id],
        )
        .unwrap();
    assert!(db.confirm_source_rebind(&review).is_err());
    assert!(db.source_binding(source.id).unwrap().is_none());
}

#[test]
fn storage_that_is_away_is_told_from_storage_that_is_not_confirmed() {
    use crate::bounded_paths::PathGate;
    use crate::catalogue_health::{FolderState, storage_findings};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("games");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.zip"), b"game").unwrap();
    let mut db = Database::open_or_create(temp.path().join("db")).unwrap();
    let config = config(vec![root.clone()], temp.path());
    scan_and_persist(&mut db, &config, "initial").unwrap();
    let states = |db: &Database| -> Vec<(PathBuf, FolderState)> {
        storage_findings(db, &PathGate::new())
            .unwrap()
            .into_iter()
            .map(|finding| (finding.folder, finding.state))
            .collect()
    };
    assert!(states(&db).is_empty());
    let away = temp.path().join("away");
    fs::rename(&root, &away).unwrap();
    // The disk is there and the folder is not: that is no disconnected drive.
    assert_eq!(states(&db), [(root.clone(), FolderState::FolderGone)]);
    fs::create_dir(&root).unwrap();
    assert_eq!(states(&db), [(root.clone(), FolderState::FolderEmpty)]);
    // The same empty or absent folder, when the recorded drive is another one.
    let recorded: String = db
        .connection
        .query_row(
            "SELECT root_identity_json FROM source_scan_bindings",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let bind = |db: &Database, json: &str| {
        db.connection
            .execute(
                "UPDATE source_scan_bindings SET root_identity_json=?1",
                [json],
            )
            .unwrap();
    };
    let mut elsewhere: SourceRootBinding = serde_json::from_str(&recorded).unwrap();
    elsewhere.filesystem_type ^= 0x55;
    bind(&db, &serde_json::to_string(&elsewhere).unwrap());
    assert_eq!(states(&db), [(root.clone(), FolderState::Away)]);
    fs::remove_dir(&root).unwrap();
    assert_eq!(states(&db), [(root.clone(), FolderState::Away)]);
    fs::create_dir(&root).unwrap();
    bind(&db, &recorded);
    // Other storage with files in it is there, but not the recorded one.
    fs::write(root.join("other.zip"), b"other").unwrap();
    assert_eq!(states(&db), [(root.clone(), FolderState::NotConfirmed)]);
    fs::remove_dir_all(&root).unwrap();
    fs::rename(&away, &root).unwrap();
    assert!(states(&db).is_empty());
    // The recorded storage may be empty: its missing marks stand.
    fs::rename(root.join("a.zip"), temp.path().join("a.zip")).unwrap();
    assert_eq!(states(&db), [(root.clone(), FolderState::FolderEmpty)]);
    // Never bound: with files in it unconfirmed, empty or absent uncertain.
    db.connection
        .execute("DELETE FROM source_scan_bindings", [])
        .unwrap();
    assert_eq!(states(&db), [(root.clone(), FolderState::Uncertain)]);
    fs::remove_dir(&root).unwrap();
    assert_eq!(states(&db), [(root.clone(), FolderState::Uncertain)]);
    fs::create_dir(&root).unwrap();
    fs::rename(temp.path().join("a.zip"), root.join("a.zip")).unwrap();
    assert_eq!(states(&db), [(root.clone(), FolderState::NotConfirmed)]);
    // Storage that hangs is given up and said so; the load goes on.
    let table = format!(
        "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {} rw - nfs4 server:/x rw\n",
        root.display()
    );
    let gate = PathGate::with(
        crate::repair::duplicate_storage::StorageMap::from_mountinfo(&table),
        std::time::Duration::from_millis(50),
        std::time::Duration::from_secs(5),
    );
    let (release, held) = std::sync::mpsc::channel::<()>();
    assert_eq!(gate.ask(&root, move || held.recv().is_ok()), None);
    assert_eq!(
        storage_findings(&db, &gate).unwrap()[0].state,
        FolderState::NotResponding
    );
    drop(release);
    // A source taken out of the library is not looked at.
    db.connection
        .execute("UPDATE source_folders SET removed_from_config_at='now'", [])
        .unwrap();
    assert!(states(&db).is_empty());
}

#[test]
fn a_filesystem_is_called_another_one_only_when_that_can_be_told() {
    let on = |kind: i64, id: u8, device: u64| SourceRootBinding {
        device,
        inode: 2,
        filesystem_type: kind,
        filesystem_id: vec![id; 8],
    };
    let (ext, exfat, fuse) = (0xef53, 0x2011_bab0, 0x6573_5546);
    let same = |a: SourceRootBinding, b: SourceRootBinding| a.same_filesystem(&b);
    assert_eq!(same(on(ext, 1, 1), on(ext, 1, 9)), Some(true));
    assert_eq!(same(on(ext, 1, 1), on(ext, 2, 1)), Some(false));
    assert_eq!(same(on(exfat, 1, 1), on(ext, 1, 1)), Some(false));
    // exFAT is numbered by its device, which a restart may change.
    assert_eq!(same(on(exfat, 1, 1), on(exfat, 2, 2)), None);
    assert_eq!(same(on(fuse, 0, 1), on(fuse, 0, 2)), None);
}

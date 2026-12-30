use super::*;
use std::io::Write;

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    config: PathBuf,
    database: PathBuf,
}

impl Fixture {
    /// Game folders (named from the fixture's root) and whether each is on.
    fn new(folders: &[(&str, bool)]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let (config, database) = (root.join("config.toml"), root.join("library.sqlite3"));
        fs::create_dir(root.join("mount")).unwrap();
        fs::write(
            &config,
            format!(
                "source_folders = []\nmount_root = \"{}\"\nratarmount_bin = \"ratarmount\"\n",
                root.join("mount").display()
            ),
        )
        .unwrap();
        for (folder, on) in folders {
            let folder = root.join(folder);
            fs::create_dir_all(&folder).unwrap();
            crate::add_source_folder_at(&config, &database, &folder).unwrap();
            if !on {
                crate::set_source_folder_enabled_at(&config, &database, &folder, false).unwrap();
            }
        }
        Self {
            _temp: temp,
            root,
            config,
            database,
        }
    }

    /// A new folder holding one game ZIP.
    fn copy(&self, folder: &str) -> PathBuf {
        let folder = self.root.join(folder);
        fs::create_dir_all(&folder).unwrap();
        let mut zip = zip::ZipWriter::new(fs::File::create(folder.join("Game.zip")).unwrap());
        zip.start_file("game.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"game").unwrap();
        zip.finish().unwrap();
        folder
    }

    fn list(&self, folder: &Path) -> Result<usize> {
        list_new_folder_at(&self.config, &self.database, folder)
    }

    fn scan(&self, folder: &str) {
        crate::scan_source_folder_at(
            &self.config,
            &self.database,
            &self.root.join(folder),
            "test",
        )
        .unwrap();
    }

    fn rows(&self) -> Vec<PersistedArchive> {
        Database::open_read_only(&self.database)
            .unwrap()
            .load_archives()
            .unwrap()
    }
}

#[test]
fn the_innermost_game_folder_decides_whether_a_new_folder_is_listed() {
    // The inner folder is off: its games are not searched, so nor is the copy.
    let off = Fixture::new(&[("games", true), ("games/Saturn", false)]);
    assert!(off.list(&off.copy("games/Saturn/Copy")).is_err());
    assert!(off.rows().is_empty());
    // Beside it the outer folder, which is on, decides.
    assert_eq!(off.list(&off.copy("games/Other/Copy")).unwrap(), 1);

    // The inner folder is on: the copy is listed under it, once.
    let on = Fixture::new(&[("games", false), ("games/Saturn", true)]);
    let copy = on.copy("games/Saturn/Copy");
    assert_eq!(on.list(&copy).unwrap(), 1);
    let rows = on.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].relative_path, Path::new("Copy/Game.zip"));
    on.scan("games/Saturn");
    assert_eq!(on.rows().len(), 1);
    assert_eq!(on.rows()[0].id, rows[0].id);
    assert!(on.list(&on.copy("games/Other/Copy")).is_err());
}

#[test]
fn another_drive_at_the_game_folder_is_refused() {
    let f = Fixture::new(&[("games", true)]);
    f.copy("games/Old");
    f.scan("games");
    let before = f.rows();
    assert_eq!(before.len(), 1);
    // Another folder now answers at the same path, as after a drive swap.
    fs::rename(f.root.join("games"), f.root.join("first drive")).unwrap();
    let copy = f.copy("games/Copy");
    assert!(f.list(&copy).is_err());
    assert_eq!(f.rows(), before);
}

#[test]
fn a_locked_library_is_left_as_it_was() {
    let f = Fixture::new(&[("games", true)]);
    let copy = f.copy("games/Copy");
    let other = rusqlite::Connection::open(&f.database).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(f.list(&copy).is_err());
    other.execute_batch("ROLLBACK").unwrap();
    assert!(f.rows().is_empty());
    assert_eq!(f.list(&copy).unwrap(), 1, "it works once the lock is gone");
}

#[test]
fn a_folder_that_is_listed_already_keeps_its_row() {
    let f = Fixture::new(&[("games", true)]);
    let copy = f.copy("games/Copy");
    f.copy("games/Other");
    f.scan("games");
    let before: Vec<_> = f.rows().into_iter().map(|row| row.id).collect();
    assert_eq!(before.len(), 2);
    assert_eq!(f.list(&copy).unwrap(), 1);
    // Also a row that went missing (Undo, then put back).
    fs::rename(&copy, f.root.join("kept")).unwrap();
    f.scan("games");
    assert_eq!(
        f.rows()
            .iter()
            .filter(|row| row.last_verified_missing_at.is_some())
            .count(),
        1
    );
    fs::rename(f.root.join("kept"), &copy).unwrap();
    assert_eq!(f.list(&copy).unwrap(), 1);
    let rows = f.rows();
    assert!(
        rows.iter()
            .all(|row| row.last_verified_missing_at.is_none())
    );
    assert_eq!(
        rows.into_iter().map(|row| row.id).collect::<Vec<_>>(),
        before
    );
}

/// How many entries are listed, and how many are marked missing.
fn counts(f: &Fixture) -> (usize, usize) {
    let rows = f.rows();
    let missing = rows
        .iter()
        .filter(|row| row.last_verified_missing_at.is_some())
        .count();
    (rows.len() - missing, missing)
}

fn unlist(f: &Fixture, folder: &Path) -> Result<usize> {
    unlist_removed_folder_at(&f.config, &f.database, folder)
}

#[test]
fn a_folder_taken_out_leaves_the_library_alone_and_at_once() {
    let f = Fixture::new(&[("games", true)]);
    f.copy("games/Copy 2");
    let lost = f.copy("games/Lost");
    f.scan("games");
    // Listed after that search, as a new copy is.
    let copy = f.copy("games/Copy");
    f.list(&copy).unwrap();
    assert_eq!(counts(&f), (3, 0));
    assert!(unlist(&f, &copy).is_err(), "it is still there");
    assert_eq!(counts(&f), (3, 0));

    // Another game that went by itself is not this Undo's to judge.
    fs::rename(&lost, f.root.join("lost")).unwrap();
    fs::rename(&copy, f.root.join("kept")).unwrap();
    assert_eq!(unlist(&f, &copy).unwrap(), 1);
    assert_eq!(counts(&f), (2, 1));
    let gone = f
        .rows()
        .into_iter()
        .find(|row| row.last_verified_missing_at.is_some())
        .unwrap();
    assert!(gone.absolute_path.starts_with(&copy));
    assert_eq!(unlist(&f, &copy).unwrap(), 0, "nothing is left to do");
}

#[test]
fn without_a_complete_search_or_on_another_drive_nothing_is_marked_missing() {
    // Listed, but the game folder was never searched.
    let f = Fixture::new(&[("games", true)]);
    let (games, kept) = (f.root.join("games"), f.root.join("kept"));
    let copy = f.copy("games/Copy");
    f.list(&copy).unwrap();
    fs::rename(&copy, &kept).unwrap();
    assert!(unlist(&f, &copy).is_err());
    assert_eq!(counts(&f), (1, 0));
    fs::rename(&kept, &copy).unwrap();
    f.copy("games/Other");
    f.scan("games");
    assert_eq!(counts(&f), (2, 0));

    // Switched off: its games stay listed.
    fs::rename(&copy, &kept).unwrap();
    let switch = |on| {
        crate::set_source_folder_enabled_at(&f.config, &f.database, &games, on).unwrap();
    };
    switch(false);
    assert!(unlist(&f, &copy).is_err());
    assert_eq!(counts(&f), (2, 0));
    // On again, the folder is searched at once: that search has already taken
    // the copy off, and nothing is left to do here.
    switch(true);
    assert_eq!(counts(&f), (1, 1));
    assert_eq!(unlist(&f, &copy).unwrap(), 0);
    assert_eq!(counts(&f), (1, 1));
    fs::rename(&kept, &copy).unwrap();
    f.scan("games");
    assert_eq!(counts(&f), (2, 0));

    // The drive is away, or another one answers at the same place.
    fs::rename(&games, f.root.join("first drive")).unwrap();
    assert!(unlist(&f, &copy).is_err());
    fs::create_dir(&games).unwrap();
    assert!(unlist(&f, &copy).is_err());
    assert_eq!(counts(&f), (2, 0));
}

/// A search that could not read everything is no proof, however recent.
#[test]
fn after_a_search_that_could_not_read_a_folder_nothing_is_marked_missing() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new(&[("games", true)]);
    let copy = f.copy("games/Copy");
    let locked = f.copy("games/Locked");
    f.scan("games");
    assert_eq!(counts(&f), (2, 0));
    let games = f.root.join("games");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&locked).is_ok() {
        eprintln!("NOT TESTED: these rights ignore folder permissions");
        return;
    }
    let _ = crate::scan_source_folder_at(&f.config, &f.database, &games, "test");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(&copy, f.root.join("kept")).unwrap();
    assert!(unlist(&f, &copy).is_err());
    assert_eq!(counts(&f), (2, 0));
    // The next complete search takes it off, as the page says.
    f.scan("games");
    assert_eq!(counts(&f), (1, 1));
}

/// A finished file is not a fresh one.
fn an_hour_old(path: &Path) {
    let then = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(then)
        .unwrap();
}

impl Fixture {
    /// A game ZIP that has been there for a while.
    fn finished(&self, folder: &str) -> PathBuf {
        let game = self.copy(folder).join("Game.zip");
        an_hour_old(&game);
        game
    }

    fn arrive(&self, paths: &[&Path], busy: &[&Path]) -> Arrived {
        let owned = |paths: &[&Path]| paths.iter().map(|p| p.to_path_buf()).collect::<Vec<_>>();
        list_arrivals_at(&self.config, &self.database, &owned(paths), &owned(busy)).unwrap()
    }
}

#[test]
fn a_finished_download_is_listed_once_and_its_system_folder_only() {
    let f = Fixture::new(&[("games", true)]);
    f.finished("games/snes/Old");
    f.scan("games");
    let before = f.rows();
    let game = f.finished("games/ps3/New");
    let elsewhere = f.finished("games/gba/Not looked at");
    let found = f.arrive(&[&game], &[]);
    assert_eq!(found.added, vec![game.clone()], "{found:?}");
    assert!(found.updated.is_empty() && found.refused.is_empty());
    let rows = f.rows();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.absolute_path != elsewhere));
    let kept = rows.iter().find(|row| row.id == before[0].id).unwrap();
    assert_eq!(kept, &before[0], "the other systems are left as they were");
    // The same news again, and the ordinary search after it, add nothing.
    assert_eq!(f.arrive(&[&game], &[]), Arrived::default());
    let listed = rows.iter().find(|row| row.absolute_path == game).unwrap();
    f.scan("games");
    let after = f.rows();
    assert_eq!(after.len(), 3, "the search also finds the third folder");
    assert!(after.iter().any(|row| row.id == listed.id));
}

#[test]
fn an_unfinished_download_waits_and_costs_the_finished_one_nothing() {
    let f = Fixture::new(&[("games", true)]);
    let done = f.finished("games/ps3/Done");
    let fresh = f.copy("games/ps3/Fresh").join("Game.zip");
    let busy = f.finished("games/ps3/Busy");
    // A package that says it is longer than it is.
    let short = f.root.join("games/ps3/Short.pkg");
    let mut package = vec![0_u8; 9000];
    package[..4].copy_from_slice(b"\x7fPKG");
    package[0x18..0x20].copy_from_slice(&20_000_u64.to_be_bytes());
    fs::write(&short, &package).unwrap();
    an_hour_old(&short);
    let found = f.arrive(&[&done, &short], &[&busy]);
    assert_eq!(found.added, vec![done]);
    assert_eq!(found.fresh, vec![busy, fresh]);
    assert_eq!(found.unfinished, vec![short.clone()]);
    assert_eq!(f.rows().len(), 1);
    package.resize(20_000, 0);
    fs::write(&short, &package).unwrap();
    an_hour_old(&short);
    let found = f.arrive(&[&short], &[]);
    assert!(found.added.contains(&short), "{found:?}");
}

#[test]
fn a_game_moved_while_watched_is_not_left_listed_twice() {
    let f = Fixture::new(&[("games", true)]);
    let game = f.finished("games/ps3/Here");
    let other = f.finished("games/ps3/Other");
    f.scan("games");
    let there = f.root.join("games/ps3/Moved.zip");
    fs::rename(&game, &there).unwrap();
    let found = f.arrive(&[&game, &there], &[]);
    assert_eq!((found.added, found.gone), (vec![there.clone()], 1));
    let present: std::collections::BTreeSet<_> = f
        .rows()
        .into_iter()
        .filter(|row| row.last_verified_missing_at.is_none())
        .map(|row| row.absolute_path)
        .collect();
    assert_eq!(present, [there.clone(), other].into());
    // Moved back: the entry it had is used again.
    fs::rename(&there, &game).unwrap();
    let found = f.arrive(&[&game, &there], &[]);
    assert_eq!((found.updated, found.gone), (vec![game], 1));
    assert_eq!(f.rows().len(), 3);
}

#[test]
fn a_game_that_arrives_below_a_linked_system_folder_is_listed_at_the_link() {
    let f = Fixture::new(&[("games", true)]);
    let real = f.finished("drive/packages");
    std::os::unix::fs::symlink(f.root.join("drive"), f.root.join("games/ps3")).unwrap();
    let row = f.root.join("games/ps3/packages/Game.zip");
    let found = f.arrive(&[&row], &[]);
    assert_eq!(found.added, vec![row.clone()], "{found:?}");
    let rows = f.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].absolute_path, row);
    assert_ne!(rows[0].absolute_path, real);
    f.scan("games");
    assert_eq!(f.rows().len(), 1);
}

#[test]
fn a_game_folder_that_is_switched_off_or_on_another_drive_lists_nothing() {
    let off = Fixture::new(&[("games", false)]);
    let game = off.finished("games/ps3/New");
    assert_eq!(off.arrive(&[&game], &[]), Arrived::default());
    assert!(off.rows().is_empty());

    let f = Fixture::new(&[("games", true)]);
    f.finished("games/ps3/Old");
    f.scan("games");
    let before = f.rows();
    fs::rename(f.root.join("games"), f.root.join("first drive")).unwrap();
    let game = f.finished("games/ps3/New");
    let found = f.arrive(&[&game], &[]);
    assert!(
        found.added.is_empty() && found.refused.len() == 1,
        "{found:?}"
    );
    assert_eq!(f.rows(), before);
}

#[test]
fn completed_downloads_arriving_while_closed_are_detected_on_startup() {
    use crate::folder_watch::FolderWatch;
    use std::time::{Duration, Instant};

    let f = Fixture::new(&[("games", true)]);
    let existing = f.finished("games/snes/Existing");
    f.scan("games");
    let before = f.rows();
    assert_eq!(before.len(), 1);
    let existing_id = before[0].id;
    let existing_bytes = fs::read(&existing).unwrap();

    // Simulate EmuWiz being closed: new files arrive on disk while no watcher runs.
    let completed = f.finished("games/ps3/Completed");
    let linked_drive = f.root.join("linked_drive");
    fs::create_dir_all(linked_drive.join("packages")).unwrap();
    std::os::unix::fs::symlink(&linked_drive, f.root.join("games/psp")).unwrap();
    let linked_real = f.finished("linked_drive/packages");
    let linked_row = f.root.join("games/psp/packages/Game.zip");

    // Incomplete downloads that must be excluded:
    // 1. Temporary downloader suffix (non-empty)
    let part = f.root.join("games/ps3/Half.zip.part");
    fs::write(&part, b"still downloading").unwrap();
    an_hour_old(&part);
    // 2. Non-empty truncated ZIP (missing central directory)
    let valid_zip = fs::read(&completed).unwrap();
    let truncated_zip = f.root.join("games/ps3/Truncated.zip");
    fs::write(&truncated_zip, &valid_zip[..valid_zip.len() / 2]).unwrap();
    an_hour_old(&truncated_zip);
    // 3. Non-empty truncated PKG (shorter than header declares)
    let short_pkg = f.root.join("games/ps3/Short.pkg");
    let mut pkg = vec![0_u8; 9_000];
    pkg[..4].copy_from_slice(b"\x7fPKG");
    pkg[0x18..0x20].copy_from_slice(&20_000_u64.to_be_bytes());
    fs::write(&short_pkg, &pkg).unwrap();
    an_hour_old(&short_pkg);
    // 4. Freshly modified / still growing non-empty ZIP
    let growing = f.copy("games/ps3/Growing").join("Game.zip");

    // Restart: FolderWatch starts and yields startup catch-up targets.
    let games_root = f.root.join("games");
    let watch = FolderWatch::start(
        {
            let games_root = games_root.clone();
            move || vec![games_root]
        },
        || {},
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    while !watch.report().started && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(watch.report().started);

    let (ready, busy) = watch.take_ready().expect("startup catch-up targets ready");
    let found = list_arrivals_at(&f.config, &f.database, &ready, &busy).unwrap();

    // Only completed downloads are added; incomplete and growing files are excluded.
    let added: std::collections::BTreeSet<_> = found.added.iter().cloned().collect();
    assert_eq!(
        added,
        std::collections::BTreeSet::from([completed.clone(), linked_row.clone()]),
        "{found:?}"
    );
    assert!(found.updated.is_empty(), "{found:?}");
    assert!(found.fresh.contains(&growing), "{found:?}");
    assert!(found.unfinished.contains(&truncated_zip), "{found:?}");
    assert!(found.unfinished.contains(&short_pkg), "{found:?}");

    // Existing game keeps its row ID; no duplicate records; files untouched on disk.
    let rows = f.rows();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows.iter()
            .find(|row| row.absolute_path == existing)
            .unwrap(),
        &before[0]
    );
    assert_eq!(
        rows.iter()
            .find(|row| row.absolute_path == existing)
            .unwrap()
            .id,
        existing_id
    );
    assert_eq!(fs::read(&existing).unwrap(), existing_bytes);
    assert!(completed.exists() && linked_real.exists() && part.exists());

    // A second restart with no new completed downloads adds nothing (no duplicates).
    drop(watch);
    let watch2 = FolderWatch::start(move || vec![games_root], || {}).unwrap();
    let until2 = Instant::now() + Duration::from_secs(30);
    while !watch2.report().started && Instant::now() < until2 {
        std::thread::sleep(Duration::from_millis(20));
    }
    let (ready2, busy2) = watch2.take_ready().expect("second startup ready");
    let found2 = list_arrivals_at(&f.config, &f.database, &ready2, &busy2).unwrap();
    assert!(
        found2.added.is_empty() && found2.updated.is_empty(),
        "{found2:?}"
    );
    assert_eq!(f.rows().len(), 3);
}

#[test]
fn a_later_start_lists_only_what_changed_since() {
    use crate::folder_watch::{FolderWatch, WatchMemory};
    use std::time::{Duration, Instant};

    let f = Fixture::new(&[("games", true)]);
    f.finished("games/snes/Old");
    f.finished("games/gba/Old");
    f.scan("games");
    let start = || {
        let games = f.root.join("games");
        let memory = WatchMemory::beside(&f.database);
        let watch =
            FolderWatch::start_remembering(move || vec![games], Some(memory), || {}).unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        while !watch.report().started && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        watch
    };
    // The first start finishes a look; whatever it had to list, it has.
    let watch = start();
    if let Some((paths, busy)) = watch.take_ready() {
        let unchanged = watch.unchanged_at_start().unwrap();
        let found =
            list_arrivals_at_start(&f.config, &f.database, &paths, &busy, &unchanged).unwrap();
        assert!(found.added.is_empty(), "{found:?}");
        watch.listed(&found);
    }
    let record = f.root.join("watched-folders-v1.json");
    let until = Instant::now() + Duration::from_secs(30);
    while !record.exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(watch);

    let new = f.finished("games/snes/New");
    let watch = start();
    let (paths, busy) = watch.take_ready().expect("a game arrived");
    assert_eq!(
        paths,
        [f.root.join("games/snes"), f.root.join("games/snes/New")]
    );
    let unchanged = watch.unchanged_at_start().unwrap();
    assert_eq!(unchanged, [f.root.join("games/snes/Old")]);
    let found = list_arrivals_at_start(&f.config, &f.database, &paths, &busy, &unchanged).unwrap();
    assert_eq!(found.added, [new]);
    assert!(found.updated.is_empty() && found.gone == 0, "{found:?}");
    assert_eq!(
        counts(&f),
        (3, 0),
        "the games not looked at stay as they are"
    );
}

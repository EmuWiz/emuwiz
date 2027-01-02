//! Titles read from inside a file: saved by a scan, kept apart from
//! verification, and never shown for another file. Disposable libraries only.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use super::{Config, Database, scan_and_persist};
use crate::ingestion::InsideTitleSource;
use crate::ingestion::whdload_hdf_fixture::{
    flat_hdf_without_slave, flat_whdload_hdf, named_whdload_slave,
};

fn config(source: &Path, root: &Path) -> Config {
    Config {
        configured_source_roots: Some(vec![source.to_path_buf()]),
        source_folders: vec![source.to_path_buf()],
        mount_root: root.join("mount"),
        ratarmount_bin: "ratarmount".to_string(),
        master_rom_root: None,
    }
}

/// Everything the library's own schema holds, as text.
fn library_schema(database: &Database) -> Vec<String> {
    let mut statement = database
        .connection
        .prepare(
            "SELECT type || ' ' || name || ' ' || COALESCE(sql, '') FROM sqlite_schema ORDER BY 1",
        )
        .unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn id_of(database: &Database, path: &Path) -> (i64, Option<i64>, Option<i64>) {
    use std::os::unix::ffi::OsStrExt;
    database
        .connection
        .query_row(
            "SELECT id, size_bytes, modified_time_unix_seconds FROM archives \
             WHERE absolute_path_cached = ?1",
            [path.as_os_str().as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

/// The owner's case: a WHDLoad hard-disk image no catalogue lists. After a
/// scan the library knows its title, publisher line and install version from
/// inside, with where that came from; the game is not verified by it; the
/// library's schema number is unchanged (an older EmuWiz still opens it).
#[test]
fn a_scan_saves_the_title_a_whdload_hard_disk_image_gives_and_verifies_nothing() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("games");
    let amiga = source.join("amiga");
    fs::create_dir_all(&amiga).unwrap();
    let image: PathBuf = amiga.join("NineteenFortyThree_v1.2_CD32.hdf");
    fs::write(
        &image,
        flat_whdload_hdf(&named_whdload_slave(
            "Nineteen Forty Three",
            "1987 Somebody",
            "Install done by Nobody\nVersion 1.2 (20.08.2006)",
        )),
    )
    .unwrap();
    let mut database = Database::open_or_create(root.path().join("library.sqlite3")).unwrap();
    let library = root.path().join("library.sqlite3");
    let beside = super::inside_titles_path(&library);
    // A library nothing was read for has no such file, and reads as no titles.
    assert!(!beside.exists());
    assert!(database.all_inside_titles().unwrap().is_empty());
    assert!(database.inside_title(1).unwrap().is_none());
    let schema_before = library_schema(&database);

    scan_and_persist(&mut database, &config(&source, root.path()), "test").unwrap();

    let (id, size, modified) = id_of(&database, &image);
    let saved = database
        .inside_title(id)
        .unwrap()
        .expect("the scan saved the title read from inside the image");
    assert_eq!(saved.inside.title, "Nineteen Forty Three");
    assert_eq!(saved.inside.publisher.as_deref(), Some("1987 Somebody"));
    assert_eq!(
        saved.inside.install_version.as_deref(),
        Some("Version 1.2 (20.08.2006)")
    );
    assert_eq!(saved.inside.source, InsideTitleSource::WhdloadSlave);
    assert!(saved.inside.cd32, "the file name says CD32");
    assert!(saved.stands_for(size, modified));
    assert_eq!(database.all_inside_titles().unwrap(), vec![saved.clone()]);
    // Not a catalogue match: nothing verified was written for the game.
    let verified: i64 = database
        .connection
        .query_row(
            "SELECT COUNT(*) FROM library_dat_identities WHERE archive_id = ?1",
            [id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(verified, 0);
    // The library itself is exactly as its migrations made it (an older
    // EmuWiz opens it and adds found games as before): the titles are in
    // the file beside it.
    assert_eq!(library_schema(&database), schema_before);
    assert!(beside.exists());

    // Another EmuWiz version renames the game: same number, same file. The
    // title follows it.
    database
        .connection
        .execute(
            "UPDATE archives SET absolute_path_cached = CAST('/elsewhere/Other.hdf' AS BLOB) \
             WHERE id = ?1",
            [id],
        )
        .unwrap();
    assert_eq!(
        database
            .inside_title(id)
            .unwrap()
            .map(|saved| saved.inside.title),
        Some("Nineteen Forty Three".to_string())
    );
    // The number now means a file of another size (a changed file, or a
    // library restored from a backup): no title is given for it.
    assert!(!saved.stands_for(size.map(|size| size + 512), modified));
    database
        .connection
        .execute(
            "UPDATE archives SET size_bytes = size_bytes + 512 WHERE id = ?1",
            [id],
        )
        .unwrap();
    assert!(database.inside_title(id).unwrap().is_none());
    assert!(database.all_inside_titles().unwrap().is_empty());
}

/// A game renamed outside EmuWiz gets a new row at the next scan. That scan
/// reads the file again under its new name, so the title is there at once.
#[test]
fn a_scan_gives_the_title_back_to_an_image_renamed_outside_emuwiz() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("games");
    let amiga = source.join("amiga");
    fs::create_dir_all(&amiga).unwrap();
    let (old, new) = (amiga.join("Old_v1.0.hdf"), amiga.join("New_v1.0.hdf"));
    let slave = named_whdload_slave("Once Only", "1990 Nobody", "Version 1.0");
    fs::write(&old, flat_whdload_hdf(&slave)).unwrap();
    let mut database = Database::open_or_create(root.path().join("library.sqlite3")).unwrap();
    let config = config(&source, root.path());
    scan_and_persist(&mut database, &config, "test").unwrap();
    fs::rename(&old, &new).unwrap();
    scan_and_persist(&mut database, &config, "test").unwrap();

    let (id, _, _) = id_of(&database, &new);
    let saved = database.inside_title(id).unwrap().expect("read again");
    assert_eq!(saved.inside.title, "Once Only");
    assert_eq!(saved.path, new);
}

/// A library with made-up images in one folder, scanned once.
struct Scanned {
    root: tempfile::TempDir,
    source: PathBuf,
    database: Database,
}

impl Scanned {
    fn with(images: &[(&str, Vec<u8>)]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("games");
        fs::create_dir_all(source.join("amiga")).unwrap();
        for (name, bytes) in images {
            fs::write(source.join("amiga").join(name), bytes).unwrap();
        }
        let library = root.path().join("library.sqlite3");
        let mut found = Self {
            database: Database::open_or_create(library).unwrap(),
            root,
            source,
        };
        found.scan();
        found
    }

    fn scan(&mut self) {
        let config = config(&self.source, self.root.path());
        scan_and_persist(&mut self.database, &config, "test").unwrap();
    }

    fn library(&self) -> PathBuf {
        self.root.path().join("library.sqlite3")
    }

    fn image(&self, name: &str) -> PathBuf {
        self.source.join("amiga").join(name)
    }

    fn titles(&self) -> Vec<String> {
        let all = self.database.all_inside_titles().unwrap();
        let mut titles: Vec<_> = all.into_iter().map(|saved| saved.inside.title).collect();
        titles.sort();
        titles
    }

    /// Nothing is known yet, as before the first look.
    fn forget(&self) {
        fs::remove_file(super::inside_titles_path(&self.library())).unwrap();
    }

    fn read(&self, pause: &dyn Fn() -> bool) -> super::InsideTitlesRun {
        super::read_inside_titles(
            &self.library(),
            &AtomicBool::new(false),
            pause,
            Duration::from_secs(600),
            &mut |_, _| {},
        )
        .unwrap()
    }
}

fn named(title: &str) -> Vec<u8> {
    flat_whdload_hdf(&named_whdload_slave(title, "1990 Nobody", "Version 1.0"))
}

/// Changes a file's bytes and leaves its size and time as they were.
fn replace_unseen(path: &Path, bytes: &[u8]) {
    let modified = fs::metadata(path).unwrap().modified().unwrap();
    fs::write(path, bytes).unwrap();
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(modified).unwrap();
}

/// The owner's folder: hard-disk images beside `.lha` installs. A folder that
/// holds a `.lha` counts as one game's folder, so no image in it was looked
/// into.
#[test]
fn images_beside_lha_files_are_read_too() {
    let scanned = Scanned::with(&[
        ("First_v1.0.hdf", named("First")),
        ("Second_v1.0.HDF", named("Second")),
        ("Third_v1.0.lha", b"not read here".to_vec()),
    ]);
    assert_eq!(scanned.titles(), ["First", "Second"]);
}

/// An `.lha` install no catalogue names gives its title; one that a catalogue
/// has verified is not opened for it.
#[test]
fn only_lha_installs_without_a_catalogue_match_are_read() {
    use crate::amiga_whdload_archive::tests::{provider, stored_lha};
    if provider().is_none() {
        // GitLab's test job installs it: there, not running is a failure.
        assert!(
            std::env::var_os("GITLAB_CI").is_none(),
            "no 7-Zip reads .lha here"
        );
        eprintln!("NOT RUN: no 7-Zip reads .lha here");
        return;
    }
    let lha = |title: &str| {
        stored_lha(&[(
            "Game/Game.Slave",
            &named_whdload_slave(title, "1990 Nobody", "Version 1.0"),
        )])
    };
    let scanned = Scanned::with(&[
        ("Listed_v1.0.lha", lha("Listed")),
        ("Unlisted_v1.0.lha", lha("Unlisted")),
    ]);
    assert_eq!(scanned.titles(), ["Listed", "Unlisted"]);
    let (id, _, _) = id_of(&scanned.database, &scanned.image("Listed_v1.0.lha"));
    scanned
        .database
        .connection
        .execute(
            "INSERT INTO library_dat_identities (archive_id, dat_source_id, verification_state, \
             completeness, audited_at, facts_json, created_at, updated_at) \
             VALUES (?1, 'x', 'verified_single_match', 'complete', 't', x'7b7d', 't', 't')",
            [id],
        )
        .unwrap();
    scanned.forget();
    assert_eq!(scanned.read(&|| false).titles, 1);
    assert_eq!(scanned.titles(), ["Unlisted"]);
}

/// A saved title answers while the file is unchanged: the image is not opened
/// again. Changed since, it is read again and never keeps the old title.
#[test]
fn a_saved_title_is_used_until_the_file_changes() {
    let mut scanned = Scanned::with(&[("Game.hdf", named("Once Only"))]);
    let image = scanned.image("Game.hdf");
    replace_unseen(&image, &named("Not Seen!"));
    scanned.scan();
    assert_eq!(scanned.read(&|| false), super::InsideTitlesRun::default());
    assert_eq!(scanned.titles(), ["Once Only"]);

    let later = fs::metadata(&image).unwrap().modified().unwrap() + Duration::from_secs(60);
    let file = fs::File::options().write(true).open(&image).unwrap();
    file.set_modified(later).unwrap();
    // The library still has the old time: no answer either way.
    assert!(scanned.read(&|| false).titles == 0);
    scanned.scan();
    assert_eq!(scanned.titles(), ["Not Seen!"]);
}

/// "No title inside" is kept and not read again; a read that failed is no
/// answer, is not shown as one, and is made again.
#[test]
fn a_failed_read_is_kept_apart_from_no_title_and_made_again() {
    let mut damaged = named("Readable Again");
    damaged[10 * 512 + 100] ^= 0xff;
    let scanned = Scanned::with(&[
        ("Damaged.hdf", damaged),
        ("Nothing.hdf", flat_hdf_without_slave()),
    ]);
    let (damaged, _, _) = id_of(&scanned.database, &scanned.image("Damaged.hdf"));
    let (nothing, _, _) = id_of(&scanned.database, &scanned.image("Nothing.hdf"));
    assert!(scanned.titles().is_empty());
    let without = scanned.database.without_inside_title().unwrap();
    assert!(without.contains_key(&nothing), "{without:?}");
    assert!(!without.contains_key(&damaged), "{without:?}");

    let run = scanned.read(&|| false);
    assert_eq!((run.unreadable, run.without_title), (1, 0), "{run:?}");
    replace_unseen(&scanned.image("Damaged.hdf"), &named("Readable Again"));
    let run = scanned.read(&|| false);
    assert_eq!((run.titles, run.unreadable, run.left), (1, 0, 0));
    assert_eq!(scanned.titles(), ["Readable Again"]);
}

/// A run that is told to give way keeps what it has; the next one reads only
/// the rest, and the files never looked at come before a failed one.
#[test]
fn a_stopped_run_is_carried_on_by_the_next() {
    let names = ["A.hdf", "B.hdf", "C.hdf"];
    let scanned = Scanned::with(&names.map(|name| (name, named("Good"))));
    scanned.forget();
    // The one the library lists first cannot be read.
    let first = names
        .map(|name| scanned.image(name))
        .into_iter()
        .min_by_key(|path| id_of(&scanned.database, path).0)
        .unwrap();
    let mut damaged = named("Good");
    damaged[10 * 512 + 100] ^= 0xff;
    replace_unseen(&first, &damaged);
    let asked = std::cell::Cell::new(0);
    let after = |files: u32| {
        asked.set(0);
        let asked = &asked;
        move || {
            asked.set(asked.get() + 1);
            asked.get() > files
        }
    };
    let first = scanned.read(&after(2));
    assert_eq!((first.titles, first.unreadable, first.left), (1, 1, 1));
    let second = scanned.read(&after(1));
    assert_eq!((second.titles, second.unreadable, second.left), (1, 0, 1));
    assert_eq!(scanned.titles(), ["Good", "Good"]);
}

/// Files that are away, or on network or mounted storage, are passed over:
/// that is no answer about them.
#[test]
fn files_away_or_on_network_storage_are_passed_over() {
    let scanned = Scanned::with(&[("Away.hdf", named("Away")), ("Net.hdf", named("Net"))]);
    scanned.forget();
    let away = scanned.image("Away.hdf");
    let aside = scanned.root.path().join("aside.hdf");
    fs::rename(&away, &aside).unwrap();
    let kinds = &crate::identity_source::hashing::FILESYSTEM_TYPE;
    for kind in [0xff53_4d42, 0x6573_5546] {
        kinds.with(|cell| cell.set(Some(kind)));
        let run = scanned.read(&|| false);
        kinds.with(|cell| cell.set(None));
        assert_eq!(
            run,
            super::InsideTitlesRun {
                left: 2,
                ..Default::default()
            }
        );
    }
    assert!(!super::inside_titles_path(&scanned.library()).exists());
    fs::rename(&aside, &away).unwrap();
    assert_eq!(scanned.read(&|| false).titles, 2);
}

/// What a rename preview proposes is the same with a title read from inside
/// and without one: no file name, no readiness and no candidate comes of it,
/// and the preview reads no more of a game file than without it.
#[test]
fn a_title_read_from_inside_changes_nothing_a_rename_preview_proposes() {
    use crate::dat::rom_organisation::name_sources::{NameSource, RuleGame, preview_by_rule};
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("games");
    fs::create_dir_all(source.join("amiga")).unwrap();
    let image = source.join("amiga/MadeUpGame_v1.0.hdf");
    fs::write(
        &image,
        flat_whdload_hdf(&named_whdload_slave("Made Up Game", "1990 Nobody", "1.0")),
    )
    .unwrap();
    let library = root.path().join("library.sqlite3");
    let mut database = Database::open_or_create(&library).unwrap();
    scan_and_persist(&mut database, &config(&source, root.path()), "test").unwrap();
    assert_eq!(database.all_inside_titles().unwrap().len(), 1);
    let games = [RuleGame {
        path: image,
        title: "MadeUpGame_v1.0".into(),
        platform: "Amiga".into(),
    }];
    let rules = [
        NameSource::Catalogue,
        NameSource::Cleanup,
        NameSource::Template("{title} {n}".into()),
    ];
    let preview = || {
        let reads = crate::dat::rename_apply::identity::full_reads();
        let all = rules.each_ref().map(|rule| {
            let rows = preview_by_rule(
                &database,
                &games,
                rule,
                &Default::default(),
                &Default::default(),
                1,
                &Default::default(),
                false,
            );
            let row = &rows[0];
            let to = (row.preview.as_ref())
                .map(|preview| preview.new_file_name.clone())
                .map_err(Clone::clone);
            (
                row.proposed.clone(),
                row.agreed.clone(),
                row.candidates.clone(),
                to,
            )
        });
        let reads = crate::dat::rename_apply::identity::full_reads() - reads;
        (all, reads)
    };
    let with = preview();
    let by_catalogue = &with.0[0];
    assert!(
        by_catalogue.3.is_err() && by_catalogue.1.is_none(),
        "{by_catalogue:?}"
    );
    fs::remove_file(super::inside_titles_path(&library)).unwrap();
    assert!(database.all_inside_titles().unwrap().is_empty());
    assert_eq!(preview(), with);
}

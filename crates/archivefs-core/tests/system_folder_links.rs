//! A system folder moved to another drive and replaced by a link, with
//! following folder links left switched off (the default: no saved setting in
//! this test process). The link directly in the game folder is followed, once,
//! and only the folder it leads to is read; a folder link found deeper is not
//! followed and is reported so the person can add its folder.
archivefs_core::install_test_environment!();

use archivefs_core::scan_links::{LinkOutcome, ScanLinkSettings};
use archivefs_core::{ArchiveScanner, Config, Database, scan_and_persist};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in [
            "source/sony",
            "fast/ps3/sub",
            "fast/deeper",
            "fast/unrelated",
            "mount",
        ] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        Self { _dir: dir, root }
    }

    fn p(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn file(&self, relative: &str, contents: &str) -> PathBuf {
        let path = self.p(relative);
        fs::write(&path, contents).unwrap();
        path
    }

    fn link(&self, relative: &str, target: impl AsRef<Path>) {
        symlink(target, self.p(relative)).unwrap();
    }

    fn config(&self) -> Config {
        let folders = vec![self.p("source")];
        Config {
            configured_source_roots: Some(folders.clone()),
            source_folders: folders,
            mount_root: self.p("mount"),
            ratarmount_bin: String::new(),
            master_rom_root: None,
        }
    }

    /// The owner's layout in miniature: a plain system folder, a system folder
    /// that is a link to another drive (and a second link to the same place),
    /// a folder link deeper in, and loose files on the other drive beside the
    /// linked folder.
    fn moved_system() -> Self {
        let f = Self::new();
        f.file("source/plain.zip", "plain");
        f.file("fast/ps3/One.zip", "one");
        f.file("fast/ps3/sub/Two.zip", "two");
        f.file("fast/deeper/Deep.zip", "deep");
        f.file("fast/unrelated/Loose.zip", "loose");
        f.file("fast/Beside.zip", "beside");
        f.link("source/ps3", f.p("fast/ps3"));
        f.link("source/playstation3", f.p("fast/ps3"));
        f.link("source/sony/deep", f.p("fast/deeper"));
        // A folder link directly in the game folder whose name names no
        // system: not a system folder, so reported, never followed.
        f.link("source/escape", f.p("fast/unrelated"));
        f
    }
}

fn rows(db: &Database) -> Vec<(PathBuf, bool)> {
    let mut rows: Vec<(PathBuf, bool)> = db
        .load_archives()
        .unwrap()
        .into_iter()
        .map(|a| (a.absolute_path, a.last_verified_missing_at.is_some()))
        .collect();
    rows.sort();
    rows
}

#[test]
fn a_system_folder_moved_to_another_drive_behind_a_link_is_scanned_once_and_nothing_else() {
    assert!(!ScanLinkSettings::load().follow_folder_links, "the default");
    let f = Fixture::moved_system();
    let config = f.config();
    let discovery = ArchiveScanner::new(&config)
        .scan_archives_with_summary()
        .unwrap();
    let mut listed: Vec<PathBuf> = discovery.archives.iter().map(|a| a.path.clone()).collect();
    listed.sort();
    // The linked system folder is read once (the second link to the same
    // place is one place), under one of its links; nothing beside it on the
    // other drive, and not the deeper link's folder.
    let under = |link: &str| {
        vec![
            f.p("source/plain.zip"),
            f.p(&format!("source/{link}/One.zip")),
            f.p(&format!("source/{link}/sub/Two.zip")),
        ]
    };
    assert!(
        listed == under("ps3") || listed == under("playstation3"),
        "{listed:?} {:?}",
        discovery.links
    );
    let outcomes: Vec<(PathBuf, LinkOutcome)> = discovery
        .links
        .iter()
        .map(|d| (d.link.clone(), d.outcome.clone()))
        .collect();
    assert!(
        outcomes.contains(&(
            f.p("source/sony/deep"),
            LinkOutcome::LinkedFolder {
                target: f.p("fast/deeper")
            }
        )),
        "the deeper link is reported, not followed: {outcomes:?}"
    );
    assert!(
        outcomes.contains(&(
            f.p("source/escape"),
            LinkOutcome::LinkedFolder {
                target: f.p("fast/unrelated")
            }
        )),
        "a link that names no system is reported, not followed: {outcomes:?}"
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|(_, o)| matches!(o, LinkOutcome::FollowedFolder { .. }))
            .count(),
        1,
        "one of the two system links to the same folder is followed: {outcomes:?}"
    );
}

#[test]
fn the_moved_system_is_saved_stays_present_and_a_deleted_game_there_is_missing() {
    let f = Fixture::new();
    f.file("fast/ps3/One.zip", "one");
    let two = f.file("fast/ps3/sub/Two.zip", "two");
    f.file("fast/Beside.zip", "beside");
    f.file("fast/deeper/Deep.zip", "deep");
    f.link("source/ps3", f.p("fast/ps3"));
    f.link("source/sony/deep", f.p("fast/deeper"));
    let config = f.config();
    let mut db = Database::open_or_create(f.p("library.sqlite3")).unwrap();
    let summary = scan_and_persist(&mut db, &config, "fixture").unwrap();
    assert!(
        summary.folder_errors.is_empty(),
        "{:?}",
        summary.folder_errors
    );
    assert_eq!(
        rows(&db),
        vec![
            (f.p("source/ps3/One.zip"), false),
            (f.p("source/ps3/sub/Two.zip"), false),
        ]
    );
    // The person is told about the folder link that was not followed.
    assert_eq!(
        summary.folder_links_not_followed,
        vec![(f.p("source/sony/deep"), f.p("fast/deeper"))]
    );

    // Scanned again: the same rows, still present (checked through the link).
    let ids: Vec<i64> = db.load_archives().unwrap().iter().map(|a| a.id).collect();
    scan_and_persist(&mut db, &config, "fixture").unwrap();
    assert_eq!(
        db.load_archives()
            .unwrap()
            .iter()
            .map(|a| a.id)
            .collect::<Vec<_>>(),
        ids
    );
    assert!(rows(&db).iter().all(|(_, missing)| !missing));

    // A game deleted on the other drive is missing, like any game.
    fs::remove_file(&two).unwrap();
    scan_and_persist(&mut db, &config, "fixture").unwrap();
    assert_eq!(
        rows(&db),
        vec![
            (f.p("source/ps3/One.zip"), false),
            (f.p("source/ps3/sub/Two.zip"), true),
        ]
    );

    // The other drive goes away: nothing new is marked missing.
    fs::rename(f.p("fast"), f.p("fast-away")).unwrap();
    let away = scan_and_persist(&mut db, &config, "fixture").unwrap();
    // And the person is told which system folder leads nowhere now.
    assert_eq!(
        away.system_folder_links_away,
        vec![(f.p("source/ps3"), f.p("fast/ps3"))]
    );
    // Nothing on the drive that is away can be offered for removal, even
    // when the person picks every record.
    let ids: Vec<i64> = db.load_archives().unwrap().iter().map(|a| a.id).collect();
    let one = db
        .load_archives()
        .unwrap()
        .into_iter()
        .find(|a| a.absolute_path == f.p("source/ps3/One.zip"))
        .unwrap()
        .id;
    let plan = db
        .preview_retire_chosen_records(&[f.p("source")], &ids)
        .unwrap();
    assert!(
        plan.removable().all(|entry| entry.archive_id != one),
        "{:?}",
        plan.removable()
            .map(|e| &e.absolute_path)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        rows(&db),
        vec![
            (f.p("source/ps3/One.zip"), false),
            (f.p("source/ps3/sub/Two.zip"), true),
        ]
    );
}

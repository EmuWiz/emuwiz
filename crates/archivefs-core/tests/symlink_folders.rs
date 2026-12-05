//! Folder links followed while scanning (the option switched on through its
//! saved setting, as a user would). Games inside a linked folder become rows
//! under the link, are saved, re-checked and marked missing exactly like
//! games in a plain folder. Loops, folders already listed and unavailable
//! targets are reported and never become rows or missing games.
archivefs_core::install_test_environment!();

use archivefs_core::scan_links::{BrokenLinkCause, LinkOutcome, ScanLinkSettings};
use archivefs_core::{ArchiveScanDiscovery, ArchiveScanner, Config, Database, scan_and_persist};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

const LOGO: [u8; 48] = [
    0xCE, 0xED, 0x66, 0x66, 0xCC, 0x0D, 0x00, 0x0B, 0x03, 0x73, 0x00, 0x83, 0x00, 0x0C, 0x00, 0x0D,
    0x00, 0x08, 0x11, 0x1F, 0x88, 0x89, 0x00, 0x0E, 0xDC, 0xCC, 0x6E, 0xE6, 0xDD, 0xDD, 0xD9, 0x99,
    0xBB, 0xBB, 0x67, 0x63, 0x6E, 0x0E, 0xEC, 0xCC, 0xDD, 0xDC, 0x99, 0x9F, 0xBB, 0xB9, 0x33, 0x3E,
];

fn rom(tag: u8) -> Vec<u8> {
    let mut b = vec![0u8; 0x8000];
    b[0x104..0x134].copy_from_slice(&LOGO);
    b[0x134..0x13C].copy_from_slice(b"SYNTH GB");
    b[0x13C] = tag;
    let mut sum = 0u8;
    for byte in &b[0x134..=0x14C] {
        sum = sum.wrapping_sub(*byte).wrapping_sub(1);
    }
    b[0x14D] = sum;
    b[0x200] = tag;
    b
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        // Once per test process: the tests run in parallel and share the
        // scratch config folder.
        static SWITCHED_ON: std::sync::Once = std::sync::Once::new();
        SWITCHED_ON.call_once(|| {
            ScanLinkSettings {
                follow_folder_links: true,
            }
            .save()
            .unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["source", "nvme/gb/sub", "mount", "other"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        Self { _dir: dir, root }
    }

    fn p(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn file(&self, relative: &str, tag: u8) -> PathBuf {
        let path = self.p(relative);
        fs::write(&path, rom(tag)).unwrap();
        path
    }

    fn link(&self, relative: &str, target: impl AsRef<Path>) -> PathBuf {
        let path = self.p(relative);
        symlink(target, &path).unwrap();
        path
    }

    fn config(&self, sources: &[&str]) -> Config {
        let folders: Vec<PathBuf> = sources.iter().map(|s| self.p(s)).collect();
        Config {
            configured_source_roots: Some(folders.clone()),
            source_folders: folders,
            mount_root: self.p("mount"),
            ratarmount_bin: String::new(),
            master_rom_root: None,
        }
    }
}

fn scan(config: &Config) -> ArchiveScanDiscovery {
    ArchiveScanner::new(config)
        .scan_archives_with_summary()
        .unwrap()
}

fn names(discovery: &ArchiveScanDiscovery) -> Vec<PathBuf> {
    let mut names: Vec<PathBuf> = discovery.archives.iter().map(|a| a.path.clone()).collect();
    names.sort();
    names
}

fn outcomes(discovery: &ArchiveScanDiscovery) -> Vec<(PathBuf, LinkOutcome)> {
    discovery
        .links
        .iter()
        .map(|d| (d.link.clone(), d.outcome.clone()))
        .collect()
}

#[test]
fn games_in_a_linked_folder_on_another_drive_are_listed_under_the_link() {
    let f = Fixture::new();
    let one = f.file("nvme/gb/One.gb", 1);
    let two = f.file("nvme/gb/sub/Two.gb", 2);
    f.link("source/ps4", f.p("nvme/gb"));

    let discovery = scan(&f.config(&["source"]));
    assert_eq!(
        names(&discovery),
        vec![f.p("source/ps4/One.gb"), f.p("source/ps4/sub/Two.gb")]
    );
    // Where the games really are is visible.
    assert_eq!(
        outcomes(&discovery),
        vec![(
            f.p("source/ps4"),
            LinkOutcome::FollowedFolder {
                target: f.p("nvme/gb")
            }
        )]
    );
    let mut targets: Vec<_> = discovery
        .linked_rows
        .iter()
        .map(|r| (r.link.clone(), r.target.clone()))
        .collect();
    targets.sort();
    assert_eq!(
        targets,
        vec![
            (f.p("source/ps4/One.gb"), one),
            (f.p("source/ps4/sub/Two.gb"), two)
        ]
    );
    assert_eq!(
        discovery.scan_errors_total, 0,
        "{:?}",
        discovery.scan_errors
    );
}

#[test]
fn switched_off_a_folder_link_is_reported_with_its_destination_and_not_walked() {
    let f = Fixture::new();
    f.file("nvme/gb/One.gb", 1);
    f.link("source/ps4", f.p("nvme/gb"));
    let config = f.config(&["source"]);
    let discovery = ArchiveScanner::new(&config)
        .with_folder_links(false)
        .scan_archives_with_summary()
        .unwrap();
    assert!(discovery.archives.is_empty());
    assert_eq!(
        outcomes(&discovery),
        vec![(
            f.p("source/ps4"),
            LinkOutcome::LinkedFolder {
                target: f.p("nvme/gb")
            }
        )]
    );
}

#[test]
fn loops_and_folders_already_listed_are_reported_and_walked_once_at_most() {
    let f = Fixture::new();
    f.file("nvme/gb/One.gb", 1);
    f.file("source/Plain.gb", 3);
    // Two links to one folder: walked once, through the first link seen.
    f.link("source/a-link", f.p("nvme/gb"));
    f.link("source/b-link", f.p("nvme/gb"));
    // A link inside the walked folder back to the folder itself.
    f.link("nvme/gb/sub/back", f.p("nvme/gb"));
    // A link back up to the source folder.
    f.link("source/up", f.p("source"));
    // A link into another configured source.
    f.file("other/Other.gb", 4);
    f.link("source/to-other", f.p("other"));

    let discovery = scan(&f.config(&["source", "other"]));
    let listed = names(&discovery);
    assert_eq!(
        listed,
        vec![
            f.p("other/Other.gb"),
            f.p("source/Plain.gb"),
            f.p("source/a-link/One.gb"),
        ]
    );
    assert_eq!(
        discovery.scan_errors_total, 0,
        "{:?}",
        discovery.scan_errors
    );
    let mut seen = outcomes(&discovery);
    seen.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        seen,
        vec![
            (
                f.p("source/a-link"),
                LinkOutcome::FollowedFolder {
                    target: f.p("nvme/gb")
                }
            ),
            (
                f.p("source/a-link/sub/back"),
                LinkOutcome::Broken {
                    cause: BrokenLinkCause::Loop
                }
            ),
            (
                f.p("source/b-link"),
                LinkOutcome::FolderAlreadyListed {
                    target: f.p("nvme/gb"),
                    kept: Some(f.p("source/a-link"))
                }
            ),
            (
                f.p("source/to-other"),
                LinkOutcome::FolderAlreadyListed {
                    target: f.p("other"),
                    kept: None
                }
            ),
            (
                f.p("source/up"),
                LinkOutcome::FolderAlreadyListed {
                    target: f.p("source"),
                    kept: None
                }
            ),
        ]
    );
}

#[test]
fn a_game_reached_through_a_folder_link_and_a_file_link_is_listed_once() {
    let f = Fixture::new();
    let one = f.file("nvme/gb/One.gb", 1);
    f.link("source/ps4", f.p("nvme/gb"));
    f.link("source/Also One.gb", &one);
    let discovery = scan(&f.config(&["source"]));
    assert_eq!(names(&discovery), vec![f.p("source/Also One.gb")]);
    assert!(
        discovery
            .links
            .iter()
            .any(|d| d.link == f.p("source/ps4/One.gb")
                && matches!(d.outcome, LinkOutcome::DuplicateLink { .. })),
        "{:?}",
        discovery.links
    );
}

#[test]
fn linked_folder_games_are_saved_marked_missing_when_deleted_and_kept_when_the_drive_is_away() {
    let f = Fixture::new();
    let one = f.file("nvme/gb/One.gb", 1);
    let two = f.file("nvme/gb/sub/Two.gb", 2);
    let file_target = f.file("other/Linked.gb", 5);
    f.link("source/ps4", f.p("nvme/gb"));
    f.link("source/Linked.gb", &file_target);
    let config = f.config(&["source"]);
    let mut db = Database::open_or_create(f.p("library.sqlite3")).unwrap();
    scan_and_persist(&mut db, &config, "fixture").unwrap();
    let rows = |db: &Database| {
        let mut rows: Vec<(PathBuf, bool)> = db
            .load_archives()
            .unwrap()
            .into_iter()
            .map(|a| (a.absolute_path, a.last_verified_missing_at.is_some()))
            .collect();
        rows.sort();
        rows
    };
    assert_eq!(
        rows(&db),
        vec![
            (f.p("source/Linked.gb"), false),
            (f.p("source/ps4/One.gb"), false),
            (f.p("source/ps4/sub/Two.gb"), false),
        ]
    );

    // A game deleted inside the linked folder is missing, like any game.
    fs::remove_file(&two).unwrap();
    scan_and_persist(&mut db, &config, "fixture").unwrap();
    assert_eq!(
        rows(&db),
        vec![
            (f.p("source/Linked.gb"), false),
            (f.p("source/ps4/One.gb"), false),
            (f.p("source/ps4/sub/Two.gb"), true),
        ]
    );

    // The drive goes away: nothing new is marked missing, nothing is lost.
    fs::rename(f.p("nvme"), f.p("nvme-away")).unwrap();
    scan_and_persist(&mut db, &config, "fixture").unwrap();
    assert_eq!(
        rows(&db),
        vec![
            (f.p("source/Linked.gb"), false),
            (f.p("source/ps4/One.gb"), false),
            (f.p("source/ps4/sub/Two.gb"), true),
        ]
    );
    // It comes back: the game is there again with the same row.
    fs::rename(f.p("nvme-away"), f.p("nvme")).unwrap();
    let before: Vec<i64> = db.load_archives().unwrap().iter().map(|a| a.id).collect();
    scan_and_persist(&mut db, &config, "fixture").unwrap();
    let after: Vec<i64> = db.load_archives().unwrap().iter().map(|a| a.id).collect();
    assert_eq!(before, after, "rows keep their identity");
    assert!(one.is_file());
}

#[test]
fn removing_a_folder_link_through_link_repair_never_touches_its_folder() {
    let f = Fixture::new();
    let one = f.file("nvme/gb/One.gb", 1);
    let link = f.link("source/ps4", f.p("nvme/gb"));
    let plan = archivefs_core::repair::link_repair::plan_link_changes(
        &f.p("source"),
        &[archivefs_core::repair::link_repair::LinkChange {
            link: link.clone(),
            new_target: None,
        }],
    );
    let journal = f.p("journal");
    fs::create_dir_all(&journal).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let receipt =
        archivefs_core::repair::link_repair::apply_link_changes(&plan, &journal, &cancel).unwrap();
    assert!(
        fs::symlink_metadata(&link).is_err(),
        "the link is set aside"
    );
    assert_eq!(fs::read(&one).unwrap(), rom(1), "the folder and games stay");
    archivefs_core::repair::link_repair::undo_link_changes(&receipt, &journal).unwrap();
    assert_eq!(fs::read_link(&link).unwrap(), f.p("nvme/gb"));
}

#[test]
fn a_game_inside_a_linked_folder_is_opened_and_bound_through_the_same_gate() {
    use archivefs_core::scan_links::{linked_game_binding, runs_through_link};
    let f = Fixture::new();
    let one = f.file("nvme/gb/sub/One.gb", 1);
    f.link("source/ps4", f.p("nvme/gb"));
    let row = f.p("source/ps4/sub/One.gb");
    assert!(runs_through_link(&row));
    assert!(!runs_through_link(&one));
    let binding = linked_game_binding(&row).unwrap();
    assert_eq!(binding.target, one);
    assert_eq!(binding.size, 0x8000);
    // The drive goes away: refused with a reason, never a panic.
    fs::rename(f.p("nvme"), f.p("nvme-away")).unwrap();
    assert!(linked_game_binding(&row).is_err());
}

#[test]
fn a_game_that_is_a_folder_is_resolved_through_a_link_and_its_files_stay_inside_it() {
    use archivefs_core::scan_links::{linked_folder_member, linked_game_folder};
    let f = Fixture::new();
    // An extracted game: a folder with its start file, on another drive.
    fs::create_dir_all(f.p("nvme/ps4/Game/CUSA00001")).unwrap();
    let start = f.file("nvme/ps4/Game/CUSA00001/eboot.bin", 7);
    let outside = f.file("other/secret.bin", 9);
    f.link("nvme/ps4/Game/CUSA00001/out.bin", &outside);

    // Reached below a followed folder link, and as a folder link itself.
    f.link("source/ps4", f.p("nvme/ps4"));
    f.link("source/Game Link", f.p("nvme/ps4/Game/CUSA00001"));
    for row in [f.p("source/ps4/Game/CUSA00001"), f.p("source/Game Link")] {
        let folder = linked_game_folder(&row).unwrap();
        assert_eq!(folder.link, row);
        assert_eq!(folder.real, f.p("nvme/ps4/Game/CUSA00001"));
        assert!(!folder.remote);
        let member = linked_folder_member(&folder, Path::new("eboot.bin")).unwrap();
        assert_eq!(member.binding.target, start);
        // Nothing outside the game folder is opened through it.
        for escape in ["../../../other/secret.bin", "/etc/hostname", "out.bin", ""] {
            assert!(
                linked_folder_member(&folder, Path::new(escape)).is_err(),
                "{escape:?} was opened"
            );
        }
    }
    // A file is not a game folder; a loop and a missing target are refused
    // with a reason.
    assert!(linked_game_folder(&f.p("source/ps4/Game/CUSA00001/eboot.bin")).is_err());
    f.link("source/loop", f.p("source/loop"));
    assert!(linked_game_folder(&f.p("source/loop")).is_err());
    fs::rename(f.p("nvme"), f.p("nvme-away")).unwrap();
    let gone = linked_game_folder(&f.p("source/ps4/Game/CUSA00001")).unwrap_err();
    assert!(
        gone.starts_with("linked game folder cannot be used"),
        "{gone}"
    );
    // The outside file and the game were never changed.
    assert_eq!(fs::read(&outside).unwrap(), rom(9));
}

/// A structurally valid `PARAM.SFO` holding text values.
fn sfo(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut keys = Vec::new();
    let mut data = Vec::new();
    let mut index = Vec::new();
    for (key, value) in pairs {
        let mut value = value.as_bytes().to_vec();
        value.push(0);
        index.extend_from_slice(&(keys.len() as u16).to_le_bytes());
        index.extend_from_slice(&0x0204_u16.to_le_bytes());
        index.extend_from_slice(&(value.len() as u32).to_le_bytes());
        index.extend_from_slice(&(value.len() as u32).to_le_bytes());
        index.extend_from_slice(&(data.len() as u32).to_le_bytes());
        keys.extend_from_slice(key.as_bytes());
        keys.push(0);
        data.extend_from_slice(&value);
    }
    let key_start = 20 + index.len() as u32;
    let data_start = key_start + keys.len() as u32;
    let mut bytes = b"\0PSF".to_vec();
    bytes.extend_from_slice(&0x0001_0100_u32.to_le_bytes());
    bytes.extend_from_slice(&key_start.to_le_bytes());
    bytes.extend_from_slice(&data_start.to_le_bytes());
    bytes.extend_from_slice(&(pairs.len() as u32).to_le_bytes());
    bytes.extend(index);
    bytes.extend(keys);
    bytes.extend(data);
    bytes
}

/// An extracted PlayStation 4 game as people keep them: `<Title>/<CUSA…>/`
/// with `eboot.bin`, `sce_sys/param.sfo` and assets (one of which would be
/// a game by itself anywhere else).
fn ps4_game(f: &Fixture, title_folder: &str, title_id: &str, category: &str) -> PathBuf {
    let game = f.p(title_folder).join(title_id);
    fs::create_dir_all(game.join("sce_sys")).unwrap();
    fs::create_dir_all(game.join("data/extras")).unwrap();
    fs::write(game.join("eboot.bin"), b"not a real executable").unwrap();
    fs::write(
        game.join("sce_sys/param.sfo"),
        sfo(&[
            ("CATEGORY", category),
            ("TITLE", "Synthetic Adventure"),
            ("TITLE_ID", title_id),
        ]),
    )
    .unwrap();
    fs::write(game.join("bonus.gb"), rom(40)).unwrap();
    fs::write(game.join("data/extras/hidden.gb"), rom(41)).unwrap();
    game
}

#[test]
fn an_extracted_game_folder_is_one_game_whether_plain_or_behind_a_folder_link() {
    use archivefs_core::{ArchiveKind, GameFolderContent};
    let f = Fixture::new();
    // Plain, inside the source.
    fs::create_dir_all(f.p("source/ps4")).unwrap();
    let plain = ps4_game(&f, "source/ps4/Plain Game", "CUSA00001", "gd");
    f.file("source/ps4/Loose.gb", 1);
    // On another drive, behind a folder link; one base game and one update.
    let linked_real = ps4_game(&f, "nvme/ps4x/Linked Game", "CUSA00002", "gd");
    ps4_game(&f, "nvme/ps4x/Linked Game Update", "CUSA00002", "gp");
    f.link("source/ps4-linked", f.p("nvme/ps4x"));
    let linked_row = f.p("source/ps4-linked/Linked Game/CUSA00002");
    let update_row = f.p("source/ps4-linked/Linked Game Update/CUSA00002");

    let discovery = scan(&f.config(&["source"]));
    let mut rows: Vec<_> = discovery
        .archives
        .iter()
        .map(|archive| (archive.path.clone(), archive.kind))
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let mut expected = vec![
        (plain.clone(), ArchiveKind::GameDirectory),
        (linked_row.clone(), ArchiveKind::GameDirectory),
        (update_row.clone(), ArchiveKind::GameDirectory),
    ];
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    let folders: Vec<_> = rows
        .iter()
        .filter(|(_, kind)| *kind == ArchiveKind::GameDirectory)
        .cloned()
        .collect();
    assert_eq!(folders, expected);
    // Nothing inside a game folder is a game; the loose game beside it is.
    assert!(
        rows.iter()
            .all(|(path, _)| !path.to_string_lossy().contains("bonus")
                && !path.to_string_lossy().contains("hidden")),
        "{rows:?}"
    );
    assert_eq!(rows.len(), 4, "{rows:?}");
    for archive in &discovery.archives {
        if archive.kind == ArchiveKind::GameDirectory {
            assert_eq!(archive.identity.platform.as_deref(), Some("PS4"));
            // A folder named only by its title ID shows the game's title.
            assert_eq!(archive.identity.display_name, "Synthetic Adventure");
        }
    }
    // A base game is told apart from an update by the folder's own metadata.
    let content = |row: &PathBuf| {
        discovery
            .game_folders
            .iter()
            .find(|(path, _)| path == row)
            .map(|(_, game)| game.content)
    };
    assert_eq!(content(&plain), Some(GameFolderContent::Game));
    assert_eq!(content(&linked_row), Some(GameFolderContent::Game));
    assert_eq!(content(&update_row), Some(GameFolderContent::Update));
    // The complete folder is still there, untouched, for the emulator.
    assert!(linked_real.join("data/extras/hidden.gb").is_file());

    // A folder that only looks like a game (no valid title ID) is walked as
    // an ordinary folder.
    fs::create_dir_all(f.p("source/ps4/Lookalike/sce_sys")).unwrap();
    fs::write(f.p("source/ps4/Lookalike/sce_sys/param.sfo"), b"junk").unwrap();
    f.file("source/ps4/Lookalike/Inside.gb", 2);
    let discovery = scan(&f.config(&["source"]));
    assert!(
        discovery
            .archives
            .iter()
            .any(|archive| archive.path.ends_with("Lookalike/Inside.gb"))
    );
}

#[test]
fn game_folders_are_saved_once_and_survive_their_drive_going_away() {
    let f = Fixture::new();
    ps4_game(&f, "nvme/ps4x/Linked Game", "CUSA00002", "gd");
    f.link("source/ps4", f.p("nvme/ps4x"));
    let config = f.config(&["source"]);
    let mut db = Database::open_or_create(f.p("library.sqlite3")).unwrap();
    scan_and_persist(&mut db, &config, "fixture").unwrap();
    let listed = |db: &Database| {
        let mut rows: Vec<_> = db
            .load_archives()
            .unwrap()
            .into_iter()
            .map(|row| {
                (
                    row.id,
                    row.absolute_path,
                    row.archive_kind,
                    row.last_verified_missing_at.is_some(),
                )
            })
            .collect();
        rows.sort();
        rows
    };
    let first = listed(&db);
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].1, f.p("source/ps4/Linked Game/CUSA00002"));
    assert_eq!(first[0].2, "game_directory");
    assert!(!first[0].3);
    // The drive goes away: the game is kept, not marked missing.
    fs::rename(f.p("nvme"), f.p("nvme-away")).unwrap();
    scan_and_persist(&mut db, &config, "fixture").unwrap();
    assert_eq!(listed(&db), first);
    // It returns: the same row, still one game.
    fs::rename(f.p("nvme-away"), f.p("nvme")).unwrap();
    scan_and_persist(&mut db, &config, "fixture").unwrap();
    assert_eq!(listed(&db), first);
}

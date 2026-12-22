use std::fs;
use std::path::PathBuf;

use super::*;
use crate::{Config, scan_and_persist};

struct Fixture {
    temp: tempfile::TempDir,
    config: Config,
    database: Database,
    games: Vec<PathBuf>,
}

fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("gba");
    fs::create_dir(&source).unwrap();
    let games: Vec<PathBuf> = ["one.gba", "two.gba"]
        .iter()
        .map(|name| source.join(name))
        .collect();
    for game in &games {
        fs::write(game, b"game bytes").unwrap();
    }
    let config = Config {
        source_folders: vec![source],
        mount_root: temp.path().join("mount"),
        ratarmount_bin: "ratarmount".to_string(),
        master_rom_root: None,
        configured_source_roots: None,
    };
    let mut database = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
    scan_and_persist(&mut database, &config, "test").unwrap();
    Fixture {
        temp,
        config,
        database,
        games,
    }
}

impl Fixture {
    fn title(&self, game: usize) -> String {
        self.database
            .load_archives()
            .unwrap()
            .into_iter()
            .find(|archive| archive.absolute_path == self.games[game])
            .unwrap()
            .display_name
    }

    fn request(&self, game: usize, new_title: &str) -> TitleRequest {
        TitleRequest {
            path: self.games[game].clone(),
            seen_title: self.title(game),
            new_title: new_title.into(),
            origin: TitleOrigin::Manual,
        }
    }
}

#[test]
fn titles_change_without_touching_files_survive_a_rescan_and_undo() {
    let mut f = fixture();
    let receipts = f.temp.path().join("receipts");
    let requests = [f.request(0, "Advance Wars (USA)"), f.request(1, "Two")];
    let applied = f
        .database
        .apply_title_changes(&receipts, &requests)
        .unwrap();
    assert_eq!(applied.changed, 2);
    assert!(
        f.games
            .iter()
            .all(|game| fs::read(game).unwrap() == b"game bytes")
    );
    scan_and_persist(&mut f.database, &f.config, "test").unwrap();
    assert_eq!(f.title(0), "Advance Wars (USA)");

    let id = applied.receipt_id.unwrap();
    let undone = f.database.undo_title_changes(&receipts, &id).unwrap();
    assert_eq!((undone.restored, undone.kept), (2, 0));
    assert_eq!((f.title(0), f.title(1)), ("one".into(), "two".into()));
    assert_eq!(title_receipts(&receipts)[0].state, TitleState::Undone);
    assert!(f.database.undo_title_changes(&receipts, &id).is_err());
}

#[test]
fn a_title_changed_since_is_never_overwritten() {
    let mut f = fixture();
    let receipts = f.temp.path().join("receipts");
    let stale = f.request(0, "First");
    let first = f
        .database
        .apply_title_changes(&receipts, std::slice::from_ref(&stale))
        .unwrap();
    let mut again = stale;
    again.new_title = "Stale".into();
    let second = f.database.apply_title_changes(&receipts, &[again]).unwrap();
    assert_eq!((second.changed, second.skipped.len()), (0, 1));
    assert!(second.receipt_id.is_none());

    let newer = f.request(0, "Newer");
    f.database.apply_title_changes(&receipts, &[newer]).unwrap();
    let undone = f
        .database
        .undo_title_changes(&receipts, &first.receipt_id.unwrap())
        .unwrap();
    assert_eq!((undone.restored, undone.kept), (0, 1));
    assert_eq!(f.title(0), "Newer");
}

#[test]
fn empty_and_multi_line_titles_are_refused() {
    assert!(clean_new_title("   ").is_err());
    assert!(clean_new_title("a\nb").is_err());
    assert_eq!(clean_new_title("  Dr. Mario  ").unwrap(), "Dr. Mario");
}

/// Bulk title change and Undo over every game under an archive-mount folder
/// in a COPY of a real library: `EMUWIZ_TITLES_BENCH_DB=<copy> ... --ignored`.
#[test]
#[ignore]
fn bench_titles_on_a_copied_library() {
    let Ok(path) = std::env::var("EMUWIZ_TITLES_BENCH_DB") else {
        return;
    };
    let mut database = Database::open_existing(&path).unwrap();
    let requests: Vec<TitleRequest> = database
        .load_archives()
        .unwrap()
        .into_iter()
        .filter(|a| a.absolute_path.to_string_lossy().contains("/ratarmount/"))
        .map(|a| TitleRequest {
            path: a.absolute_path,
            new_title: format!("{} (retitled)", a.display_name),
            seen_title: a.display_name,
            origin: TitleOrigin::Manual,
        })
        .collect();
    let receipts = tempfile::tempdir().unwrap();
    let start = std::time::Instant::now();
    let applied = database
        .apply_title_changes(receipts.path(), &requests)
        .unwrap();
    eprintln!(
        "BENCH asked {} changed {} skipped {} apply {:.1}s",
        requests.len(),
        applied.changed,
        applied.skipped.len(),
        start.elapsed().as_secs_f64()
    );
    let start = std::time::Instant::now();
    let undone = database
        .undo_title_changes(receipts.path(), &applied.receipt_id.unwrap())
        .unwrap();
    eprintln!(
        "BENCH restored {} kept {} undo {:.1}s",
        undone.restored,
        undone.kept,
        start.elapsed().as_secs_f64()
    );
}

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

//! A game kept as a link in the library: the look inside its ZIP follows the
//! link like every other library read. A link that leads where nothing is read
//! says nothing about the file, and a ZIP that is really cut off stays marked.
archivefs_core::install_test_environment!();

use archivefs_core::launch::EvidenceFreshness;
use archivefs_core::{ArchiveHealth, Config, Database, scan_and_persist};
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

fn zip_bytes() -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer.start_file("Made Up Game.gba", stored).unwrap();
    writer.write_all(&[7; 4096]).unwrap();
    writer.finish().unwrap().into_inner()
}

struct Library {
    _dir: tempfile::TempDir,
    root: PathBuf,
    db: Database,
}

impl Library {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["games/gba", "elsewhere"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
        Self {
            _dir: dir,
            root,
            db,
        }
    }

    /// A game in the library that is a link to `bytes` kept at `target`.
    fn linked(&self, name: &str, target: &Path, bytes: &[u8]) -> PathBuf {
        std::fs::write(target, bytes).unwrap();
        let link = self.root.join("games/gba").join(name);
        symlink(target, &link).unwrap();
        link
    }

    fn scan(&mut self) {
        let config = Config {
            configured_source_roots: None,
            source_folders: vec![self.root.join("games")],
            mount_root: self.root.join("mounts"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        };
        scan_and_persist(&mut self.db, &config, "test").unwrap();
    }

    fn id(&self, path: &Path) -> i64 {
        let rows = self.db.load_archives().unwrap();
        let row = rows.iter().find(|row| row.absolute_path == path);
        row.unwrap_or_else(|| panic!("{} is listed", path.display()))
            .id
    }

    fn marked(&self, path: &Path) -> bool {
        let id = self.id(path);
        let rows = self.db.load_archives().unwrap();
        let row = rows.iter().find(|row| row.id == id).unwrap();
        EvidenceFreshness::from_stored_health(&row.last_known_health).is_incomplete()
    }

    /// As every scan of an earlier version left a game that is a link.
    fn mark_all(&self) {
        rusqlite::Connection::open(self.root.join("library.sqlite3"))
            .unwrap()
            .execute(
                "UPDATE archives SET last_known_health = ?1",
                [ArchiveHealth::RetryAvailable.to_string()],
            )
            .unwrap();
    }
}

#[test]
fn a_scan_reads_a_linked_zip_and_marks_only_the_one_that_is_cut_off() {
    let mut library = Library::new();
    let whole = zip_bytes();
    let well = library.linked("Well.zip", &library.root.join("elsewhere/w.zip"), &whole);
    let cut = library.linked(
        "Cut.zip",
        &library.root.join("elsewhere/c.zip"),
        &whole[..3000],
    );
    for _ in 0..2 {
        library.scan();
        assert!(!library.marked(&well));
        assert!(library.marked(&cut));
    }
    // The marks of an earlier version: the next scan decides each by its file.
    library.mark_all();
    library.scan();
    assert!(!library.marked(&well));
    assert!(library.marked(&cut));
    // One that is replaced by a whole file is looked at again, and one that
    // is replaced by a cut-off file as well.
    std::fs::write(library.root.join("elsewhere/c.zip"), &whole).unwrap();
    std::fs::write(library.root.join("elsewhere/w.zip"), &whole[..3000]).unwrap();
    library.scan();
    assert!(library.marked(&well));
    assert!(!library.marked(&cut));
}

#[test]
fn a_marked_game_that_is_a_link_loses_its_mark_without_a_scan() {
    let mut library = Library::new();
    let whole = zip_bytes();
    let well = library.linked("Well.zip", &library.root.join("elsewhere/w.zip"), &whole);
    let cut = library.linked(
        "Cut.zip",
        &library.root.join("elsewhere/c.zip"),
        &whole[..3000],
    );
    library.scan();
    library.mark_all();
    let zip = |library: &Library, path: &Path| {
        let id = library.id(path);
        library.db.marked_zip(id).unwrap().expect("it is marked")
    };
    assert!(!zip(&library, &cut).reads_well_now());
    let found = zip(&library, &well);
    assert!(found.reads_well_now());
    assert!(library.db.clear_mark_of(&found).unwrap().is_some());
    assert!(!library.marked(&well) && library.marked(&cut));
}

#[test]
fn a_link_into_a_refused_place_is_not_read_and_nothing_is_said_about_the_file() {
    let mut library = Library::new();
    let hidden = tempfile::Builder::new()
        .prefix(".made-up-keys-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let private = library.linked("Private.zip", &hidden.path().join("p.zip"), &zip_bytes());
    library.scan();
    assert!(
        !library.marked(&private),
        "not read is not the same as damaged"
    );
    // An earlier mark is not taken off either: nobody looked.
    library.mark_all();
    library.scan();
    assert!(library.marked(&private));
    let id = library.id(&private);
    let zip = library.db.marked_zip(id).unwrap().expect("it is marked");
    assert!(!zip.reads_well_now());
}

#[test]
fn a_game_below_a_linked_system_folder_is_read_too() {
    let mut library = Library::new();
    let real = library.root.join("elsewhere/roms");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(real.join("Well.zip"), zip_bytes()).unwrap();
    std::fs::write(real.join("Cut.zip"), &zip_bytes()[..3000]).unwrap();
    symlink(&real, library.root.join("games/snes")).unwrap();
    library.scan();
    assert!(!library.marked(&library.root.join("games/snes/Well.zip")));
    assert!(library.marked(&library.root.join("games/snes/Cut.zip")));
}

/// A raw CD image: sectors of 2,352 bytes, so its length is no multiple of
/// the 2,048 of an ordinary image.
#[test]
fn a_raw_cd_image_is_not_a_read_failure_and_a_cut_off_one_is() {
    let mut library = Library::new();
    let folder = library.root.join("games/amigacdtv");
    std::fs::create_dir_all(&folder).unwrap();
    let mut image = Vec::new();
    for sector in 0..40_u8 {
        let mut bytes = [0_u8; 2352];
        bytes[1..11].fill(0xff);
        bytes[13] = 2;
        bytes[14] = sector;
        bytes[15] = 1;
        image.extend(bytes);
    }
    assert!(!image.len().is_multiple_of(2048));
    std::fs::write(folder.join("Well.iso"), &image).unwrap();
    std::fs::write(folder.join("Cut.iso"), &image[..image.len() - 100]).unwrap();
    library.scan();
    assert!(!library.marked(&folder.join("Well.iso")));
    assert!(library.marked(&folder.join("Cut.iso")));
}

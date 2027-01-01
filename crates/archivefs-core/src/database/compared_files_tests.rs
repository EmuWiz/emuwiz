//! A comparison that was made once is not made again.
use super::*;
use crate::job_progress::ProgressReporter;
use crate::repair::{ExactDuplicateScanReport, scan_exact_duplicates_remembering};
use crate::safe_read::TrustedRoots;
use crate::{Archive, Database};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};

struct Shelf {
    temp: tempfile::TempDir,
    files: Vec<PathBuf>,
}

impl Shelf {
    /// Two identical games and one other of the same size.
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        fs::create_dir(&root).unwrap();
        let mut db = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let source = db.list_source_folders().unwrap()[0].id;
        let files = [("A.gb", 1_u8), ("B.gb", 1), ("C.gb", 2)]
            .map(|(name, filled)| {
                let path = root.join(name);
                fs::write(&path, vec![filled; 4000]).unwrap();
                let archive = Archive::from_path_in_root(&path, &root).unwrap();
                db.upsert_archive(source, &root, &archive).unwrap();
                path
            })
            .to_vec();
        Self { temp, files }
    }

    fn library(&self) -> PathBuf {
        self.temp.path().join("library.sqlite3")
    }

    /// As after starting EmuWiz again: everything is loaded anew.
    fn compare(&self, cancel: &AtomicBool) -> Option<ExactDuplicateScanReport> {
        let mut kept = ComparedFiles::load(&self.library()).unwrap();
        let mut ignore = |_| {};
        scan_exact_duplicates_remembering(
            &self.files,
            &TrustedRoots::from_paths([self.temp.path()]),
            &mut kept,
            Some(cancel),
            &mut ProgressReporter::new(&mut ignore),
        )
        .ok()
    }

    fn copies(&self) -> Vec<SavedCopies> {
        Database::open_read_only(self.library())
            .unwrap()
            .compared_copies()
            .unwrap()
    }
}

#[test]
fn a_second_comparison_reads_only_the_file_that_changed() {
    let shelf = Shelf::new();
    let go = AtomicBool::new(false);
    let first = shelf.compare(&go).unwrap();
    assert_eq!((first.storage.hashed_files, first.groups.len()), (3, 1));
    let again = shelf.compare(&go).unwrap();
    assert_eq!((again.storage.hashed_files, again.groups.len()), (0, 1));
    assert_eq!(again.groups[0].sha256, first.groups[0].sha256);
    let copies = shelf.copies();
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].paths, shelf.files[..2]);

    // The same size, but written since: that one is read again.
    fs::write(&shelf.files[1], vec![9_u8; 4000]).unwrap();
    fs::File::open(&shelf.files[1])
        .unwrap()
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    let changed = shelf.compare(&go).unwrap();
    assert_eq!((changed.storage.hashed_files, changed.groups.len()), (1, 0));
}

#[test]
fn what_a_stopped_comparison_had_read_is_kept() {
    struct StopAfterOne<'a>(ComparedFiles, &'a AtomicBool);
    impl ChecksumMemory for StopAfterOne<'_> {
        fn known(&self, path: &Path) -> Option<FullFileIdentity> {
            self.0.known(path)
        }
        fn learned(&mut self, path: &Path, found: &FullFileIdentity) {
            self.0.learned(path, found);
            self.1.store(true, Ordering::Relaxed);
        }
    }
    let shelf = Shelf::new();
    let stop = AtomicBool::new(false);
    let mut kept = StopAfterOne(ComparedFiles::load(&shelf.library()).unwrap(), &stop);
    let mut ignore = |_| {};
    assert!(
        scan_exact_duplicates_remembering(
            &shelf.files,
            &TrustedRoots::from_paths([shelf.temp.path()]),
            &mut kept,
            Some(&stop),
            &mut ProgressReporter::new(&mut ignore),
        )
        .is_err()
    );
    drop(kept);
    let rest = shelf.compare(&AtomicBool::new(false)).unwrap();
    assert_eq!((rest.storage.hashed_files, rest.groups.len()), (2, 1));
}

#[test]
fn the_fingerprint_of_a_recording_is_never_written_over() {
    let shelf = Shelf::new();
    let library = rusqlite::Connection::open(shelf.library()).unwrap();
    let import = "f".repeat(64);
    library
        .execute(
            "UPDATE archives SET archive_kind = 'preservation_recording', content_hash = ?1",
            [&import],
        )
        .unwrap();
    let mut kept = ComparedFiles::load(&shelf.library()).unwrap();
    for file in &shelf.files {
        kept.learned(
            file,
            &FullFileIdentity {
                size_bytes: 4000,
                sha256: "0".repeat(64),
            },
        );
    }
    drop(kept);
    let same: i64 = library
        .query_row(
            "SELECT count(*) FROM archives WHERE content_hash = ?1",
            [&import],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(same, 3);
}

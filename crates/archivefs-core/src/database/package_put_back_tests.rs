//! Made-up packages, switched the way dev.10.8-r13 switched them.
use super::*;
use crate::{Config, Database};
use std::fs;

struct Library {
    temp: tempfile::TempDir,
    db: Database,
}

/// The start of a package made for the PSP.
fn psp_package() -> Vec<u8> {
    let mut package = vec![0_u8; 0x300];
    package[..8].copy_from_slice(b"\x7fPKG\x80\0\0\x02");
    package[8..12].copy_from_slice(&0x280_u32.to_be_bytes());
    package[12..16].copy_from_slice(&1_u32.to_be_bytes());
    package[0x30..0x54].copy_from_slice(b"UP0000-NPUH00001_00-MADEUPMADEUP0000");
    for (at, value) in [2_u32, 4, 0x07].into_iter().enumerate() {
        package[0x280 + at * 4..0x284 + at * 4].copy_from_slice(&value.to_be_bytes());
    }
    package
}

impl Library {
    fn new(files: &[&str]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        for file in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, psp_package()).unwrap();
        }
        let db = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
        let mut library = Self { temp, db };
        library.scan();
        library
    }

    fn scan(&mut self) {
        let config = Config {
            configured_source_roots: None,
            source_folders: vec![self.temp.path().join("games")],
            mount_root: self.temp.path().join("mnt"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        };
        crate::scan_and_persist(&mut self.db, &config, "test").unwrap();
    }

    fn id(&self, file: &str) -> i64 {
        let path = self.temp.path().join("games").join(file);
        self.db
            .find_archive_id_by_absolute_path(&path)
            .unwrap()
            .unwrap()
    }

    fn system(&self, file: &str) -> (String, String) {
        self.db
            .current_platform_assignment(self.id(file))
            .unwrap()
            .unwrap()
    }

    /// What r13's scan did to this package.
    fn switch(&mut self, file: &str) {
        let id = self.id(file);
        self.db
            .file_package_under(id, ("PSP", "header_identity"), "", "2026-12-31T07:00:00Z")
            .unwrap();
    }

    /// Every library record with its id and dates.
    fn records(&self) -> Vec<(i64, Vec<u8>, String)> {
        let mut statement = self
            .db
            .connection
            .prepare("SELECT id, CAST(absolute_path_cached AS BLOB), created_at FROM archives ORDER BY id")
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }
}

#[test]
fn switched_packages_go_back_once_and_no_scan_switches_them_again() {
    let mut library = Library::new(&["ps3/A.pkg", "ps3/B.pkg", "psp/C.pkg"]);
    assert_eq!(library.system("ps3/A.pkg").0, "PS3");
    library.switch("ps3/A.pkg");
    library.switch("ps3/B.pkg");
    library.switch("psp/C.pkg");
    let records = library.records();

    assert_eq!(library.db.put_back_switched_packages().unwrap(), 2);
    for file in ["ps3/A.pkg", "ps3/B.pkg"] {
        assert_eq!(library.system(file).0, "PS3", "{file}");
    }
    assert_eq!(library.system("psp/C.pkg").0, "PSP", "its folder agrees");
    let shown = library.db.packages_put_back().unwrap().unwrap();
    assert_eq!((shown.back.len(), shown.left.len()), (2, 0));
    assert_eq!(shown.back[0].header_system, "PSP");

    for _ in 0..2 {
        library.scan();
        assert_eq!(library.system("ps3/A.pkg").0, "PS3");
        assert_eq!(library.db.put_back_switched_packages().unwrap(), 0);
    }
    assert_eq!(library.records(), records, "the same records, by id");
}

#[test]
fn undo_takes_it_back_and_the_next_start_leaves_it_alone() {
    let mut library = Library::new(&["ps3/A.pkg"]);
    library.switch("ps3/A.pkg");
    library.db.put_back_switched_packages().unwrap();
    assert_eq!(library.db.undo_packages_put_back().unwrap(), 1);
    assert_eq!(library.system("ps3/A.pkg").0, "PSP");
    assert_eq!(library.db.packages_put_back().unwrap(), None);
    library.scan();
    assert_eq!(library.db.put_back_switched_packages().unwrap(), 0);
    assert_eq!(library.system("ps3/A.pkg").0, "PSP");
}

#[test]
fn a_folder_confirmed_afterwards_hides_neither_the_entry_nor_its_undo() {
    let mut library = Library::new(&["ps3/A.pkg", "ps3/B.pkg"]);
    library.switch("ps3/A.pkg");
    library.switch("ps3/B.pkg");
    library.db.put_back_switched_packages().unwrap();
    // The same start confirms the folder by its name.
    for file in ["ps3/A.pkg", "ps3/B.pkg"] {
        let id = library.id(file);
        library
            .db
            .file_package_under(id, ("PS3", super::super::FOLDER_NAME_AUTO_SOURCE), "", "t")
            .unwrap();
        assert_eq!(
            library.system(file).1,
            super::super::FOLDER_NAME_AUTO_SOURCE
        );
    }
    let shown = library.db.packages_put_back().unwrap().unwrap();
    assert_eq!(shown.back.len(), 2);
    // One the person chooses a system for now is theirs, not the entry's.
    let id = library.id("ps3/B.pkg");
    library.db.set_manual_platform(id, "PS3").unwrap();
    assert_eq!(library.db.undo_packages_put_back().unwrap(), 1);
    assert_eq!(library.system("ps3/A.pkg").0, "PSP");
    assert_eq!(library.system("ps3/B.pkg").1, MANUAL_PLATFORM_SOURCE);
}

#[test]
fn a_package_the_person_chose_a_system_for_is_left_and_listed() {
    let mut library = Library::new(&["ps3/Chosen.pkg", "ps3/Once.pkg"]);
    let (chosen, once) = (library.id("ps3/Chosen.pkg"), library.id("ps3/Once.pkg"));
    library.db.set_manual_platform(chosen, "PSP").unwrap();
    // Chosen once, then filed by its header.
    library.db.set_manual_platform(once, "PSP").unwrap();
    library.switch("ps3/Once.pkg");
    assert_eq!(library.db.put_back_switched_packages().unwrap(), 0);
    assert_eq!(library.system("ps3/Chosen.pkg").1, MANUAL_PLATFORM_SOURCE);
    assert_eq!(library.system("ps3/Once.pkg").0, "PSP");
    let shown = library.db.packages_put_back().unwrap().unwrap();
    assert!(shown.back.is_empty());
    assert_eq!(
        shown.left.len(),
        1,
        "the person's own choice is not doubted"
    );
    assert_eq!(shown.left[0].archive_id, once);
}

#[test]
fn a_package_in_a_folder_the_person_confirmed_keeps_that_system() {
    let mut library = Library::new(&["odds/A.pkg"]);
    assert_eq!(library.system("odds/A.pkg").0, "PSP", "no folder names one");
    let id = library.id("odds/A.pkg");
    library
        .db
        .file_package_under(id, ("PS3", super::super::CONFIRMED_FOLDER_SOURCE), "", "t")
        .unwrap();
    // The scan still reads PSP in the header: the folder's system stays.
    library
        .db
        .assign_platform(id, Some("PSP"), "header_identity")
        .unwrap();
    assert_eq!(library.system("odds/A.pkg").0, "PS3");
    // One switched before goes back to what the folder had given it.
    library.switch("odds/A.pkg");
    assert_eq!(library.db.put_back_switched_packages().unwrap(), 1);
    assert_eq!(
        library.system("odds/A.pkg"),
        ("PS3".into(), super::super::CONFIRMED_FOLDER_SOURCE.into())
    );
}

#[test]
fn a_catalogue_of_another_playstation_does_not_take_a_package() {
    use crate::platform::identity::{
        PlatformIdentityConfidence, PlatformIdentityEvidence, PlatformIdentitySource,
        resolve_platform_identity,
    };
    let mut library = Library::new(&["ps3/A.pkg"]);
    let id = library.id("ps3/A.pkg");
    let evidence = PlatformIdentityEvidence {
        platform: "PSP".into(),
        source: PlatformIdentitySource::VerifiedDat,
        confidence: PlatformIdentityConfidence::Verified,
        generation: 1,
        detail: "a list of PSP packages".into(),
    };
    let resolution = resolve_platform_identity(1, [evidence]);
    library
        .db
        .apply_platform_identity_resolution(id, &resolution, 1)
        .unwrap();
    assert_eq!(library.system("ps3/A.pkg").0, "PS3");
}

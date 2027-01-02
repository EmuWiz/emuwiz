use super::*;
use crate::LibraryDatState;
use crate::dat::catalogue_selection::{CatalogueInventoryInputs, CatalogueRef, resolve_catalogue};
use crate::dat::sources::{DatSourceEntry, DatSourceRegistry};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;

thread_local! {
    /// While set, an archive that could not be read is on a drive that does
    /// not answer.
    pub(super) static STORAGE_AWAY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// How many archives were opened for their list of contents.
    pub(super) static ASKED_FOR_CONTENTS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// Instead of the sizes [`sizes_inside_archives`] gives.
    pub(super) static SIZES_INSIDE: std::cell::Cell<Option<(u64, u64)>> =
        const { std::cell::Cell::new(None) };
}

/// Games whose audit fails as a whole, whatever else is in it.
pub(super) static FAILS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

pub(super) fn fails(path: &Path) -> bool {
    FAILS.lock().unwrap().iter().any(|one| one == path)
}

struct Fixture {
    dir: tempfile::TempDir,
    db: PathBuf,
    dat: PathBuf,
    root: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("roms");
        std::fs::create_dir(&root).unwrap();
        let db = dir.path().join("library.sqlite3");
        Database::open_or_create(&db).unwrap();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute("INSERT INTO source_folders(id,path,first_seen_at,last_seen_in_config_at) VALUES(1,?1,'now','now')", [root.as_os_str().as_bytes()]).unwrap();
        let dat = dir.path().join("spectrum.dat");
        let mut f = Self { dir, db, dat, root };
        f.write_dat("Sinclair ZX Spectrum - Games - [TAP]");
        f
    }
    fn write_dat(&mut self, header: &str) {
        let hash = "3841bbf35b3033e9f06b30c4d6f9d9127a8288b3";
        std::fs::write(&self.dat, format!("<datafile><header><name>{header}</name><description>{header}</description><version>synthetic-1</version><author>TOSEC</author></header><game name=\"Synthetic\"><rom name=\"Synthetic.tap\" size=\"23\" sha1=\"{hash}\"/></game></datafile>")).unwrap();
    }
    /// Marks the record as one a scan found gone from its place, the way an
    /// old location looks. Test-only: production marks it through the guarded
    /// scan path. The folder is on the storage that scan saw.
    fn mark_missing(&self, id: i64) {
        let binding = crate::catalogue_health::SourceRootBinding::inspect(&self.root).unwrap();
        rusqlite::Connection::open(&self.db)
            .unwrap()
            .execute(
                "INSERT OR IGNORE INTO source_scan_bindings(source_folder_id, root_identity_json, generation) VALUES(1, ?1, 1)",
                [serde_json::to_string(&binding).unwrap()],
            )
            .unwrap();
        self.mark_missing_on_unknown_storage(id);
    }

    /// The same mark, but nothing shows that the folder is on that storage now.
    fn mark_missing_on_unknown_storage(&self, id: i64) {
        rusqlite::Connection::open(&self.db)
            .unwrap()
            .execute(
                "UPDATE archives SET last_verified_missing_at = '2026-09-22T16:18:04Z' WHERE id = ?1",
                [id],
            )
            .unwrap();
    }

    fn add(&self, id: i64, name: &str, body: Option<&[u8]>, platform: Option<&str>) {
        let path = self.root.join(name);
        if let Some(body) = body {
            std::fs::write(&path, body).unwrap();
        }
        let conn = rusqlite::Connection::open(&self.db).unwrap();
        conn.execute("INSERT INTO archives(id,source_folder_id,relative_path,absolute_path_cached,file_name_cached,archive_kind,display_name,normalized_name,first_seen_at,last_seen_at,created_at,updated_at) VALUES(?1,1,?2,?3,?2,'direct_game_image',?4,?4,'now','now','now','now')", rusqlite::params![id,name.as_bytes(),path.as_os_str().as_bytes(),name]).unwrap();
        if let Some(platform) = platform {
            conn.execute("INSERT INTO platform_assignments(archive_id,platform,source,is_current,assigned_at) VALUES(?1,?2,'manual',1,'now')", rusqlite::params![id,platform]).unwrap();
        }
    }
    fn resolved(&self) -> ResolvedCatalogue {
        // Use the real resolver and an unbound imported catalogue.
        let mut registry = DatSourceRegistry::default();
        registry
            .add(DatSourceEntry::new(
                "synthetic".into(),
                "Synthetic TOSEC".into(),
                self.dat.clone(),
                DatSourceKind::File,
            ))
            .unwrap();
        resolve_catalogue(
            &CatalogueRef::local("synthetic"),
            CatalogueInventoryInputs {
                local_registry: &registry,
                managed_sources: &Default::default(),
                managed_root: self.dir.path(),
                limits: DatLimits::default(),
            },
        )
        .unwrap()
    }
    fn preview(&self) -> VerificationPreview {
        preview_library_verification(self.resolved(), self.db.clone(), "ZX Spectrum".into(), None)
            .unwrap()
    }
    fn run(&self) -> VerificationTotals {
        self.preview()
            .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
            .unwrap()
    }
    fn zip_stored(&self, name: &str, member: &str, body: &[u8]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(self.root.join(name)).unwrap());
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file(member, stored).unwrap();
        zip.write_all(body).unwrap();
        zip.finish().unwrap();
    }
    fn zip(&self, name: &str, member: &str, body: &[u8]) {
        let file = std::fs::File::create(self.root.join(name)).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file(member, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(body).unwrap();
        zip.finish().unwrap();
    }
}
#[test]
fn spectrum_exact_and_genuine_negative_are_content_verified() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.add(2, "b.tap", Some(b"different tape"), Some("ZX Spectrum"));
    let t = f.run();
    assert_eq!(
        (t.verified, t.no_match, t.not_checked, t.saved),
        (1, 1, 0, 2)
    );
}
#[test]
fn preview_excludes_cross_platform_unknown_missing_and_other_representations() {
    let f = Fixture::new();
    for (id, name, platform) in [
        (1, "a.tap", Some("ZX Spectrum")),
        (2, "b.tap", Some("Game Boy")),
        (3, "c.tap", None),
        (4, "d.tzx", Some("ZX Spectrum")),
    ] {
        f.add(id, name, Some(b"matching synthetic tape"), platform);
    }
    f.add(5, "missing.tap", None, Some("ZX Spectrum"));
    let p = f.preview();
    assert_eq!(
        (
            p.selected_games,
            p.eligible_games,
            p.exclusions.len(),
            p.wrong_system,
            p.unknown_system
        ),
        (3, 1, 2, 1, 1)
    );
    let t = p
        .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
        .unwrap();
    assert_eq!((t.verified, t.not_checked, t.saved), (1, 2, 1));
    let db = Database::open_read_only(&f.db).unwrap();
    for id in [2, 3, 4, 5] {
        assert!(db.library_dat_identities_for_item(id).unwrap().is_empty());
    }
}
#[test]
fn archive_matching_corrupt_and_wrong_representation() {
    let f = Fixture::new();
    for (id, name) in [
        (1, "good.zip"),
        (2, "bad.zip"),
        (3, "other.zip"),
        (4, "negative.zip"),
    ] {
        f.add(id, name, Some(b"corrupt"), Some("ZX Spectrum"));
    }
    f.zip("good.zip", "game.tap", b"matching synthetic tape");
    f.zip("other.zip", "game.tzx", b"another representation");
    f.zip("negative.zip", "game.tap", b"genuine negative");
    let t = f.run();
    assert_eq!((t.verified, t.no_match, t.not_checked), (1, 1, 2));
    assert_eq!(t.unchecked.len(), 2);
    // A file that is not a zip at all has no list of contents: it is said
    // to be incomplete, in those words, not as one vague sentence.
    assert!(
        t.unchecked
            .iter()
            .any(|item| item.reason == super::INCOMPLETE_DOWNLOAD),
        "{:?}",
        t.unchecked
            .iter()
            .map(|item| &item.reason)
            .collect::<Vec<_>>()
    );
    assert_eq!(t.catalogue_sha256, digest(&f.dat).unwrap());
    let db = Database::open_read_only(&f.db).unwrap();
    assert!(
        db.library_dat_identities_for_item(1).unwrap()[0]
            .archive_member
            .is_some()
    );
}
#[test]
fn changed_dat_cannot_use_stale_approval() {
    let mut f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    let p = f.preview();
    f.write_dat("Nintendo - Game Boy");
    assert!(
        p.execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
            .is_err()
    );
    assert!(
        Database::open_read_only(&f.db)
            .unwrap()
            .library_dat_identities_for_item(1)
            .unwrap()
            .is_empty()
    );
}
#[test]
fn changed_membership_cannot_use_stale_approval() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    let p = f.preview();
    f.add(2, "b.tap", Some(b"extra"), Some("ZX Spectrum"));
    assert!(
        p.execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
            .is_err()
    );
}
/// A game whose record changed, moved to another system or left the library
/// between the check and the save is given no result, and nothing is saved.
/// The save's own check inside its write transaction is the only one: this
/// fails if that check goes.
#[test]
fn a_game_that_changed_moved_or_left_after_the_check_gets_no_result() {
    let changes: [(&str, &str); 3] = [
        (
            "moved to another system",
            "UPDATE platform_assignments SET platform = 'Amiga' WHERE archive_id = 1",
        ),
        (
            "changed its recorded place",
            "UPDATE archives SET absolute_path_cached = CAST('/elsewhere/a.tap' AS BLOB) WHERE id = 1",
        ),
        (
            "left the library",
            "DELETE FROM platform_assignments WHERE archive_id = 1; DELETE FROM archives WHERE id = 1",
        ),
    ];
    for (what, change) in changes {
        let f = Fixture::new();
        f.add(
            1,
            "a.tap",
            Some(b"matching synthetic tape"),
            Some("ZX Spectrum"),
        );
        f.add(2, "keep.tap", Some(b"other"), Some("ZX Spectrum"));
        let preview = f.preview();
        rusqlite::Connection::open(&f.db)
            .unwrap()
            .execute_batch(change)
            .unwrap();
        let refusal = preview
            .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
            .expect_err(what);
        assert!(
            refusal.contains("Library membership changed"),
            "{what}: {refusal}"
        );
        let db = Database::open_or_create(&f.db).unwrap();
        for id in [1, 2] {
            assert!(
                db.library_dat_identities_for_item(id).unwrap().is_empty(),
                "{what}: game {id} was given a result"
            );
        }
    }
}
/// A check of chosen games compares exactly the games it saves: a change to
/// a game outside them does not refuse the save, a saved game that was removed
/// and re-created under a new id, or whose place another game came to share,
/// does.
#[test]
fn a_save_of_chosen_games_compares_only_the_games_it_saves() {
    let rows_preview = |f: &Fixture| {
        let rows = Database::open_read_only(&f.db)
            .unwrap()
            .load_archives()
            .unwrap();
        let view = LibraryView::new(rows);
        let chosen: BTreeMap<i64, PathBuf> = [(1, f.root.join("a.tap"))].into_iter().collect();
        preview_rows_verification_in(
            f.resolved(),
            f.db.clone(),
            "ZX Spectrum".into(),
            chosen,
            BTreeSet::new(),
            &view,
        )
        .unwrap()
    };
    let fixture = || {
        let f = Fixture::new();
        f.add(
            1,
            "a.tap",
            Some(b"matching synthetic tape"),
            Some("ZX Spectrum"),
        );
        f.add(2, "b.tap", Some(b"other"), Some("ZX Spectrum"));
        f
    };
    let sql = |f: &Fixture, text: &str| {
        rusqlite::Connection::open(&f.db)
            .unwrap()
            .execute_batch(text)
            .unwrap();
    };
    let run = |preview: VerificationPreview| {
        preview.execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
    };

    // A game outside the saved ones moves to another system: saved as usual.
    let f = fixture();
    let preview = rows_preview(&f);
    sql(
        &f,
        "UPDATE platform_assignments SET platform = 'Amiga' WHERE archive_id = 2",
    );
    let totals = run(preview).expect("a change outside the saved games must not refuse the save");
    assert_eq!(totals.saved, 1);
    assert_eq!(
        Database::open_or_create(&f.db)
            .unwrap()
            .library_dat_identities_for_item(1)
            .unwrap()
            .len(),
        1
    );

    // A saved game removed and created again under a new id: refused.
    let f = fixture();
    let preview = rows_preview(&f);
    sql(
        &f,
        "DELETE FROM platform_assignments WHERE archive_id = 1; DELETE FROM archives WHERE id = 1",
    );
    f.add(7, "a.tap", None, Some("ZX Spectrum"));
    let refusal = run(preview).unwrap_err();
    assert!(refusal.contains("Library membership changed"), "{refusal}");
    assert!(
        Database::open_or_create(&f.db)
            .unwrap()
            .library_dat_identities_for_item(7)
            .unwrap()
            .is_empty()
    );

    // A saved game moved to another system, or its recorded place changed
    // (same id): refused, and nothing is saved.
    for change in [
        "UPDATE platform_assignments SET platform = 'Amiga' WHERE archive_id = 1",
        "UPDATE archives SET absolute_path_cached = CAST('/elsewhere/a.tap' AS BLOB) WHERE id = 1",
    ] {
        let f = fixture();
        let preview = rows_preview(&f);
        sql(&f, change);
        let refusal = run(preview).unwrap_err();
        assert!(
            refusal.contains("Library membership changed"),
            "{change}: {refusal}"
        );
        assert!(
            Database::open_or_create(&f.db)
                .unwrap()
                .library_dat_identities_for_item(1)
                .unwrap()
                .is_empty(),
            "{change}"
        );
    }

    // Another game comes to share a saved game's place: refused.
    let f = fixture();
    let preview = rows_preview(&f);
    sql(
        &f,
        "INSERT INTO archives(id,source_folder_id,relative_path,absolute_path_cached,file_name_cached,archive_kind,display_name,normalized_name,first_seen_at,last_seen_at,created_at,updated_at) \
         SELECT 8,source_folder_id,CAST('dup.tap' AS BLOB),absolute_path_cached,file_name_cached,archive_kind,display_name,'dup',first_seen_at,last_seen_at,created_at,updated_at FROM archives WHERE id = 1",
    );
    let refusal = run(preview).unwrap_err();
    assert!(refusal.contains("Library membership changed"), "{refusal}");
}
#[test]
fn changed_rom_cannot_use_stale_approval() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    let p = f.preview();
    std::fs::write(f.root.join("a.tap"), b"changed").unwrap();
    assert!(
        p.execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
            .is_err()
    );
}
#[test]
fn changed_dat_during_hashing_prevents_writes() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    let p = f.preview();
    let result = p.execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {
        std::fs::write(&f.dat, b"changed").unwrap();
    });
    assert!(result.is_err());
    assert!(
        Database::open_read_only(&f.db)
            .unwrap()
            .library_dat_identities_for_item(1)
            .unwrap()
            .is_empty()
    );
}
#[test]
fn cancellation_prevents_writes() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    assert!(
        f.preview()
            .execute(&TrustedRoots::none(), &AtomicBool::new(true), &|_| {})
            .is_err()
    );
}
#[test]
fn wrong_catalogue_platform_fails_closed() {
    let f = Fixture::new();
    assert!(
        preview_library_verification(f.resolved(), f.db.clone(), "Game Boy".into(), None).is_err()
    );
}
#[test]
fn unavailable_database_never_falls_back_to_folder_walk() {
    let f = Fixture::new();
    assert!(
        preview_library_verification(
            f.resolved(),
            f.dir.path().join("missing.sqlite3"),
            "ZX Spectrum".into(),
            None
        )
        .is_err()
    );
}
#[test]
fn collection_bounds_the_population() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    let p = preview_library_verification(
        f.resolved(),
        f.db.clone(),
        "ZX Spectrum".into(),
        Some(f.root.join("subfolder")),
    )
    .unwrap();
    assert_eq!(
        (p.selected_games, p.eligible_games, p.outside_collection),
        (0, 0, 1)
    );
}
#[test]
fn duplicate_paths_are_excluded_even_across_platforms() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.add(2, "shadow.tap", None, Some("Game Boy"));
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute(
            "UPDATE archives SET absolute_path_cached=?1 WHERE id=2",
            [f.root.join("a.tap").as_os_str().as_bytes()],
        )
        .unwrap();
    let p = f.preview();
    assert_eq!(p.eligible_games, 0);
    assert!(p.exclusions[0].reason.contains("Ambiguous"));
}

#[test]
fn corrupt_archive_preserves_prior_verified_member_evidence() {
    let f = Fixture::new();
    f.add(1, "a.zip", Some(b"placeholder"), Some("ZX Spectrum"));
    f.zip("a.zip", "game.tap", b"matching synthetic tape");
    assert_eq!(f.run().verified, 1);
    let before = Database::open_read_only(&f.db)
        .unwrap()
        .library_dat_identities_for_item(1)
        .unwrap();
    std::fs::write(f.root.join("a.zip"), b"broken ZIP").unwrap();
    let t = f.run();
    assert_eq!(
        (t.verified, t.no_match, t.not_checked, t.protected_prior),
        (0, 0, 1, 1)
    );
    let after = Database::open_read_only(&f.db)
        .unwrap()
        .library_dat_identities_for_item(1)
        .unwrap();
    assert_eq!(before, after);
}
#[test]
fn an_archive_with_too_many_files_says_so_with_the_number() {
    let f = Fixture::new();
    f.add(1, "a.zip", Some(b"placeholder"), Some("ZX Spectrum"));
    let names: Vec<String> = (0..4_097).map(|n| format!("{n}.tap")).collect();
    let members: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
    f.zip_members("a.zip", &members);
    let t = f.run();
    assert_eq!((t.verified, t.no_match, t.not_checked), (0, 0, 1));
    assert_eq!(
        t.unchecked[0].reason,
        "The archive holds more files than EmuWiz can check. The most it can check is 4,096."
    );
}
#[test]
fn incomplete_nested_archive_is_not_a_definitive_negative() {
    let f = Fixture::new();
    f.add(1, "a.zip", Some(b"placeholder"), Some("ZX Spectrum"));
    f.zip("a.zip", "nested.zip", b"not inspected recursively");
    let t = f.run();
    assert_eq!((t.verified, t.no_match, t.not_checked), (0, 0, 1));
}
#[test]
fn membership_change_during_hashing_prevents_transactional_save() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    let p = f.preview();
    let changed = AtomicBool::new(false);
    let result = p.execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {
        if !changed.swap(true, Ordering::Relaxed) {
            let conn = rusqlite::Connection::open(&f.db).unwrap();
            conn.execute(
                "UPDATE platform_assignments SET platform='Game Boy' WHERE archive_id=1",
                [],
            )
            .unwrap();
        }
    });
    assert!(result.is_err());
    assert!(
        Database::open_read_only(&f.db)
            .unwrap()
            .library_dat_identities_for_item(1)
            .unwrap()
            .is_empty()
    );
}
fn other_tables(db: &Path) -> BTreeMap<String, Vec<String>> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let names:Vec<String>=conn.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT IN ('library_dat_identities', 'library_dat_identity_history', 'dat_recheck_attempts', 'dat_expected_entries', 'dat_expected_inventory_meta') ORDER BY name").unwrap().query_map([],|r|r.get(0)).unwrap().collect::<Result<_,_>>().unwrap();
    names
        .into_iter()
        .map(|name| {
            let mut stmt = conn
                .prepare(&format!("SELECT * FROM \"{}\"", name.replace('"', "\"\"")))
                .unwrap();
            let n = stmt.column_count();
            let mut data: Vec<String> = stmt
                .query_map([], |row| {
                    Ok(format!(
                        "{:?}",
                        (0..n)
                            .map(|i| row.get::<_, rusqlite::types::Value>(i).unwrap())
                            .collect::<Vec<_>>()
                    ))
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            data.sort();
            (name, data)
        })
        .collect()
}
#[test]
fn verification_changes_no_unrelated_database_tables_or_roms() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    let before = other_tables(&f.db);
    let dat = std::fs::read(&f.dat).unwrap();
    f.run();
    assert_eq!(before, other_tables(&f.db));
    assert_eq!(dat, std::fs::read(&f.dat).unwrap());
    assert_eq!(
        std::fs::read(f.root.join("a.tap")).unwrap(),
        b"matching synthetic tape"
    );
}

#[test]
fn corrupt_zip_member_counts_one_error_and_cannot_be_negative() {
    let f = Fixture::new();
    f.add(1, "crc.zip", Some(b"placeholder"), Some("ZX Spectrum"));
    let file = std::fs::File::create(f.root.join("crc.zip")).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    zip.start_file(
        "game.tap",
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
    )
    .unwrap();
    zip.write_all(b"matching synthetic tape").unwrap();
    zip.finish().unwrap();
    let mut bytes = std::fs::read(f.root.join("crc.zip")).unwrap();
    let pos = bytes
        .windows(23)
        .position(|b| b == b"matching synthetic tape")
        .unwrap();
    bytes[pos] ^= 1;
    std::fs::write(f.root.join("crc.zip"), bytes).unwrap();
    let t = f.run();
    assert_eq!(
        (t.verified, t.no_match, t.not_checked, t.errors),
        (0, 0, 1, 1)
    );
}
#[test]
fn unreadable_permissions_are_excluded_in_preview() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    f.add(
        1,
        "locked.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    std::fs::set_permissions(
        f.root.join("locked.tap"),
        std::fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    let p = f.preview();
    assert_eq!(p.eligible_games, 0);
    assert!(p.exclusions[0].reason.contains("Unreadable"));
}
#[test]
fn saved_evidence_is_bound_to_the_confirmed_catalogue_hash() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    let p = f.preview();
    let expected = p.sha256.clone();
    p.execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
        .unwrap();
    let saved = Database::open_read_only(&f.db)
        .unwrap()
        .library_dat_identities_for_item(1)
        .unwrap();
    assert_eq!(
        saved[0].source.catalogue_sha256.as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(saved[0].source.dat_path, f.dat.to_string_lossy());
    let database = Database::open_read_only(&f.db).unwrap();
    assert_eq!(
        database.expected_dat_inventory_sha256("synthetic").unwrap(),
        Some(expected)
    );
    assert_eq!(database.expected_dat_entry_count("synthetic").unwrap(), 1);
}

#[test]
fn incomplete_catalogue_hash_coverage_withholds_negatives_but_keeps_exact_matches() {
    let f = Fixture::new();
    f.add(
        1,
        "exact.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.add(
        2,
        "unknown.tap",
        Some(b"cannot rule out unsupported hash entry"),
        Some("ZX Spectrum"),
    );
    let text = std::fs::read_to_string(&f.dat).unwrap().replace(
        "</datafile>",
        &format!(
            "<game name=\"SHA256 only\"><rom name=\"other.tap\" sha256=\"{}\"/></game></datafile>",
            "0".repeat(64)
        ),
    );
    std::fs::write(&f.dat, text).unwrap();
    let p = f.preview();
    assert!(p.formats.contains("tap"));
    assert!(!p.negative_formats.contains("tap"));
    let t = p
        .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
        .unwrap();
    assert_eq!(
        (t.verified, t.no_match, t.not_checked, t.saved),
        (1, 0, 1, 1)
    );
}

#[test]
fn exact_hash_collision_is_ambiguous_and_counted_once() {
    let f = Fixture::new();
    f.add(
        1,
        "exact.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    let text = std::fs::read_to_string(&f.dat).unwrap();
    let start = text.find("<game ").unwrap();
    let game = text[start..text.find("</datafile>").unwrap()].replace("Synthetic", "Twin");
    std::fs::write(
        &f.dat,
        text.replace("</datafile>", &format!("{game}</datafile>")),
    )
    .unwrap();
    let t = f.run();
    assert_eq!(
        (t.verified, t.no_match, t.ambiguous, t.not_checked, t.saved),
        (0, 0, 1, 0, 1)
    );
}
#[test]
fn complete_negative_zip_with_ancillary_content_remains_a_genuine_negative() {
    let f = Fixture::new();
    f.add(1, "a.zip", Some(b"placeholder"), Some("ZX Spectrum"));
    let file = std::fs::File::create(f.root.join("a.zip")).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    for (name, body) in [
        ("game.tap", b"genuine negative".as_slice()),
        ("readme.txt", b"ancillary text".as_slice()),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(body).unwrap();
    }
    zip.finish().unwrap();
    let t = f.run();
    assert_eq!((t.verified, t.no_match, t.not_checked), (0, 1, 0));
}

#[test]
fn ambiguous_archive_member_is_not_a_definitive_negative_for_its_parent() {
    let f = Fixture::new();
    f.add(1, "a.zip", Some(b"placeholder"), Some("ZX Spectrum"));
    f.zip("a.zip", "game.tap", b"matching synthetic tape");
    let text = std::fs::read_to_string(&f.dat).unwrap();
    let start = text.find("<game ").unwrap();
    let game = text[start..text.find("</datafile>").unwrap()].replace("Synthetic", "Twin");
    std::fs::write(
        &f.dat,
        text.replace("</datafile>", &format!("{game}</datafile>")),
    )
    .unwrap();
    let t = f.run();
    assert_eq!((t.verified, t.no_match, t.not_checked), (0, 0, 1));
}
#[test]
fn partial_multirom_archive_is_not_a_definitive_negative_for_its_parent() {
    let f = Fixture::new();
    f.add(1, "a.zip", Some(b"placeholder"), Some("ZX Spectrum"));
    f.zip("a.zip", "game.tap", b"matching synthetic tape");
    let text = std::fs::read_to_string(&f.dat).unwrap().replace(
        "</game>",
        &format!(
            "<rom name=\"missing.tap\" sha1=\"{}\"/></game>",
            "1".repeat(40)
        ),
    );
    std::fs::write(&f.dat, text).unwrap();
    let t = f.run();
    assert_eq!((t.verified, t.no_match, t.not_checked), (0, 0, 1));
}

#[test]
fn scoped_persistence_refuses_an_outcome_from_different_catalogue_bytes() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    let preview = f.preview();
    let mut request = preview.request.clone();
    // A preview uses '/' only with explicit targets. Bound this synthetic
    // fixture's root as well, so even a target-selection regression stays local.
    request.scan_root = f.root.clone();
    let targets = AuditTargets::Catalogue(CatalogueAuditTargets {
        files: preview.scope.eligible.keys().cloned().collect(),
        catalogue_rows: preview.eligible_games,
        ..Default::default()
    });
    let mut outcome = run_dat_audit_with_targets(
        &request,
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        &|_| {},
        AuditCacheConfig::Disabled,
        &targets,
    )
    .unwrap();
    outcome.catalogue_sha256 = Some("f".repeat(64));
    let mut database = Database::open_or_create(&f.db).unwrap();
    assert!(
        database
            .persist_scoped_library_dat_verification(&outcome, &preview.scope)
            .is_err()
    );
    assert!(
        database
            .library_dat_identities_for_item(1)
            .unwrap()
            .is_empty()
    );
    assert_eq!(database.expected_dat_entry_count("synthetic").unwrap(), 0);
}

/// While it holds the library's write lock the save asks only which games
/// the library has, where they are and which system each belongs to. It
/// reads no saved identity report for that: with one in place that the
/// whole-library reader cannot take, a library that changed since the
/// preview is still refused, in the same words.
#[test]
fn a_changed_library_is_refused_by_the_save_without_reading_saved_reports() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    let preview = f.preview();
    let mut request = preview.request.clone();
    request.scan_root = f.root.clone();
    let targets = AuditTargets::Catalogue(CatalogueAuditTargets {
        files: preview.scope.eligible.keys().cloned().collect(),
        catalogue_rows: preview.eligible_games,
        ..Default::default()
    });
    let outcome = run_dat_audit_with_targets(
        &request,
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        &|_| {},
        AuditCacheConfig::Disabled,
        &targets,
    )
    .unwrap();
    {
        // The short list answers the membership question as the whole one does.
        let database = Database::open_or_create(&f.db).unwrap();
        assert_eq!(
            membership(&database.load_archives_without_reports().unwrap()),
            membership(&database.load_archives().unwrap())
        );
    }

    // Text where a report's bytes belong: the whole-library reader fails on it.
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute(
            "UPDATE archives SET identity_report_json = 'not a saved report' WHERE id = 1",
            [],
        )
        .unwrap();
    f.add(2, "b.tap", Some(b"extra"), Some("ZX Spectrum"));
    let mut database = Database::open_or_create(&f.db).unwrap();
    assert!(database.load_archives().is_err());

    let refusal = database
        .persist_scoped_library_dat_verification(&outcome, &preview.scope)
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains(
            "Library membership changed. Preview again; no verification results were saved."
        ),
        "{refusal}"
    );
    assert!(
        database
            .library_dat_identities_for_item(1)
            .unwrap()
            .is_empty()
    );
    assert_eq!(database.expected_dat_entry_count("synthetic").unwrap(), 0);
}

/// A CUE disc is one library row; its track files are not rows. Confirming a
/// verification must still hash the tracks so the whole disc can be judged,
/// without counting or saving the tracks as games of their own.
#[test]
fn a_cue_disc_is_verified_with_its_untracked_track_files() {
    let (name_1, name_2) = ("Track 01 ; $.bin", "Track 02 audio.bin");
    let (f, cue, [track_1, track_2]) = cue_fixture([name_1, name_2]);
    let preview = |f: &Fixture| {
        preview_library_verification(f.resolved(), f.db.clone(), "PSX".into(), None).unwrap()
    };
    let run = |preview: VerificationPreview| {
        preview.execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
    };
    let archive_count = |f: &Fixture| -> i64 {
        rusqlite::Connection::open(&f.db)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM archives", [], |row| row.get(0))
            .unwrap()
    };

    // The preview accounts for the whole disc's bytes, still one game.
    assert!(cue_launch_content(&f).has_runnable_path());
    let p = preview(&f);
    assert_eq!(p.eligible_games, 1);
    assert_eq!(
        p.bytes,
        (cue.len() + track_1.len() + track_2.len()) as u64,
        "the sheet and both track files"
    );
    let totals = run(p).unwrap();
    assert_eq!(
        (
            totals.verified,
            totals.no_match,
            totals.ambiguous,
            totals.saved
        ),
        (1, 0, 0, 1),
        "{totals:?}"
    );
    assert_eq!(archive_count(&f), 1, "tracks are never catalogued as games");

    // A track changed after Preview invalidates the approval.
    let stale = preview(&f);
    std::fs::write(f.root.join(name_2), vec![9u8; 2352 * 2]).unwrap();
    let refused = run(stale).unwrap_err();
    assert!(refused.contains("changed after preview"), "{refused}");

    // A wrong track after a fresh preview is not Verified, and the stored
    // reason names the file instead of hiding it.
    let totals = run(preview(&f)).unwrap();
    assert_eq!(totals.verified, 0, "{totals:?}");
    // Structurally valid media remains launchable even when its hashes differ.
    assert!(cue_launch_content(&f).has_runnable_path());
    let facts: Vec<u8> = rusqlite::Connection::open(&f.db)
        .unwrap()
        .query_row(
            "SELECT facts_json FROM library_dat_identities WHERE archive_id = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let facts = String::from_utf8_lossy(&facts);
    assert!(
        !facts.contains("verified_single_match"),
        "a changed track must not leave the disc verified"
    );
    assert!(facts.contains(name_2), "{facts}");
    assert!(
        facts.contains("differing or unrecognised on disc"),
        "{facts}"
    );
    assert!(archive_count(&f) == 1);
}

fn cue_fixture(names: [&str; 2]) -> (Fixture, String, [Vec<u8>; 2]) {
    use sha1::{Digest, Sha1};
    let sha1 = |bytes: &[u8]| -> String {
        Sha1::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    let f = Fixture::new();
    let [name_1, name_2] = names;
    let cue = format!(
        "FILE \"{name_1}\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\nFILE \"{name_2}\" BINARY\n  TRACK 02 AUDIO\n    INDEX 01 00:00:00\n"
    );
    let (track_1, track_2) = (vec![1u8; 2352 * 3], vec![2u8; 2352 * 2]);
    std::fs::write(
        &f.dat,
        format!(
            "<datafile><header><name>Sony - PlayStation</name><description>Sony - PlayStation</description><version>synthetic-1</version><author>redump.org</author></header><game name=\"Synthetic Disc (USA)\"><rom name=\"Synthetic Disc.cue\" size=\"{}\" sha1=\"{}\"/><rom name=\"{name_1}\" size=\"{}\" sha1=\"{}\"/><rom name=\"{name_2}\" size=\"{}\" sha1=\"{}\"/></game></datafile>",
            cue.len(),
            sha1(cue.as_bytes()),
            track_1.len(),
            sha1(&track_1),
            track_2.len(),
            sha1(&track_2),
        ),
    )
    .unwrap();
    f.add(1, "Synthetic Disc.cue", Some(cue.as_bytes()), Some("PSX"));
    for (name, bytes) in [(name_1, &track_1), (name_2, &track_2)] {
        std::fs::create_dir_all(f.root.join(name).parent().unwrap()).unwrap();
        std::fs::write(f.root.join(name), bytes).unwrap();
    }
    (f, cue, [track_1, track_2])
}

fn cue_preview(f: &Fixture) -> VerificationPreview {
    preview_library_verification(f.resolved(), f.db.clone(), "PSX".into(), None).unwrap()
}
fn cue_run(f: &Fixture) -> VerificationTotals {
    cue_preview(f)
        .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
        .unwrap()
}
fn cue_identity(
    f: &Fixture,
) -> super::super::library_identity_summary::PersistedLibraryDatIdentity {
    Database::open_read_only(&f.db)
        .unwrap()
        .library_dat_identity_for_item(1, "synthetic")
        .unwrap()
        .unwrap()
}

#[test]
fn cue_verification_hashes_only_required_files_with_plain_and_tricky_names() {
    for names in [
        ["Track01.bin", "Track02.bin"],
        ["Track 01 ; $.bin", "音声 ' (02) [x].BIN"],
        ["./Track01.bin", "./sub dir/Track02.bin"],
    ] {
        let (f, _, _) = cue_fixture(names);
        std::fs::write(f.root.join("unrelated.bin"), b"not a disc member").unwrap();
        let p = cue_preview(&f);
        assert_eq!(p.targets.files.len(), 3);
        assert_eq!(p.targets.companion_files, 2);
        let hashed = std::sync::Mutex::new(Vec::new());
        let t = p
            .execute(
                &TrustedRoots::none(),
                &AtomicBool::new(false),
                &|progress| {
                    if let DatAuditProgress::Hashing { file_name, .. } = progress {
                        hashed.lock().unwrap().push(file_name);
                    }
                },
            )
            .unwrap();
        assert_eq!((t.verified, t.saved, t.errors), (1, 1, 0), "{t:?}");
        assert_eq!(hashed.lock().unwrap().len(), 3);
        assert!(
            !hashed
                .lock()
                .unwrap()
                .iter()
                .any(|name| name == "unrelated.bin")
        );
        let verified = cue_identity(&f);
        assert_eq!(verified.disc_members.len(), 3);
        assert_eq!(
            verified.disc_member_hashes.len(),
            3,
            "every file of the disc keeps its audited hashes for a later recheck"
        );
        assert_eq!((cue_run(&f).verified, cue_run(&f).saved), (1, 1));
    }
}

#[test]
fn native_cue_verification_survives_unchanged_production_rescans() {
    let (f, _, _) = cue_fixture(["Track01.bin", "Track02.bin"]);
    assert_eq!(cue_run(&f).verified, 1);
    let config = crate::Config {
        configured_source_roots: Some(vec![f.root.clone()]),
        source_folders: vec![f.root.clone()],
        mount_root: f.dir.path().join("mount"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    let mut database = Database::open_or_create(&f.db).unwrap();
    for _ in 0..2 {
        crate::scan_and_persist(&mut database, &config, "native-cue-rescan").unwrap();
        assert_eq!(database.load_archives().unwrap().len(), 1);
        assert_eq!(
            database.library_dat_states().unwrap().get(&1),
            Some(&crate::LibraryDatState::Verified)
        );
        assert!(cue_identity(&f).disc_members_unchanged());
    }
    assert_eq!(cue_run(&f).verified, 1);
}

#[test]
fn missing_or_unsafe_cue_companions_cannot_verify_the_disc() {
    use std::os::unix::fs::symlink;
    for defect in [
        "missing",
        "directory",
        "escape-symlink",
        "parent",
        "absolute",
    ] {
        let (f, cue, tracks) = cue_fixture(["Track01.bin", "Track02.bin"]);
        let track = f.root.join("Track02.bin");
        std::fs::remove_file(&track).unwrap();
        let outside = f.dir.path().join("outside.bin");
        std::fs::write(&outside, &tracks[1]).unwrap();
        match defect {
            "directory" => std::fs::create_dir(&track).unwrap(),
            "escape-symlink" => symlink(&outside, &track).unwrap(),
            "parent" | "absolute" => {
                let reference = if defect == "parent" {
                    "../outside.bin".into()
                } else {
                    outside.to_string_lossy().into_owned()
                };
                let changed = cue.replace("Track02.bin", &reference);
                std::fs::write(f.root.join("Synthetic Disc.cue"), &changed).unwrap();
                // Keep the sheet itself an exact hash match: only the unsafe
                // companion reference may prevent whole-disc verification.
                let record = |body: &str| {
                    format!(
                        "size=\"{}\" sha1=\"{}\"",
                        body.len(),
                        hex(&sha1::Sha1::digest(body.as_bytes()))
                    )
                };
                let dat = std::fs::read_to_string(&f.dat).unwrap();
                std::fs::write(&f.dat, dat.replace(&record(&cue), &record(&changed))).unwrap();
            }
            _ => {}
        }
        let p = cue_preview(&f);
        assert!(!p.targets.files.contains(&outside));
        let t = cue_run(&f);
        assert_eq!(t.verified, 0, "{defect}: {t:?}");
        assert!(
            !matches!(
                cue_identity(&f).verification_state,
                DatVerificationState::VerifiedSingleMatch { .. }
            ),
            "{defect}"
        );
    }
}

#[test]
fn cue_companion_changes_before_or_during_hashing_refuse_the_save() {
    for change in ["remove", "replace-symlink", "during-hashing"] {
        let (f, _, tracks) = cue_fixture(["Track01.bin", "Track02.bin"]);
        let p = cue_preview(&f);
        let track = f.root.join("Track02.bin");
        match change {
            "remove" => std::fs::remove_file(&track).unwrap(),
            "replace-symlink" => {
                let outside = f.dir.path().join("outside.bin");
                std::fs::write(&outside, &tracks[1]).unwrap();
                std::fs::remove_file(&track).unwrap();
                std::os::unix::fs::symlink(outside, &track).unwrap();
            }
            _ => {}
        }
        let error = p
            .execute(
                &TrustedRoots::none(),
                &AtomicBool::new(false),
                &|progress| {
                    if change == "during-hashing"
                        && matches!(progress, DatAuditProgress::Comparing { .. })
                    {
                        std::fs::write(&track, vec![9u8; tracks[1].len()]).unwrap();
                    }
                },
            )
            .unwrap_err();
        assert!(error.contains("changed after preview"), "{change}: {error}");
        assert!(
            Database::open_read_only(&f.db)
                .unwrap()
                .library_dat_identities_for_item(1)
                .unwrap()
                .is_empty()
        );
    }
}

fn cue_launch_content(f: &Fixture) -> crate::launch::planning::LaunchContentRef {
    let path = f.root.join("Synthetic Disc.cue");
    let archive = crate::Archive {
        identity: crate::ArchiveIdentity::from_path(
            &path,
            f.root.clone(),
            Some(&std::fs::metadata(&path).unwrap()),
        ),
        path,
        kind: crate::ArchiveKind::DirectGameImage,
        health: crate::ArchiveHealth::Pending,
    };
    let record = crate::ArchiveRecord::new(
        crate::MountPlan::new(archive, f.dir.path().join("mount")),
        crate::MountState::NotMountable,
        crate::ArchiveMetadata::empty(),
        crate::ArchiveHealth::Pending,
    );
    crate::launch::evidence_bridge::launch_content_ref_from_archive_record(&record, None)
}

// Issue #279: saved evidence written before the audit-bound proof fields
// (`audit_file`, `source.catalogue_sha256`) were mandatory never counts as
// current. These pin what an explicit, confirmed re-verification does to it.
impl Fixture {
    fn configured(
        &self,
    ) -> std::collections::HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>
    {
        let mut registry = DatSourceRegistry::default();
        registry
            .add(DatSourceEntry::new(
                "synthetic".into(),
                "Synthetic TOSEC".into(),
                self.dat.clone(),
                DatSourceKind::File,
            ))
            .unwrap();
        crate::dat::configured_catalogues::configured_catalogues(CatalogueInventoryInputs {
            local_registry: &registry,
            managed_sources: &Default::default(),
            managed_root: self.dir.path(),
            limits: DatLimits::default(),
        })
    }
    /// Rewrites every saved row as a pre-proof legacy row: the verdict, hashes
    /// and source stay; only the two proof fields are removed.
    fn strip_proof(&self) {
        let conn = rusqlite::Connection::open(&self.db).unwrap();
        let rows: Vec<(i64, Vec<u8>)> = conn
            .prepare("SELECT archive_id, facts_json FROM library_dat_identities")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(!rows.is_empty());
        for (id, bytes) in rows {
            let mut v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let object = v.as_object_mut().unwrap();
            object.remove("audit_file");
            object["source"]
                .as_object_mut()
                .unwrap()
                .remove("catalogue_sha256");
            conn.execute(
                "UPDATE library_dat_identities SET facts_json = ?1, audited_at = '2026-10-08T00:00:00Z' WHERE archive_id = ?2",
                rusqlite::params![serde_json::to_vec(&v).unwrap(), id],
            )
            .unwrap();
        }
    }
    /// Records each existing file's size on its row, as a scan does; the
    /// current-evidence filter compares it with the audited size.
    fn sized(&self) {
        let conn = rusqlite::Connection::open(&self.db).unwrap();
        let rows: Vec<(i64, Vec<u8>)> = conn
            .prepare("SELECT id, absolute_path_cached FROM archives")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for (id, path) in rows {
            let path = std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&path));
            if let Some(metadata) = std::fs::metadata(&path).ok().filter(|m| m.is_file()) {
                conn.execute(
                    "UPDATE archives SET size_bytes = ?1 WHERE id = ?2 AND size_bytes IS NOT ?1",
                    rusqlite::params![metadata.len() as i64, id],
                )
                .unwrap();
            }
        }
    }
    fn evidence(&self) -> crate::database::CurrentLibraryDatEvidence {
        self.sized();
        Database::open_read_only(&self.db)
            .unwrap()
            .current_library_dat_evidence(&self.configured())
            .unwrap()
    }
    fn facts(&self, id: i64) -> serde_json::Value {
        let conn = rusqlite::Connection::open(&self.db).unwrap();
        let bytes: Vec<u8> = conn
            .query_row(
                "SELECT facts_json FROM library_dat_identities WHERE archive_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
}

#[test]
fn fresh_verification_is_current_evidence() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.add(2, "b.tap", Some(b"different tape"), Some("ZX Spectrum"));
    f.run();
    let e = f.evidence();
    assert!(e.exact.contains_key(&1), "{e:?}");
    assert_eq!(e.states.get(&1), Some(&LibraryDatState::Verified));
    assert_eq!(e.states.get(&2), Some(&LibraryDatState::NoMatch));
    assert!(e.exact_hashes.contains_key(&1));
}

#[test]
fn a_verified_game_in_an_archive_has_its_own_checksum_not_the_archives() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.add(2, "b.zip", Some(b"placeholder"), Some("ZX Spectrum"));
    f.zip("b.zip", "b.tap", b"matching synthetic tape");
    f.add(3, "c.zip", Some(b"placeholder"), Some("ZX Spectrum"));
    f.zip("c.zip", "c.tap", b"genuine negative");
    f.run();
    let e = f.evidence();
    let game = "3841bbf35b3033e9f06b30c4d6f9d9127a8288b3";
    assert_eq!(e.content_sha1.get(&1).map(String::as_str), Some(game));
    assert_eq!(e.content_sha1.get(&2).map(String::as_str), Some(game));
    assert_ne!(e.exact_hashes[&2].sha1.as_deref(), Some(game));
    // Nothing verified it, so nothing says what is inside.
    assert!(!e.content_sha1.contains_key(&3));
}

/// A state recorded during Play carries the SHA-256 of the ROM inside a zip;
/// the projection gives that, never the zip's (#1240 review, 2026-12-22).
#[test]
fn a_verified_game_in_an_archive_has_its_own_sha256_when_the_catalogue_lists_it() {
    let mut f = Fixture::new();
    f.write_dat("Sinclair ZX Spectrum - Games - [TAP]");
    let game = "d755ca91351a15339526436ef242c1c74cbf6ebce9aa63113474c6efd3e9072e";
    let text = std::fs::read_to_string(&f.dat).unwrap().replace(
        "size=\"23\" sha1=",
        &format!("size=\"23\" sha256=\"{game}\" sha1="),
    );
    std::fs::write(&f.dat, text).unwrap();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.add(2, "b.zip", Some(b"placeholder"), Some("ZX Spectrum"));
    f.zip("b.zip", "b.tap", b"matching synthetic tape");
    f.run();
    let e = f.evidence();
    // The member's comes from its catalogue entry; the loose file matched on
    // SHA-1 has none (the audit computed no SHA-256 and keeps no entry
    // checksums for a loose file): a known limit, never guessed.
    assert_eq!(
        e.content_sha256.get(&2).map(String::as_str),
        Some(game),
        "{e:?}"
    );
    assert_eq!(e.content_sha256.get(&1), None, "{e:?}");
    assert_ne!(e.exact_hashes[&2].sha256.as_deref(), Some(game));
}

/// A loose file's SHA-256 is only its own audited one, whatever the match
/// was on: never taken from elsewhere (ORACLE, #1240).
#[test]
fn a_loose_file_has_only_its_own_audited_sha256() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.run();
    let mut saved = Database::open_read_only(&f.db)
        .unwrap()
        .library_dat_identity_for_item(1, "synthetic")
        .unwrap()
        .expect("a saved result");
    for algorithm in ["SHA-1", "MD5", "CRC32"] {
        saved.hash_evidence.matched_algorithm = Some(algorithm.into());
        saved.audited_hashes.sha256 = None;
        assert_eq!(
            crate::database::verified_content_sha256(&saved),
            None,
            "{algorithm}"
        );
        saved.audited_hashes.sha256 = Some("AB".repeat(32));
        assert_eq!(
            crate::database::verified_content_sha256(&saved).as_deref(),
            Some("ab".repeat(32).as_str()),
            "{algorithm}"
        );
    }
}

#[test]
fn current_hashes_cover_no_match_rows_but_never_mark_them_exact() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.add(2, "b.tap", Some(b"different tape"), Some("ZX Spectrum"));
    f.run();
    let e = f.evidence();
    // The unmatched file's audited hashes are available for lookups...
    let unmatched = e.current_hashes.get(&2).expect("no-match row hashes");
    assert!(unmatched.sha1.is_some(), "{unmatched:?}");
    // ...without ever becoming an exact match or its proof hashes.
    assert!(!e.exact.contains_key(&2) && !e.exact_hashes.contains_key(&2));
    assert_eq!(e.current_hashes.get(&1), e.exact_hashes.get(&1));
    // Stripped (non-current) rows contribute no hashes at all.
    f.strip_proof();
    assert!(f.evidence().current_hashes.is_empty());
}

#[test]
fn legacy_rows_without_proof_are_not_current_and_reverification_restores_them() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.add(2, "b.tap", Some(b"different tape"), Some("ZX Spectrum"));
    f.run();
    f.strip_proof();
    let before = f.evidence();
    assert!(
        before.exact.is_empty() && before.states.is_empty(),
        "{before:?}"
    );
    let legacy = f.facts(1);
    assert!(legacy.get("audit_file").is_none());

    let t = f.run();
    assert_eq!(
        (t.verified, t.no_match, t.saved, t.protected_prior),
        (1, 1, 2, 0)
    );
    let after = f.evidence();
    assert_eq!(after.states.get(&1), Some(&LibraryDatState::Verified));
    assert_eq!(after.states.get(&2), Some(&LibraryDatState::NoMatch));
    assert!(after.exact.contains_key(&1) && after.exact_hashes.contains_key(&1));
    let fresh = f.facts(1);
    assert!(fresh["audit_file"].is_object(), "{fresh}");
    assert!(fresh["source"]["catalogue_sha256"].is_string(), "{fresh}");
    // Exactly one row per item and source: the legacy row was replaced, not duplicated.
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM library_dat_identities", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(rows, 2);
}

#[test]
fn reverification_does_not_upgrade_a_legacy_match_whose_file_changed() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.run();
    f.strip_proof();
    std::fs::write(f.root.join("a.tap"), b"replaced different tape").unwrap();
    let t = f.run();
    assert_eq!((t.verified, t.no_match), (0, 1));
    let e = f.evidence();
    assert!(e.exact.is_empty(), "{e:?}");
    assert_eq!(e.states.get(&1), Some(&LibraryDatState::NoMatch));
}

#[test]
fn a_one_file_collection_bound_rechecks_only_that_game() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.add(
        2,
        "b.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.run();
    f.strip_proof();
    let other_before = f.facts(2);
    let p = preview_library_verification(
        f.resolved(),
        f.db.clone(),
        "ZX Spectrum".into(),
        Some(f.root.join("a.tap")),
    )
    .unwrap();
    assert_eq!(
        (p.selected_games, p.eligible_games, p.outside_collection),
        (1, 1, 1)
    );
    assert_eq!(
        p.eligible_paths().collect::<Vec<_>>(),
        vec![f.root.join("a.tap").as_path()]
    );
    let t = p
        .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
        .unwrap();
    assert_eq!((t.verified, t.saved), (1, 1));
    let e = f.evidence();
    assert_eq!(e.states.get(&1), Some(&LibraryDatState::Verified));
    assert!(!e.states.contains_key(&2), "{e:?}");
    assert_eq!(f.facts(2), other_before);
}

// One-game verification (Game Details "Re-check this game"): the same engine,
// bound to exactly one library row, never widened to the platform.
impl Fixture {
    fn game_preview(&self, id: i64, name: &str) -> Result<VerificationPreview, String> {
        preview_game_verification(
            self.resolved(),
            self.db.clone(),
            "ZX Spectrum".into(),
            id,
            self.root.join(name),
        )
    }
    fn dat_rows(&self) -> Vec<(i64, Vec<u8>)> {
        let conn = rusqlite::Connection::open(&self.db).unwrap();
        conn.prepare(
            "SELECT archive_id, facts_json FROM library_dat_identities ORDER BY archive_id",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }
}

#[test]
fn one_game_check_hashes_and_saves_only_the_selected_game() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.add(
        2,
        "b.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.add(3, "c.tap", Some(b"different tape"), Some("ZX Spectrum"));
    f.run();
    f.strip_proof();
    // A FIFO in the same system: opening it for hashing would block forever.
    let fifo = f.root.join("fifo.tap");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    f.add(4, "fifo.tap", None, Some("ZX Spectrum"));
    f.sized();
    let others: Vec<_> = f
        .dat_rows()
        .into_iter()
        .filter(|(id, _)| *id != 1)
        .collect();
    let tables = other_tables(&f.db);

    let p = f.game_preview(1, "a.tap").unwrap();
    let a = f.root.join("a.tap");
    assert_eq!(p.eligible_paths().collect::<Vec<_>>(), vec![a.as_path()]);
    assert_eq!(p.fingerprints.keys().collect::<Vec<_>>(), vec![&a]);
    assert_eq!(p.targets.files, vec![a.clone()]);
    assert_eq!(
        (
            p.selected_games,
            p.eligible_games,
            p.wrong_system,
            p.unknown_system,
            p.outside_collection
        ),
        (1, 1, 0, 0, 0)
    );
    assert!(p.exclusions.is_empty());
    let t = p
        .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
        .unwrap();
    assert_eq!(
        (t.verified, t.no_match, t.saved, t.not_checked),
        (1, 0, 1, 0)
    );
    assert!(t.disc_order.is_none());
    let e = f.evidence();
    assert_eq!(e.states.get(&1), Some(&LibraryDatState::Verified));
    assert!(e.exact.contains_key(&1));
    assert_eq!(e.states.len(), 1, "{e:?}");
    let after: Vec<_> = f
        .dat_rows()
        .into_iter()
        .filter(|(id, _)| *id != 1)
        .collect();
    assert_eq!(after, others);
    assert_eq!(other_tables(&f.db), tables);
    for name in ["a.tap", "b.tap"] {
        assert_eq!(
            std::fs::read(f.root.join(name)).unwrap(),
            b"matching synthetic tape"
        );
    }
}

#[test]
fn one_game_check_reports_a_mismatch_for_that_game_only() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.add(2, "b.tap", Some(b"different tape"), Some("ZX Spectrum"));
    let t = f
        .game_preview(2, "b.tap")
        .unwrap()
        .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
        .unwrap();
    assert_eq!((t.verified, t.no_match, t.saved), (0, 1, 1));
    assert_eq!(
        f.dat_rows().iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![2]
    );
}

#[test]
fn one_game_check_refuses_instead_of_widening() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.add(2, "missing.tap", None, Some("ZX Spectrum"));
    f.add(
        3,
        "gb.tap",
        Some(b"matching synthetic tape"),
        Some("Game Boy"),
    );
    f.add(
        4,
        "dup.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    f.add(5, "shadow.tap", None, Some("ZX Spectrum"));
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute(
            "UPDATE archives SET absolute_path_cached=?1 WHERE id=5",
            [f.root.join("dup.tap").as_os_str().as_bytes()],
        )
        .unwrap();
    // An unavailable mount: the game's folder is not there at all.
    let gone = f.root.join("unmounted");
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    conn.execute("INSERT INTO archives(id,source_folder_id,relative_path,absolute_path_cached,file_name_cached,archive_kind,display_name,normalized_name,first_seen_at,last_seen_at,created_at,updated_at) VALUES(6,1,?2,?1,?3,'direct_game_image','x','x','now','now','now','now')", rusqlite::params![gone.join("x.tap").as_os_str().as_bytes(), b"unmounted/x.tap".as_slice(), b"x.tap".as_slice()]).unwrap();
    conn.execute("INSERT INTO platform_assignments(archive_id,platform,source,is_current,assigned_at) VALUES(6,'ZX Spectrum','manual',1,'now')", []).unwrap();
    drop(conn);
    for (id, path, expected) in [
        (2, f.root.join("missing.tap"), "Unavailable file"),
        (6, gone.join("x.tap"), "Unavailable file"),
        (3, f.root.join("gb.tap"), "not assigned to ZX Spectrum"),
        (4, f.root.join("dup.tap"), "Ambiguous library path"),
        (99, f.root.join("a.tap"), "no longer in the library"),
        (1, f.root.join("b.tap"), "location changed"),
    ] {
        let error =
            preview_game_verification(f.resolved(), f.db.clone(), "ZX Spectrum".into(), id, path)
                .err()
                .unwrap_or_else(|| panic!("game {id} was not refused"));
        assert!(error.contains(expected), "game {id}: {error}");
        assert!(error.contains("Nothing was checked"), "game {id}: {error}");
    }
    assert!(f.dat_rows().is_empty());
}

#[test]
fn one_game_check_cancelled_or_changed_saves_nothing() {
    let f = Fixture::new();
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    let cancelled = f.game_preview(1, "a.tap").unwrap().execute(
        &TrustedRoots::none(),
        &AtomicBool::new(true),
        &|_| {},
    );
    assert!(cancelled.unwrap_err().contains("Cancelled"));
    let p = f.game_preview(1, "a.tap").unwrap();
    std::fs::write(f.root.join("a.tap"), b"matching synthetic tape").unwrap();
    let changed = p.execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {});
    assert!(changed.unwrap_err().contains("File changed after preview"));
    assert!(f.dat_rows().is_empty());
}

#[test]
fn one_game_cue_check_reads_its_tracks_but_saves_only_the_sheet_row() {
    let (f, _, _) = cue_fixture(["Track01.bin", "Track02.bin"]);
    // The first track is also its own library row, as a scan can leave it.
    f.add(2, "Track01.bin", None, Some("PSX"));
    f.add(
        3,
        "other.cue",
        Some(b"FILE \"x.bin\" BINARY\n"),
        Some("PSX"),
    );
    f.sized();
    let tables = other_tables(&f.db);
    let p = preview_game_verification(
        f.resolved(),
        f.db.clone(),
        "PSX".into(),
        1,
        f.root.join("Synthetic Disc.cue"),
    )
    .unwrap();
    let mut files = p.targets.files.clone();
    files.sort();
    assert_eq!(
        files,
        vec![
            f.root.join("Synthetic Disc.cue"),
            f.root.join("Track01.bin"),
            f.root.join("Track02.bin"),
        ]
    );
    assert_eq!(p.eligible_paths().count(), 1);
    let t = p
        .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
        .unwrap();
    assert_eq!((t.verified, t.saved), (1, 1), "{t:?}");
    assert_eq!(
        f.dat_rows().iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![1]
    );
    assert_eq!(other_tables(&f.db), tables);
}

// ---- S03-05 in library verification: headered Lynx / 7800 files against the
// headerless main catalogues (No-Intro "Atari Lynx (LYX)", "Atari 7800 (BIN)").

fn sha1_hex(bytes: &[u8]) -> String {
    use sha1::digest::Digest;
    sha1::Sha1::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn body(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}
fn lynx(pages: u16, seed: u8) -> (Vec<u8>, Vec<u8>) {
    let mut header = vec![0_u8; 64];
    header[..4].copy_from_slice(b"LYNX");
    header[4..6].copy_from_slice(&pages.to_le_bytes());
    let payload = body(usize::from(pages) * 256, seed);
    ([header, payload.clone()].concat(), payload)
}
fn a7800(len: u32) -> (Vec<u8>, Vec<u8>) {
    let mut header = vec![0_u8; 128];
    header[1..10].copy_from_slice(b"ATARI7800");
    header[49..53].copy_from_slice(&len.to_be_bytes());
    let payload = body(len as usize, 5);
    ([header, payload.clone()].concat(), payload)
}
impl Fixture {
    fn write_headerless_dat(&self, header: &str, rom: &str, payload: &[u8]) {
        std::fs::write(&self.dat, format!(
            "<datafile><header><name>{header}</name><description>{header}</description><version>synthetic-1</version><homepage>No-Intro</homepage><url>https://www.no-intro.org</url></header><game name=\"Cart (USA)\"><rom name=\"{rom}\" size=\"{}\" sha1=\"{}\"/></game></datafile>",
            payload.len(), sha1_hex(payload))).unwrap();
    }
    fn run_for(&self, platform: &str) -> VerificationTotals {
        preview_library_verification(self.resolved(), self.db.clone(), platform.into(), None)
            .unwrap()
            .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
            .unwrap()
    }
    fn saved_state(&self, id: i64) -> Option<(String, String)> {
        let conn = rusqlite::Connection::open(&self.db).unwrap();
        conn.query_row(
            "SELECT verification_state, CAST(facts_json AS TEXT) FROM library_dat_identities WHERE archive_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()
    }
}

#[test]
fn headered_lynx_file_is_verified_against_the_headerless_catalogue() {
    let f = Fixture::new();
    let (full, payload) = lynx(2, 3);
    f.write_headerless_dat("Atari - Atari Lynx (LYX)", "Cart (USA).lyx", &payload);
    f.add(1, "cart.lnx", Some(&full), Some("Atari Lynx"));
    let preview =
        preview_library_verification(f.resolved(), f.db.clone(), "Atari Lynx".into(), None)
            .unwrap();
    assert_eq!(preview.eligible_games, 1, "{:?}", preview.exclusions);
    let t = f.run_for("Atari Lynx");
    assert_eq!(
        (t.verified, t.no_match, t.saved),
        (1, 0, 1),
        "{:?}",
        t.unchecked
    );
    let (state, facts) = f.saved_state(1).unwrap();
    assert_eq!(state, "verified_single_match");
    assert!(facts.contains("after header removal"), "{facts}");
    // Read-only: the ROM is untouched.
    assert_eq!(std::fs::read(f.root.join("cart.lnx")).unwrap(), full);
}

#[test]
fn headered_7800_file_is_verified_against_the_headerless_catalogue() {
    let f = Fixture::new();
    let (full, payload) = a7800(16 * 1024);
    f.write_headerless_dat("Atari - Atari 7800 (BIN)", "Cart (USA).bin", &payload);
    f.add(1, "cart.a78", Some(&full), Some("Atari7800"));
    let t = f.run_for("Atari7800");
    assert_eq!(
        (t.verified, t.no_match, t.saved),
        (1, 0, 1),
        "{:?}",
        t.unchecked
    );
}

#[test]
fn unmatched_or_malformed_headered_file_is_not_a_definitive_negative() {
    let f = Fixture::new();
    let (_, payload) = lynx(2, 3);
    f.write_headerless_dat("Atari - Atari Lynx (LYX)", "Cart (USA).lyx", &payload);
    // A valid header over different content.
    let (other, _) = lynx(2, 9);
    f.add(1, "other.lnx", Some(&other), Some("Atari Lynx"));
    // A header declaring the wrong size over the catalogued content.
    let (mut lying, _) = lynx(2, 3);
    lying[4] = 3;
    f.add(2, "lying.lnx", Some(&lying), Some("Atari Lynx"));
    let t = f.run_for("Atari Lynx");
    assert_eq!((t.verified, t.no_match, t.saved), (0, 0, 0));
    assert_eq!(t.unchecked.len(), 2, "{:?}", t.unchecked);
    assert!(f.saved_state(1).is_none() && f.saved_state(2).is_none());
}

#[test]
fn headered_file_is_not_admitted_for_a_platform_without_a_header_transform() {
    let f = Fixture::new();
    let (full, _) = lynx(2, 3);
    f.add(1, "cart.lnx", Some(&full), Some("ZX Spectrum"));
    let preview = f.preview();
    assert_eq!(preview.eligible_games, 0);
}

impl Fixture {
    fn zip_members(&self, name: &str, members: &[(&str, &[u8])]) {
        let file = std::fs::File::create(self.root.join(name)).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        for (member, body) in members {
            zip.start_file(*member, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(body).unwrap();
        }
        zip.finish().unwrap();
    }
    fn write_headerless_dat_games(&self, header: &str, games: &[(&str, &str, &[u8])]) {
        let body: String = games
            .iter()
            .map(|(game, rom, payload)| {
                format!(
                    "<game name=\"{game}\"><rom name=\"{rom}\" size=\"{}\" sha1=\"{}\"/></game>",
                    payload.len(),
                    sha1_hex(payload)
                )
            })
            .collect();
        std::fs::write(&self.dat, format!(
            "<datafile><header><name>{header}</name><description>{header}</description><version>synthetic-1</version><homepage>No-Intro</homepage><url>https://www.no-intro.org</url></header>{body}</datafile>")).unwrap();
    }
}

#[test]
fn headered_lynx_zip_member_is_verified_without_changing_the_archive() {
    let f = Fixture::new();
    let (full, payload) = lynx(2, 3);
    f.write_headerless_dat("Atari - Atari Lynx (LYX)", "Cart (USA).lyx", &payload);
    f.add(1, "cart.zip", Some(b"placeholder"), Some("Atari Lynx"));
    f.zip("cart.zip", "Cart (USA).lnx", &full);
    let before = std::fs::read(f.root.join("cart.zip")).unwrap();
    let t = f.run_for("Atari Lynx");
    assert_eq!(
        (t.verified, t.no_match, t.saved),
        (1, 0, 1),
        "{:?}",
        t.unchecked
    );
    let (state, facts) = f.saved_state(1).unwrap();
    assert_eq!(state, "verified_single_match");
    assert!(facts.contains("after header removal"), "{facts}");
    // The headered member is named as the evidence; the archive itself and
    // its whole-file identity are what was saved.
    assert!(
        facts.contains("\"member_name\":\"Cart (USA).lnx\""),
        "{facts}"
    );
    assert_eq!(std::fs::read(f.root.join("cart.zip")).unwrap(), before);
}

#[test]
fn headered_7800_zip_member_is_verified() {
    let f = Fixture::new();
    let (full, payload) = a7800(16 * 1024);
    f.write_headerless_dat("Atari - Atari 7800 (BIN)", "Cart (USA).bin", &payload);
    f.add(1, "cart.zip", Some(b"placeholder"), Some("Atari7800"));
    f.zip("cart.zip", "Cart (USA).a78", &full);
    let t = f.run_for("Atari7800");
    assert_eq!(
        (t.verified, t.no_match, t.saved),
        (1, 0, 1),
        "{:?}",
        t.unchecked
    );
}

#[test]
fn ambiguous_multi_member_and_malformed_zips_stay_unverified() {
    let f = Fixture::new();
    let (full, payload) = lynx(2, 3);
    let (other, _) = lynx(2, 9);
    // Two catalogue games share the headerless content: ambiguous.
    f.write_headerless_dat_games(
        "Atari - Atari Lynx (LYX)",
        &[
            ("Cart (USA)", "Cart (USA).lyx", &payload),
            ("Cart (Europe)", "Cart (Europe).lyx", &payload),
        ],
    );
    f.add(1, "ambiguous.zip", Some(b"x"), Some("Atari Lynx"));
    f.zip("ambiguous.zip", "Cart.lnx", &full);
    // Two members: one would match, one does not; never a single identity.
    f.add(2, "two.zip", Some(b"x"), Some("Atari Lynx"));
    f.zip_members("two.zip", &[("a.lnx", &full), ("b.lnx", &other)]);
    // Not a ZIP at all.
    f.add(
        3,
        "broken.zip",
        Some(b"PK\x03\x04 not really a zip"),
        Some("Atari Lynx"),
    );
    // A member whose header declares the wrong size.
    let mut lying = full.clone();
    lying[4] = 3;
    f.add(4, "lying.zip", Some(b"x"), Some("Atari Lynx"));
    f.zip("lying.zip", "Cart.lnx", &lying);
    let t = f.run_for("Atari Lynx");
    assert_eq!((t.verified, t.no_match), (0, 0), "{:?}", t.unchecked);
    for id in [2, 3, 4] {
        assert!(
            f.saved_state(id)
                .is_none_or(|(state, _)| state != "verified_single_match"),
            "{id}: {:?}",
            f.saved_state(id)
        );
    }
    assert!(
        f.saved_state(1)
            .is_none_or(|(state, _)| state != "verified_single_match")
    );
}

#[test]
fn headered_zip_member_of_an_incomplete_multi_rom_set_is_not_verified() {
    let f = Fixture::new();
    let (full, payload) = lynx(2, 3);
    let extra = body(256, 7);
    std::fs::write(&f.dat, format!(
        "<datafile><header><name>Atari - Atari Lynx (LYX)</name><description>Atari - Atari Lynx (LYX)</description><version>synthetic-1</version><homepage>No-Intro</homepage><url>https://www.no-intro.org</url></header><game name=\"Cart (USA)\"><rom name=\"Cart (USA).lyx\" size=\"{}\" sha1=\"{}\"/><rom name=\"Extra.bin\" size=\"{}\" sha1=\"{}\"/></game></datafile>",
        payload.len(), sha1_hex(&payload), extra.len(), sha1_hex(&extra))).unwrap();
    f.add(1, "partial.zip", Some(b"x"), Some("Atari Lynx"));
    f.zip("partial.zip", "Cart (USA).lnx", &full);
    let t = f.run_for("Atari Lynx");
    assert_eq!(t.verified, 0, "{:?}", t.unchecked);
    assert!(
        f.saved_state(1)
            .is_none_or(|(state, _)| state != "verified_single_match"),
        "{:?}",
        f.saved_state(1)
    );
}

// Issue #279: the bounded, resumable re-check of saved evidence.
mod reaudit;

// S1: the verified catalogue name Organise may propose.
mod dat_names;

/// Apostrophes, quotes, spaces, punctuation and non-ASCII letters are ordinary
/// archive member name characters: the member is checked and the archive
/// verified (owner report 2026-11-26: 653 library ZIPs, e.g. NES "'89 ...").
#[test]
fn archive_members_with_legitimate_punctuation_and_unicode_names_verify() {
    for member in [
        "inner.tap",
        "it's.tap",
        "'89 Game (Japan).tap",
        "\"Quoted\".tap",
        "a b c.tap",
        "Ünïcødé ゲーム.tap",
        "x,y;z&(1)[a]!.tap",
    ] {
        let f = Fixture::new();
        f.zip("z.zip", member, b"matching synthetic tape");
        f.add(4, "z.zip", None, Some("ZX Spectrum"));
        let t = f.run();
        assert_eq!(
            (t.verified, t.no_match, t.not_checked),
            (1, 0, 0),
            "{member:?}: {:?}",
            t.unchecked
        );
    }
}

/// A member name that is not safe stays unverified: the fix accepts ordinary
/// characters only, never a path that leaves the archive or a control byte.
#[test]
fn archive_members_with_unsafe_names_still_do_not_verify() {
    for member in ["../up.tap", "dir\\back.tap", "ctl\u{1b}.tap"] {
        let f = Fixture::new();
        f.zip("z.zip", member, b"matching synthetic tape");
        f.add(4, "z.zip", None, Some("ZX Spectrum"));
        let t = f.run();
        assert_eq!(t.verified, 0, "{member:?}");
    }
}

/// Review 5 W1: "Nothing is wrong with the files; another catalogue is
/// needed" is said only when the catalogue simply lists none of the files'
/// formats, never when a file is missing (an unmounted drive, for example).
#[test]
fn nothing_wrong_advice_only_when_the_catalogue_lists_none_of_the_formats() {
    use crate::dat::format_advice::nothing_eligible_explanation;
    let missing = Fixture::new();
    missing.add(1, "missing.tap", None, Some("ZX Spectrum"));
    let p = missing.preview();
    assert_eq!((p.selected_games, p.eligible_games), (1, 0));
    assert_eq!(nothing_eligible_explanation(&p), None, "missing file");
    let mixed = Fixture::new();
    mixed.add(
        1,
        "d.tzx",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    mixed.add(2, "missing.tap", None, Some("ZX Spectrum"));
    assert_eq!(
        nothing_eligible_explanation(&mixed.preview()),
        None,
        "format gap and a missing file"
    );
    let format = Fixture::new();
    format.add(
        1,
        "d.tzx",
        Some(b"matching synthetic tape"),
        Some("ZX Spectrum"),
    );
    let p = format.preview();
    assert!(p.lists_none_of_these_formats());
    let why = nothing_eligible_explanation(&p).expect("format gap explained");
    assert!(why.contains("Nothing is wrong with the files"), "{why}");
}

/// Stage D rehearsal (2026-11-28): a second, add-on catalogue for a system
/// (a person chose "Nintendo DS" for "Nintendo DSi (Digital)") saves its
/// matches, and its "no match" results are deliberately not saved, because
/// missing from a partial catalogue says nothing against the file. That is
/// a finished check with an explanation, not "Verification save was
/// incomplete: <debug dump>" after the matches have already committed.
#[test]
fn an_add_on_catalogue_keeps_its_matches_and_explains_the_unsaved_no_matches() {
    let mut f = Fixture::new();
    f.write_dat("Nintendo - Nintendo DSi (Digital)");
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("Nintendo DS"),
    );
    f.add(2, "b.tap", Some(b"some other dump"), Some("Nintendo DS"));
    let mut registry = DatSourceRegistry::default();
    let mut entry = DatSourceEntry::new(
        "dsi".into(),
        "No-Intro: Nintendo - Nintendo DSi (Digital)".into(),
        f.dat.clone(),
        DatSourceKind::File,
    );
    entry.set_platform_by_person(Some("Nintendo DS".into()));
    registry.add(entry).unwrap();
    let resolved = resolve_catalogue(
        &CatalogueRef::local("dsi"),
        CatalogueInventoryInputs {
            local_registry: &registry,
            managed_sources: &Default::default(),
            managed_root: f.dir.path(),
            limits: DatLimits::default(),
        },
    )
    .unwrap();
    let preview =
        preview_library_verification(resolved, f.db.clone(), "Nintendo DS".into(), None).unwrap();
    assert_eq!(preview.eligible_games, 2);
    let totals = preview
        .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
        .expect("a finished check, not an error");
    assert_eq!((totals.verified, totals.no_match, totals.saved), (1, 1, 1));
    let why = totals
        .save_withheld
        .expect("the unsaved no-match is explained");
    assert!(why.contains("1 \"no catalogue match\" result"), "{why}");
    assert!(!why.contains('{'), "no debug dump: {why}");
    let db = Database::open_read_only(&f.db).unwrap();
    assert!(!db.library_dat_identities_for_item(1).unwrap().is_empty());
    assert!(db.library_dat_identities_for_item(2).unwrap().is_empty());
}

/// Stage D (2026-11-28): No-Intro's "NEC - PC Engine - TurboGrafx-16" is
/// recognised as PC Engine, which EmuWiz counts as the same system as
/// TurboGrafx-16 (`same_platform`). Checking TurboGrafx-16 games against it
/// was refused only by the assigned-platform check comparing ids exactly.
#[test]
fn a_pc_engine_catalogue_checks_turbografx_16_games() {
    let mut f = Fixture::new();
    f.write_dat("NEC - PC Engine - TurboGrafx-16");
    f.add(
        1,
        "a.tap",
        Some(b"matching synthetic tape"),
        Some("TurboGrafx-16"),
    );
    let mut registry = DatSourceRegistry::default();
    let mut entry = DatSourceEntry::new(
        "pce".into(),
        "No-Intro: NEC - PC Engine - TurboGrafx-16".into(),
        f.dat.clone(),
        DatSourceKind::File,
    );
    entry.platform = Some("PC Engine".into());
    registry.add(entry).unwrap();
    let resolve = |registry: &DatSourceRegistry| {
        resolve_catalogue(
            &CatalogueRef::local("pce"),
            CatalogueInventoryInputs {
                local_registry: registry,
                managed_sources: &Default::default(),
                managed_root: f.dir.path(),
                limits: DatLimits::default(),
            },
        )
        .unwrap()
    };
    let preview = preview_library_verification(
        resolve(&registry),
        f.db.clone(),
        "TurboGrafx-16".into(),
        None,
    )
    .expect("TurboGrafx-16 is the same system as PC Engine");
    assert_eq!((preview.selected_games, preview.eligible_games), (1, 1));
    let totals = preview
        .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
        .unwrap();
    assert_eq!((totals.verified, totals.saved), (1, 1));
    // A different system is still refused.
    assert!(
        preview_library_verification(resolve(&registry), f.db.clone(), "Game Boy".into(), None)
            .is_err()
    );
}

// The member identity a game carries, read from saved evidence alone.
mod member_keys;

// ---- Raw X68000 disks against a TOSEC list of DIM images.

fn raw_disk(seed: u8) -> Vec<u8> {
    body(77 * 2 * 8 * 1024, seed)
}
fn crc_of(bytes: &[u8]) -> u32 {
    let mut crc = crate::identity_source::hashing::Crc32::new();
    crc.update(bytes);
    u32::from_str_radix(&crc.finish_hex(), 16).unwrap()
}
/// A catalogue entry: name, listed size, CRC32 and SHA-1.
type Listed = (&'static str, &'static str, usize, u32, String);
fn as_dim(name: &'static str, disk: &[u8]) -> Listed {
    let dim = [&crate::dat::dim_contents::header()[..], disk].concat();
    (name, "dim", dim.len(), crc_of(&dim), sha1_hex(&dim))
}
impl Fixture {
    fn x68000(games: &[Listed]) -> Self {
        let f = Self::new();
        let header = "Sharp X68000 - Games - [DIM]";
        let games: String = games
            .iter()
            .map(|(name, ext, size, crc, sha1)| {
                format!("<game name=\"{name}\"><rom name=\"{name}.{ext}\" size=\"{size}\" crc=\"{crc:08x}\" sha1=\"{sha1}\"/></game>")
            })
            .collect();
        std::fs::write(&f.dat, format!("<datafile><header><name>{header}</name><description>{header}</description><version>synthetic-1</version><author>TOSEC</author></header>{games}</datafile>")).unwrap();
        f
    }
    /// Adds a zip of disks as the only game and checks it.
    fn check_disks(&self, disks: &[(&str, &[u8])]) -> VerificationTotals {
        self.add(1, "game.zip", Some(b"placeholder"), Some("Sharp X68000"));
        self.zip_members("game.zip", disks);
        let before = std::fs::read(self.root.join("game.zip")).unwrap();
        let totals = self.run_for("Sharp X68000");
        assert_eq!(std::fs::read(self.root.join("game.zip")).unwrap(), before);
        let files: Vec<_> = std::fs::read_dir(&self.root).unwrap().collect();
        assert_eq!(files.len(), 1, "nothing is written beside the game");
        totals
    }
}

const ONE_DISK: &str = "Game (1990)(Maker)";
const DISK_1: &str = "Game (1990)(Maker)(Disk 1 of 2)(Disk A)";
const DISK_2: &str = "Game (1990)(Maker)(Disk 2 of 2)(Disk B)[a]";

#[test]
fn a_raw_x68000_disk_is_verified_as_the_disk_inside_a_dim_image() {
    let disk = raw_disk(3);
    let f = Fixture::x68000(&[as_dim(ONE_DISK, &disk)]);
    let t = f.check_disks(&[("Game.hdm", &disk), ("read me.txt", b"hello")]);
    assert_eq!((t.verified, t.saved), (1, 1), "{:?}", t.unchecked);
    let (state, facts) = f.saved_state(1).unwrap();
    assert_eq!(state, "verified_single_match");
    assert!(
        facts.contains(crate::dat::dim_contents::ALGORITHM),
        "{facts}"
    );

    let f = Fixture::x68000(&[as_dim(ONE_DISK, &disk)]);
    f.add(1, "Game.hdm", Some(&disk), Some("Sharp X68000"));
    let t = f.run_for("Sharp X68000");
    assert_eq!((t.verified, t.saved), (1, 1), "{:?}", t.unchecked);
    let (_, facts) = f.saved_state(1).unwrap();
    assert!(
        facts.contains(crate::dat::dim_contents::ALGORITHM),
        "{facts}"
    );
    assert_eq!(std::fs::read(f.root.join("Game.hdm")).unwrap(), disk);
}

#[test]
fn an_x68000_disk_that_is_not_exactly_the_listed_one_is_never_verified() {
    let disk = raw_disk(3);
    let mut changed = disk.clone();
    changed[500_000] ^= 1;
    let listed = [as_dim(ONE_DISK, &disk)];
    assert_eq!(
        Fixture::x68000(&listed)
            .check_disks(&[("Game.hdm", &changed)])
            .verified,
        0
    );

    // The CRC32 agrees, the SHA-1 does not.
    let mut other = as_dim(ONE_DISK, &disk);
    other.4 = sha1_hex(b"something else");
    assert_eq!(
        Fixture::x68000(&[other])
            .check_disks(&[("Game.hdm", &disk)])
            .verified,
        0
    );

    // Another size never gets the header.
    let long = [disk.as_slice(), &[0; 1024]].concat();
    assert_eq!(
        Fixture::x68000(&[as_dim(ONE_DISK, &long)])
            .check_disks(&[("Game.hdm", &long)])
            .verified,
        0
    );
}

#[test]
fn an_x68000_game_counts_only_with_every_disk() {
    let (one, two) = (raw_disk(3), raw_disk(4));
    let listed = [as_dim(DISK_1, &one), as_dim(DISK_2, &two)];
    let t = Fixture::x68000(&listed).check_disks(&[("a.hdm", &one), ("b.hdm", &two)]);
    assert_eq!((t.verified, t.saved), (1, 1), "{:?}", t.unchecked);

    let f = Fixture::x68000(&listed);
    let t = f.check_disks(&[("a.hdm", &one)]);
    assert_eq!((t.verified, t.ambiguous), (0, 1), "{:?}", t.unchecked);
    let (_, facts) = f.saved_state(1).unwrap();
    assert!(
        facts.contains("disk 1 of 2 match, disk 2 not found"),
        "{facts}"
    );

    let f = Fixture::x68000(&listed);
    let t = f.check_disks(&[("a.hdm", &one), ("b.hdm", &raw_disk(9))]);
    assert_eq!((t.verified, t.ambiguous), (0, 1), "{:?}", t.unchecked);
    let (_, facts) = f.saved_state(1).unwrap();
    assert!(facts.contains("not in this catalogue: b.hdm"), "{facts}");
}

// ---- The same disks against libretro's copy of the TOSEC list: ClrMamePro
// text whose game names leave out what tells disks and dumps apart.

/// `(game, file, disk)` rows as that list writes them.
fn libretro_list(rows: &[(&str, &str, &[u8])]) -> String {
    let header = crate::dat::dim_contents::header();
    let games: String = rows
        .iter()
        .map(|(game, file, disk)| {
            let dim = [&header[..], disk].concat();
            format!(
                "game (\n\tname \"{game}\"\n\tpublisher \"Maker\"\n\treleaseyear 1990\n\trom ( name \"{file}\" size {} crc {:08X} sha1 {} )\n)\n",
                dim.len(),
                crc_of(&dim),
                sha1_hex(&dim).to_uppercase()
            )
        })
        .collect();
    format!(
        "clrmamepro (\n\tname \"Sharp - X68000\"\n\tdescription \"Sharp - X68000\"\n\tversion \"2026.11.14\"\n)\n\n{games}"
    )
}

struct Download(String);
impl crate::identity_source::managed_snapshot::ManagedSourceTransport for Download {
    fn metadata(
        &self,
        _url: &str,
        _headers: &[(String, String)],
    ) -> Result<crate::identity_source::managed_snapshot::SourceResponseMetadata, String> {
        Ok(
            crate::identity_source::managed_snapshot::SourceResponseMetadata {
                status: 200,
                ..Default::default()
            },
        )
    }
    fn fetch(
        &self,
        _url: &str,
        _headers: &[(String, String)],
        _maximum_size: u64,
        destination: &mut dyn Write,
    ) -> Result<crate::identity_source::managed_snapshot::SourceResponseMetadata, String> {
        destination
            .write_all(self.0.as_bytes())
            .map_err(|e| e.to_string())?;
        Ok(
            crate::identity_source::managed_snapshot::SourceResponseMetadata {
                status: 200,
                content_length: Some(self.0.len() as u64),
                ..Default::default()
            },
        )
    }
}

impl Fixture {
    /// `list` as a file of the person's own.
    fn own_list(list: &str) -> Self {
        let f = Self::new();
        std::fs::write(&f.dat, list).unwrap();
        f
    }
    /// `list` the way EmuWiz downloads and records libretro's X68000 list.
    fn downloaded_list(list: &str) -> Self {
        use crate::dat::libretro_source::{ALLOWED_HOST, download_with, source_for, systems};
        let mut f = Self::new();
        let system = systems()
            .iter()
            .find(|system| system.file == "Sharp - X68000.dat")
            .unwrap();
        let source = source_for(system).unwrap();
        let root = f.dir.path().join("custom");
        let resolver = crate::identity_source::net_policy::StaticResolver::new()
            .with(ALLOWED_HOST, &["185.199.108.133".parse().unwrap()]);
        let candidate = download_with(&source, &root, &resolver, &Download(list.into())).unwrap();
        let store = crate::dat::custom_sources::CustomDatLifecycle::new(&source, &root).unwrap();
        store.activate(&candidate).unwrap();
        f.dat = store.active_dat_path().unwrap().unwrap();
        f
    }
}

const SHORT: &str = "Game (Disk 1) (Disk A)";
const FILE_1: &str = "Game (1990)(Maker)(Disk 1 of 2)(Disk A).dim";
const FILE_1_AGAIN: &str = "Game (1990)(Maker)(Disk 1 of 2)(Disk A)[a].dim";
const FILE_2: &str = "Game (1990)(Maker)(Disk 2 of 2)(Disk B).dim";

#[test]
fn a_one_disk_x68000_game_is_verified_by_libretros_list() {
    let disk = raw_disk(3);
    let list = libretro_list(&[("Game", "Game (1990)(Maker).dim", &disk)]);
    for f in [Fixture::own_list(&list), Fixture::downloaded_list(&list)] {
        let t = f.check_disks(&[("Game.hdm", &disk)]);
        assert_eq!((t.verified, t.saved), (1, 1), "{:?}", t.unchecked);
        assert_eq!(f.saved_state(1).unwrap().0, "verified_single_match");
    }
    for f in [Fixture::own_list(&list), Fixture::downloaded_list(&list)] {
        let t = f.check_disks(&[("Game.hdm", &raw_disk(4))]);
        assert_eq!(t.verified, 0);
    }
}

#[test]
fn an_x68000_game_counts_only_with_every_disk_of_the_downloaded_list() {
    let (one, again, two) = (raw_disk(3), raw_disk(5), raw_disk(4));
    let list = libretro_list(&[
        (SHORT, FILE_1, &one),
        (SHORT, FILE_1_AGAIN, &again),
        ("Game (Disk 2) (Disk B)", FILE_2, &two),
    ]);
    // Either dump of the first disk, named alike in the list, goes with it.
    for first in [&one, &again] {
        let f = Fixture::downloaded_list(&list);
        let t = f.check_disks(&[("a.hdm", first), ("b.hdm", &two)]);
        assert_eq!((t.verified, t.saved), (1, 1), "{:?}", t.unchecked);
    }

    let f = Fixture::downloaded_list(&list);
    let t = f.check_disks(&[("a.hdm", &one)]);
    assert_eq!((t.verified, t.ambiguous), (0, 1), "{:?}", t.unchecked);
    let (_, facts) = f.saved_state(1).unwrap();
    assert!(
        facts.contains("disk 1 of 2 match, disk 2 not found"),
        "{facts}"
    );

    let f = Fixture::downloaded_list(&list);
    let t = f.check_disks(&[("a.hdm", &one), ("b.hdm", &raw_disk(9))]);
    assert_eq!((t.verified, t.ambiguous), (0, 1), "{:?}", t.unchecked);
    let (_, facts) = f.saved_state(1).unwrap();
    assert!(facts.contains("not in this catalogue: b.hdm"), "{facts}");
}

#[test]
fn a_list_emuwiz_did_not_download_is_not_judged_as_tosecs() {
    let (one, two) = (raw_disk(3), raw_disk(4));
    let list = libretro_list(&[
        (SHORT, FILE_1, &one),
        ("Game (Disk 2) (Disk B)", FILE_2, &two),
    ]);
    let f = Fixture::own_list(&list);
    let t = f.check_disks(&[("a.hdm", &one), ("b.hdm", &two)]);
    assert_eq!((t.verified, t.saved), (0, 0));

    // Nor one put where the download was, with other contents, or without
    // the record of the download.
    let f = Fixture::downloaded_list(&list);
    let digest = f.dat.file_name().unwrap().to_str().unwrap().to_string();
    assert_eq!(f.resolved().tosec_download, Some(digest.clone()));
    let record = f.dat.parent().unwrap().with_file_name("snapshots");
    let record = record.join(format!("{digest}.json"));
    let saved = std::fs::read(&record).unwrap();
    std::fs::remove_file(&record).unwrap();
    assert_eq!(f.resolved().tosec_download, None);
    std::fs::write(&record, saved).unwrap();
    assert_eq!(f.resolved().tosec_download, Some(digest));
    let mut other = Fixture::downloaded_list(&list);
    let copy = other.dir.path().join("copy.dat");
    std::fs::copy(&other.dat, &copy).unwrap();
    other.dat = copy;
    assert_eq!(other.resolved().tosec_download, None);
}

#[test]
fn an_entry_of_the_downloaded_list_with_more_than_its_disk_is_not_whole() {
    let disk = raw_disk(3);
    let list = libretro_list(&[("Game", "Game (1990)(Maker).dim", &disk)]);
    for more in [
        "\trom ( name \"other.dim\" size 4 crc 00000001 )\n)\n",
        "\tdisk ( name \"other\" sha1 00 )\n)\n",
    ] {
        let list = format!("{}{more}", list.strip_suffix(")\n").unwrap());
        let t = Fixture::downloaded_list(&list).check_disks(&[("Game.hdm", &disk)]);
        assert_eq!((t.verified, t.unchecked.len()), (0, 1), "{more}");
        assert_eq!(t.unchecked[0].reason, EXACT_NOT_WHOLE, "{more}");
    }
}

#[test]
fn an_x68000_disk_behind_an_unknown_header_is_only_likely() {
    let disk = raw_disk(3);
    for change in crate::dat::dim_contents::OTHER_CRC_CHANGES {
        let (name, ext, size, ..) = as_dim(ONE_DISK, &disk);
        let listed = (
            name,
            ext,
            size,
            crc_of(&disk) ^ change,
            sha1_hex(b"unknown"),
        );
        let f = Fixture::x68000(&[listed]);
        let t = f.check_disks(&[("Game.hdm", &disk)]);
        assert_eq!(t.verified, 0);
        assert_eq!(f.saved_state(1).unwrap().0, "probable");
    }
}

#[test]
fn a_raw_disk_the_catalogue_lists_itself_keeps_its_ordinary_match() {
    let disk = raw_disk(3);
    let raw = (
        "Raw (1990)(Maker)",
        "hdm",
        disk.len(),
        crc_of(&disk),
        sha1_hex(&disk),
    );
    let f = Fixture::x68000(&[raw, as_dim(ONE_DISK, &disk)]);
    let t = f.check_disks(&[("Game.hdm", &disk)]);
    assert_eq!(t.verified, 1, "{:?}", t.unchecked);
    let (_, facts) = f.saved_state(1).unwrap();
    assert!(facts.contains("Raw (1990)(Maker)"), "{facts}");
    assert!(
        !facts.contains(crate::dat::dim_contents::ALGORITHM),
        "{facts}"
    );
}

#[test]
fn an_x68000_disk_listed_for_two_games_is_ambiguous() {
    let disk = raw_disk(3);
    let f = Fixture::x68000(&[
        as_dim(ONE_DISK, &disk),
        as_dim("Other (1991)(Maker)", &disk),
    ]);
    let t = f.check_disks(&[("Game.hdm", &disk)]);
    assert_eq!((t.verified, t.ambiguous), (0, 1), "{:?}", t.unchecked);
}

#[test]
fn an_exact_raw_x68000_disk_states_its_system_only_while_unchanged() {
    use crate::dat::dim_contents::PLATFORM;
    let disk = raw_disk(3);
    let system = |f: &Fixture| f.evidence().verified_systems.get(&1).cloned();

    let f = Fixture::x68000(&[as_dim(ONE_DISK, &disk)]);
    f.check_disks(&[("Game.hdm", &disk)]);
    let path = f.root.join("game.zip");
    let held = system(&f).expect("the match states the system");
    assert_eq!(held.current_for(&path), Some(PLATFORM));
    // One byte of the disk changes.
    let mut changed = disk.clone();
    changed[500_000] ^= 1;
    f.zip_members("game.zip", &[("Game.hdm", &changed)]);
    assert_eq!(held.current_for(&path), None);
    assert_eq!(held.changed_since_verified(&path), Some(PLATFORM));
    assert!(system(&f).is_none());

    // Likely only: the CRC32 agrees, the SHA-1 does not.
    let mut likely = as_dim(ONE_DISK, &disk);
    likely.4 = sha1_hex(b"something else");
    let f = Fixture::x68000(&[likely]);
    f.check_disks(&[("Game.hdm", &disk)]);
    assert!(system(&f).is_none());

    // One disk of two, and one disk listed for two games.
    let (one, two) = (raw_disk(3), raw_disk(4));
    let f = Fixture::x68000(&[as_dim(DISK_1, &one), as_dim(DISK_2, &two)]);
    f.check_disks(&[("a.hdm", &one)]);
    assert!(system(&f).is_none());
    let f = Fixture::x68000(&[
        as_dim(ONE_DISK, &disk),
        as_dim("Other Game (1991)(Maker)", &disk),
    ]);
    f.check_disks(&[("a.hdm", &disk)]);
    assert!(system(&f).is_none());
}

#[test]
fn a_match_by_disk_contents_confirms_only_an_x68000_game_from_an_x68000_list() {
    use crate::dat::dim_contents::PLATFORM;
    use crate::dat::identity::{confirms_x68000_by_dim_contents, identifies_system};
    use crate::dat::library_identity_summary::{DatVerificationState, PersistedLibraryDatIdentity};
    let disk = raw_disk(3);
    let f = Fixture::x68000(&[as_dim(ONE_DISK, &disk)]);
    f.check_disks(&[("Game.hdm", &disk)]);
    let saved: PersistedLibraryDatIdentity = serde_json::from_value(f.facts(1)).unwrap();
    assert!(confirms_x68000_by_dim_contents(&saved, Some(PLATFORM)));
    assert!(!identifies_system(&saved), "it never gives a game a system");
    for recorded in [None, Some("NEC PC-9801"), Some("Unknown")] {
        assert!(!confirms_x68000_by_dim_contents(&saved, recorded));
    }

    let refused = |change: &dyn Fn(&mut PersistedLibraryDatIdentity)| {
        let mut other = saved.clone();
        change(&mut other);
        !confirms_x68000_by_dim_contents(&other, Some(PLATFORM))
    };
    assert!(refused(&|other| {
        other.source.configured_platform = Some("NEC PC-9801".into());
        other.source.catalogue_names = vec!["NEC PC-9801 - Games".into()];
    }));
    assert!(refused(&|other| {
        other.verification_state = DatVerificationState::VerifiedSingleMatch {
            algorithm: "MD5".into(),
        };
    }));
    assert!(refused(&|other| {
        other.completeness = crate::dat::library_identity_summary::DatAuditCompleteness::Partial;
    }));
    assert!(refused(&|other| {
        other.ambiguous_candidates = vec!["Another Game".into()];
    }));
    assert!(refused(&|other| {
        let mut second = other.matched_entries[0].clone();
        second.game_name = "Another Game".into();
        other.matched_entries.push(second);
    }));
}

/// Adds a second file to the first game a catalogue lists.
fn list_another_file(f: &Fixture, (name, ext, size, crc, sha1): Listed) {
    let dat = std::fs::read_to_string(&f.dat).unwrap();
    let rom = format!(
        "<rom name=\"{name}.{ext}\" size=\"{size}\" crc=\"{crc:08x}\" sha1=\"{sha1}\"/></game>"
    );
    std::fs::write(&f.dat, dat.replacen("</game>", &rom, 1)).unwrap();
}

#[test]
fn an_x68000_entry_with_two_files_is_never_verified_by_one_of_them() {
    let (one, two) = (raw_disk(3), raw_disk(4));
    let dim = [&crate::dat::dim_contents::header()[..], &one].concat();
    // The raw disk behind the added header, and the DIM image itself, which
    // matches directly.
    for (name, body) in [("Game.hdm", &one), ("Game.dim", &dim)] {
        let f = Fixture::x68000(&[as_dim(ONE_DISK, &one)]);
        list_another_file(&f, as_dim("Second file", &two));
        let t = f.check_disks(&[(name, body)]);
        assert_eq!(
            (t.verified, t.ambiguous),
            (0, 1),
            "{name}: {:?}",
            t.unchecked
        );
        let (_, facts) = f.saved_state(1).unwrap();
        assert!(facts.contains(crate::dat::dim_contents::PARTLY), "{facts}");
        assert!(facts.contains("also lists Second file.dim"), "{facts}");
    }

    let f = Fixture::x68000(&[as_dim(ONE_DISK, &one)]);
    list_another_file(&f, as_dim("Second file", &two));
    let t = f.check_disks(&[("a.hdm", &one), ("b.hdm", &two)]);
    assert_eq!((t.verified, t.ambiguous), (1, 0), "{:?}", t.unchecked);
}

#[test]
fn two_whole_x68000_games_in_one_zip_are_not_one_game() {
    let (one, two) = (raw_disk(3), raw_disk(4));
    let f = Fixture::x68000(&[as_dim(ONE_DISK, &one), as_dim("Other (1991)(Maker)", &two)]);
    let t = f.check_disks(&[("a.hdm", &one), ("b.hdm", &two)]);
    assert_eq!((t.verified, t.no_match, t.saved), (0, 0, 0));
    assert!(f.saved_state(1).is_none());
}

#[test]
fn the_same_x68000_disk_twice_is_one_disk() {
    let (one, two) = (raw_disk(3), raw_disk(4));
    let f = Fixture::x68000(&[as_dim(DISK_1, &one), as_dim(DISK_2, &two)]);
    let t = f.check_disks(&[("a.hdm", &one), ("b.hdm", &one)]);
    assert_eq!((t.verified, t.ambiguous), (0, 1), "{:?}", t.unchecked);
    let (_, facts) = f.saved_state(1).unwrap();
    assert!(facts.contains("disk 2 not found"), "{facts}");
}

/// The disk keeps its own extension: the catalogue's `.dim` name is not one
/// a raw image may get.
#[test]
fn a_loose_x68000_disk_matched_as_dim_is_not_offered_the_dim_name() {
    use crate::dat::rename_plan::{ProposalState, RenamePlanContext, build_rename_plan};
    let disk = raw_disk(3);
    let f = Fixture::x68000(&[as_dim(ONE_DISK, &disk)]);
    f.add(1, "my disk.hdm", Some(&disk), Some("Sharp X68000"));
    let read =
        preview_library_verification(f.resolved(), f.db.clone(), "Sharp X68000".into(), None)
            .unwrap()
            .evaluate(
                &TrustedRoots::none(),
                &AtomicBool::new(false),
                &|_| {},
                AuditCacheConfig::Disabled,
                true,
            )
            .unwrap();
    assert_eq!(read.totals.verified, 1);
    let plan = build_rename_plan(
        &read.outcome,
        &RenamePlanContext { generation: 1 },
        &AtomicBool::new(false),
    )
    .unwrap();
    let states: Vec<_> = plan.proposals.iter().map(|p| p.state).collect();
    assert_eq!(states, [ProposalState::Unsupported]);
}

/// Two members with one exact name: the check hashes both, but neither can
/// be read again by name.
fn zip_with_a_disk_that_cannot_be_read_again(f: &Fixture, disk: &[u8]) {
    f.add(1, "game.zip", Some(b"placeholder"), Some("Sharp X68000"));
    f.zip_members("game.zip", &[("Game1.hdm", disk), ("Game2.hdm", disk)]);
    let path = f.root.join("game.zip");
    let mut zip = std::fs::read(&path).unwrap();
    let mut renamed = 0;
    for at in 0..zip.len() - 9 {
        if &zip[at..at + 9] == b"Game2.hdm" {
            zip[at + 4] = b'1';
            renamed += 1;
        }
    }
    assert_eq!(renamed, 2, "the local and the central name");
    std::fs::write(&path, zip).unwrap();
}

#[test]
fn an_x68000_disk_that_cannot_be_read_again_is_not_called_unlisted() {
    let disk = raw_disk(3);
    let f = Fixture::x68000(&[as_dim(ONE_DISK, &disk)]);
    zip_with_a_disk_that_cannot_be_read_again(&f, &disk);
    let t = f.run_for("Sharp X68000");
    assert_eq!((t.verified, t.no_match, t.ambiguous, t.saved), (0, 0, 0, 0));
    assert_eq!(t.unchecked.len(), 1);
    assert!(
        t.unchecked[0]
            .reason
            .starts_with("Could not read content: "),
        "{}",
        t.unchecked[0].reason
    );
}

/// What each reader reports, and whether it says something about the archive or
/// only about this read.
#[test]
fn a_read_that_failed_is_told_apart_from_an_answer_about_the_archive() {
    use crate::dat::archive::{
        ArchiveMemberSourceError as Open, ArchivePassCompletion, ArchivePassStopReason,
        lha::LhaError, rar::RarError,
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game");
    std::fs::write(&path, b"whole").unwrap();
    let why = |path: &Path, reason| {
        let archive = crate::dat::sources::audit_run::DatArchiveAudit {
            archive_path: path.to_path_buf(),
            outer_identity: None,
            format: String::new(),
            total_members: 0,
            completion: ArchivePassCompletion::Incomplete { reason },
            members: Vec::new(),
            combined_identity: None,
        };
        read_failed(&archive, &AtomicBool::new(false))
    };
    let failed = |detail: String| ArchivePassStopReason::SourceError { detail };
    let opening = |error: Open| failed(format!("{error:?}"));
    let open = |detail: String| opening(Open::Open { detail });
    let damaged = |detail: String| {
        let status = crate::dat::archive::ArchiveMemberStatus::Corrupt { detail };
        ArchivePassStopReason::MemberRefused { index: 0, status }
    };

    // RAR and LHA: listing the archive, and unpacking one file of it.
    for reason in [
        open(RarError::Timeout.to_string()),
        failed(RarError::Timeout.to_string()),
        open(LhaError::Timeout.to_string()),
        damaged(LhaError::Timeout.to_string()),
    ] {
        assert_eq!(
            why(&path, reason.clone()),
            Some(TOOK_TOO_LONG),
            "{reason:?}"
        );
    }
    let gone = |code| std::io::Error::from_raw_os_error(code);
    for reason in [
        // ZIP.
        open(format!("could not identify ZIP: {}", gone(5))),
        // 7z keeps the error in its debug form.
        opening(Open::Corrupt {
            detail: format!("{:?}", gone(5)),
        }),
        // RAR and LHA.
        open(
            RarError::Io {
                detail: gone(5).to_string(),
            }
            .to_string(),
        ),
        open(
            LhaError::Open {
                detail: gone(5).to_string(),
            }
            .to_string(),
        ),
    ] {
        assert_eq!(
            why(&path, reason.clone()),
            Some(STORAGE_FAILED),
            "{reason:?}"
        );
    }
    assert_eq!(why(&path, open(gone(13).to_string())), Some(NOT_ALLOWED));
    assert_eq!(
        why(&path, ArchivePassStopReason::OuterFileChanged),
        Some(CHANGED_OR_GONE)
    );

    // Answers about the archive, on a file that cannot be read at all: it is
    // not even tried.
    let missing = dir.path().join("missing");
    for reason in [
        opening(Open::Encrypted),
        opening(Open::Unsupported {
            detail: "no RAR program".into(),
        }),
        opening(Open::RefusedLimits {
            reason: "listing output",
        }),
        failed(crate::dat::archive::limits::too_many_files()),
    ] {
        assert_eq!(why(&missing, reason.clone()), None, "{reason:?}");
    }
    // Damaged without a cause: the file itself decides.
    let unclear = || damaged("decoded 1 bytes of the 5 declared".into());
    assert_eq!(why(&missing, unclear()), Some(STORAGE_FAILED));
    assert_eq!(why(&path, unclear()), None);
}

// ---- An entry that lists one file is not yet a whole game.

/// The first game's saved state, by the check of the library and by checking
/// the folder from the DATs page, which saves what the audit found.
fn both_ways(make: impl Fn() -> Fixture, platform: &str, files: &[(&str, &[u8])]) -> [String; 2] {
    let prepare = || {
        let f = make();
        f.add(1, "game.zip", Some(b"placeholder"), Some(platform));
        f.zip_members("game.zip", files);
        f
    };
    let state = |f: &Fixture| f.saved_state(1).map_or("none".into(), |(state, _)| state);
    let checked = prepare();
    checked.run_for(platform);
    let page = prepare();
    crate::dat::dim_contents::TEST_MANAGED_ROOT.set(Some(page.dir.path().to_path_buf()));
    let outcome = run_dat_audit_with_targets(
        &DatAuditRequest {
            source_id: "synthetic".into(),
            source_display_name: "Synthetic".into(),
            dat_path: page.dat.clone(),
            dat_kind: DatSourceKind::File,
            scan_root: page.root.clone(),
            limits: DatLimits::default(),
            policy: None,
            platform: Some(platform.into()),
        },
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        &|_| {},
        AuditCacheConfig::Disabled,
        &AuditTargets::FolderWalk,
    );
    crate::dat::dim_contents::TEST_MANAGED_ROOT.set(None);
    Database::open_or_create(&page.db)
        .unwrap()
        .persist_library_dat_identities_and_platforms_from_audit(&outcome.unwrap(), 1)
        .unwrap();
    [state(&checked), state(&page)]
}

/// `(game, file, contents)` rows as libretro's list for `system` writes them.
fn list_for(system: &str, rows: &[(&str, &str, &[u8])]) -> String {
    let games: String = rows
        .iter()
        .map(|(game, file, body)| {
            format!(
                "game (\n\tname \"{game}\"\n\trom ( name \"{file}\" size {} crc {:08X} sha1 {} )\n)\n",
                body.len(),
                crc_of(body),
                sha1_hex(body).to_uppercase()
            )
        })
        .collect();
    format!("clrmamepro (\n\tname \"{system}\"\n\tdescription \"{system}\"\n)\n\n{games}")
}

const VERIFIED: &str = "verified_single_match";

#[test]
fn one_disk_of_several_is_never_verified_by_a_list_of_the_persons_own() {
    let disk = raw_disk(3);
    // The list knows the first disk only, and says so in either name.
    for (game, file) in [
        ("Game (Disk 1 of 2)", "Game (1990)(Maker)(Disk 1 of 2).dim"),
        ("Game", "Game (1990)(Maker)(Disk 1 of 2).dim"),
        ("GAME (DISK A)", "GAME.dim"),
        ("Game", "Game (1990)(Maker)[Side B].dim"),
    ] {
        let list = libretro_list(&[(game, file, &disk)]);
        for state in both_ways(|| Fixture::own_list(&list), X68000, &[("a.hdm", &disk)]) {
            assert_ne!(state, VERIFIED, "{game} / {file}");
        }
    }
}

const X68000: &str = "Sharp X68000";

#[test]
fn one_disk_of_several_is_never_verified_by_the_downloaded_list() {
    let (one, two) = (raw_disk(3), raw_disk(4));
    let list = libretro_list(&[
        (SHORT, FILE_1, &one),
        ("Game (Disk 2) (Disk B)", FILE_2, &two),
    ]);
    let make = || Fixture::downloaded_list(&list);
    assert_eq!(
        both_ways(make, X68000, &[("a.hdm", &one)]),
        ["conflicting"; 2]
    );
    let both: [(&str, &[u8]); 2] = [("a.hdm", &one), ("b.hdm", &two)];
    assert_eq!(both_ways(make, X68000, &both), [VERIFIED; 2]);
}

#[test]
fn exact_files_that_may_not_be_the_whole_game_are_said_to_be_that() {
    let (one, two) = (raw_disk(3), raw_disk(4));
    let list = libretro_list(&[
        (SHORT, FILE_1, &one),
        ("Game (Disk 2) (Disk B)", FILE_2, &two),
    ]);
    let both: [(&str, &[u8]); 3] = [("a.hdm", &one), ("b.hdm", &two), ("read me.txt", b"hello")];
    for disks in [&both[..1], &both[..]] {
        let t = Fixture::own_list(&list).check_disks(disks);
        assert_eq!((t.verified, t.unchecked.len()), (0, 1));
        assert_eq!(t.unchecked[0].reason, EXACT_NOT_WHOLE);
    }
    // Not when something in it is not in the list.
    let t = Fixture::own_list(&list).check_disks(&[("a.hdm", &one), ("b.hdm", &raw_disk(9))]);
    assert_ne!(t.unchecked[0].reason, EXACT_NOT_WHOLE);
}

#[test]
fn a_file_the_downloaded_list_does_not_name_as_whole_is_never_verified() {
    let dim = [&crate::dat::dim_contents::header()[..], &raw_disk(3)].concat();
    let state = |rows: &[(&str, &str, &[u8])]| {
        let list = libretro_list(rows);
        let member = [(rows[0].1, dim.as_slice())];
        both_ways(|| Fixture::downloaded_list(&list), X68000, &member)
    };
    let (one, two) = (raw_disk(3), raw_disk(4));
    // Checked the same way, an ordinary game of one disk is verified.
    let whole = ("Game", "Game (1990)(Maker).dim", &one[..]);
    assert_eq!(state(&[whole]), [VERIFIED; 2]);
    for file in [
        "Game (1990)(Maker)(JP)(Disk A).hfe",
        "Game[X68000](1of2)83.1.raw",
        "Game (1990)(Maker)[city data 2].dim",
        "Game (1990)(Maker)[map data].dim",
        "Game (1990)(Maker)(Something nobody foresaw).dim",
        "Game Part 2 (1990)(Maker).dim",
        "ZZZ-UNK-A.dim",
    ] {
        for state in state(&[("Game", file, &one)]) {
            assert_ne!(state, VERIFIED, "{file}");
        }
    }
    // Nor the game such a file belongs to.
    let states = state(&[whole, ("Game", "Game (1990)(Maker)[map data].dim", &two)]);
    assert!(states.iter().all(|state| state != VERIFIED), "{states:?}");
}

#[test]
fn parts_that_only_show_beside_each_other_are_never_verified() {
    let (one, two) = (raw_disk(3), raw_disk(4));
    let list = libretro_list(&[
        ("Game", "Game (1990)(Maker)[city data 1].dim", &one),
        ("Game", "Game (1990)(Maker)[city data 2].dim", &two),
    ]);
    for state in both_ways(|| Fixture::own_list(&list), X68000, &[("a.hdm", &one)]) {
        assert_ne!(state, VERIFIED);
    }
}

#[test]
fn one_track_is_never_verified_as_the_whole_disc() {
    let track = body(2352 * 20, 7);
    for file in ["Disc Game (USA) (Track 02).bin", "Disc Game (USA).bin"] {
        // The same list does verify a game it has whole.
        let (image, disc) = ("Other Game (USA).cdi", body(4096, 9));
        let list = list_for(
            "Sega - Dreamcast",
            &[
                ("Disc Game (USA)", file, &track),
                ("Other Game (USA)", image, &disc),
            ],
        );
        let make = || Fixture::own_list(&list);
        for state in both_ways(make, "Dreamcast", &[(file, &track)]) {
            assert_ne!(state, VERIFIED, "{file}");
        }
        assert_eq!(
            both_ways(make, "Dreamcast", &[(image, &disc)]),
            [VERIFIED; 2]
        );
    }
}

#[test]
fn a_whole_game_in_one_file_is_verified_either_way() {
    let disk = raw_disk(3);
    for file in [
        "Game (1990)(Maker).dim",
        "Game (1990)(Maker)(Disk 1 of 1)[a].dim",
    ] {
        let list = libretro_list(&[("Game", file, &disk)]);
        for make in [Fixture::own_list, Fixture::downloaded_list] {
            let states = both_ways(|| make(&list), X68000, &[("a.hdm", &disk)]);
            assert_eq!(states, [VERIFIED; 2], "{file}");
        }
    }
    let rom = body(32 * 1024, 5);
    let name = "Cart Game (USA).md";
    let list = list_for(
        "Sega - Mega Drive - Genesis",
        &[("Cart Game (USA)", name, &rom)],
    );
    let states = both_ways(|| Fixture::own_list(&list), "MegaDrive", &[(name, &rom)]);
    assert_eq!(states, [VERIFIED; 2]);
}

#[test]
fn several_disks_are_saved_under_the_games_name() {
    let (one, two) = (raw_disk(3), raw_disk(4));
    let list = libretro_list(&[
        (SHORT, FILE_1, &one),
        ("Game (Disk 2) (Disk B)", FILE_2, &two),
    ]);
    let listed = [as_dim(DISK_1, &one), as_dim(DISK_2, &two)];
    for f in [Fixture::downloaded_list(&list), Fixture::x68000(&listed)] {
        f.check_disks(&[("a.hdm", &one), ("b.hdm", &two)]);
        let facts: serde_json::Value = serde_json::from_str(&f.saved_state(1).unwrap().1).unwrap();
        assert_eq!(
            facts["canonical"]["canonical_dat_name"],
            "Game (1990)(Maker)"
        );
        // The entry that matched is still the one the list has.
        let entry = facts["matched_entries"][0]["game_name"].as_str().unwrap();
        assert!(entry.contains("(Disk 1"), "{entry}");
    }
}

/// An IIGS list belongs to Apple IIGS: the same made-up disk image, matched
/// by a small list, is verified under the right system before the move to
/// Apple IIGS (an Apple II game is not in its population), after it, and
/// the stored result is untouched by the move and by its Undo.
#[test]
fn an_iigs_list_verifies_only_apple_iigs_and_survives_the_move_and_its_undo() {
    let mut f = Fixture::new();
    f.write_dat("Apple IIGS - Games - [2MG]");
    std::fs::create_dir(f.root.join("apple-iigs")).unwrap();
    f.add(
        1,
        "apple-iigs/a.tap",
        Some(b"matching synthetic tape"),
        Some("Apple II"),
    );
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute(
            "UPDATE platform_assignments SET source = 'folder_alias' WHERE archive_id = 1",
            [],
        )
        .unwrap();
    let totals = |platform: &str| {
        preview_library_verification(f.resolved(), f.db.clone(), platform.into(), None).map(
            |preview| {
                preview
                    .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
                    .unwrap()
            },
        )
    };
    // An IIGS list is never used for an Apple II game.
    assert!(totals("Apple II").is_err());
    // The folder name moves the game to Apple IIGS; the check verifies it there.
    let store = f.dir.path().join("store");
    let mut db = Database::open_or_create(&f.db).unwrap();
    let looked = crate::folder_redetect::look_again_if_due(&mut db, &f.db, &store)
        .unwrap()
        .unwrap();
    assert_eq!(looked.set, 1);
    assert_eq!(totals("Apple IIGS").unwrap().verified, 1);
    // Undo puts it back as Apple II; the saved result is still there and an
    // Apple II check still refuses the IIGS list instead of changing it.
    assert_eq!(
        crate::folder_redetect::undo(&mut db, &f.db, &store).unwrap(),
        1
    );
    assert!(totals("Apple II").is_err());
    let kept: i64 = rusqlite::Connection::open(&f.db)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM library_dat_identities WHERE archive_id = 1 \
             AND verification_state = 'verified_single_match'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(kept, 1);
}

/// The library-sized work of a preview is done once per set (`LibraryView`)
/// and the set's rows are looked up by id. A set inside a library that holds
/// other rows must give exactly what a scan of every row gives for those
/// rows: the same eligible games and the same exclusions, in library order,
/// with a row that is no longer in the library reported last.
#[test]
fn a_set_looked_up_by_id_gets_what_a_full_scan_gets_for_its_rows() {
    let f = Fixture::new();
    f.add(1, "a.tap", Some(b"one"), Some("ZX Spectrum"));
    f.add(2, "b.tap", Some(b"two"), Some("ZX Spectrum"));
    f.add(3, "c.tap", None, Some("ZX Spectrum"));
    f.add(4, "d.tap", Some(b"four"), Some("Game Boy"));
    f.add(5, "e.tap", Some(b"five"), None);
    // The set: games 3 and 1 (asked for out of order), game 4 (another
    // system) and game 99 (not in the library). Games 2 and 5 are rows of
    // the library outside the set.
    let set: BTreeMap<i64, PathBuf> = [
        (3, f.root.join("c.tap")),
        (1, f.root.join("a.tap")),
        (4, f.root.join("d.tap")),
        (99, f.root.join("gone.tap")),
    ]
    .into_iter()
    .collect();
    let rows = Database::open_read_only(&f.db)
        .unwrap()
        .load_archives()
        .unwrap();
    let view = LibraryView::new(rows);
    let by_id = preview_rows_verification_in(
        f.resolved(),
        f.db.clone(),
        "ZX Spectrum".into(),
        set.clone(),
        BTreeSet::new(),
        &view,
    )
    .unwrap();
    // Reference: the whole library scanned (the platform population), read
    // for the same four paths only.
    let scan = f.preview();
    let in_set = |path: &Path| set.values().any(|chosen| chosen == path);
    let reason_of = |preview: &VerificationPreview, path: &Path| {
        preview
            .exclusions
            .iter()
            .find(|e| e.path == path)
            .map(|e| e.reason.clone())
    };
    // The same games are eligible, none from outside the set.
    let from_set: BTreeSet<&Path> = by_id.eligible_paths().collect();
    let from_scan: BTreeSet<&Path> = scan.eligible_paths().filter(|p| in_set(p)).collect();
    assert_eq!(from_set, from_scan);
    assert_eq!(from_set, BTreeSet::from([f.root.join("a.tap").as_path()]));
    // The same reason for the rows both can see.
    assert_eq!(
        reason_of(&by_id, &f.root.join("c.tap")),
        reason_of(&scan, &f.root.join("c.tap"))
    );
    assert_eq!(
        reason_of(&by_id, &f.root.join("c.tap")).as_deref(),
        Some("Unavailable file")
    );
    // Order: library order for the rows found, the missing row last, and
    // nothing from the rows outside the set.
    let order: Vec<(PathBuf, String)> = by_id
        .exclusions
        .iter()
        .map(|e| (e.path.clone(), e.reason.clone()))
        .collect();
    assert_eq!(
        order,
        vec![
            (f.root.join("c.tap"), "Unavailable file".to_string()),
            (
                f.root.join("d.tap"),
                "No longer assigned to ZX Spectrum".to_string()
            ),
            (
                f.root.join("gone.tap"),
                "No longer in the library".to_string()
            ),
        ]
    );
    // Four rows of the set were looked at (a, c, d and the one gone); the
    // library's other rows, 2 and 5, were not.
    assert_eq!(by_id.selected_games, 4);
    assert_eq!(by_id.eligible_games, 1);
}

/// The owner's cases for an archive that gave no result (2026-12-29), once the
/// read itself was not the cause: a file cut short, a file damaged inside, a
/// kind not supported. Each says so in its own words.
#[test]
fn an_archive_without_a_result_says_whether_it_is_incomplete_damaged_or_not_supported() {
    use crate::dat::archive::{
        ArchiveMemberSourceError as Open, ArchiveMemberStatus, ArchivePassCompletion,
        ArchivePassStopReason,
    };
    let dir = tempfile::tempdir().unwrap();
    let whole = dir.path().join("whole.zip");
    let bytes = crate::synthetic_media::stored_zip(&[("game.bin", &[7u8; 4096])]);
    std::fs::write(&whole, &bytes).unwrap();
    let cut = dir.path().join("cut.zip");
    std::fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();
    let why = |path: &Path, reason| {
        let archive = crate::dat::sources::audit_run::DatArchiveAudit {
            archive_path: path.to_path_buf(),
            outer_identity: None,
            format: "zip".into(),
            total_members: 1,
            completion: ArchivePassCompletion::Incomplete { reason },
            members: Vec::new(),
            combined_identity: None,
        };
        archive_not_read(path, &archive)
    };
    let opening = |error: Open| ArchivePassStopReason::SourceError {
        detail: format!("{error:?}"),
    };
    let corrupt = || {
        opening(Open::Corrupt {
            detail: "could not find the end of the central directory".into(),
        })
    };
    // Cut short: told by the file itself, whatever the reader called it.
    assert_eq!(why(&cut, corrupt()), INCOMPLETE_DOWNLOAD);
    // Its directory is whole, but the reader found it damaged.
    assert_eq!(why(&whole, corrupt()), DAMAGED_ARCHIVE);
    assert_eq!(
        why(
            &whole,
            ArchivePassStopReason::MemberRefused {
                index: 0,
                status: ArchiveMemberStatus::Corrupt {
                    detail: "checksum".into()
                },
            }
        ),
        DAMAGED_ARCHIVE
    );
    // Encrypted or packed in a way EmuWiz does not read.
    assert_eq!(why(&whole, opening(Open::Encrypted)), UNSUPPORTED_FORMAT);
    assert_eq!(
        why(
            &whole,
            opening(Open::Unsupported {
                detail: "a method".into()
            })
        ),
        UNSUPPORTED_FORMAT
    );
    assert_eq!(
        why(
            &whole,
            ArchivePassStopReason::MemberRefused {
                index: 0,
                status: ArchiveMemberStatus::UnsupportedCodec {
                    method: "PPMd".into()
                },
            }
        ),
        UNSUPPORTED_FORMAT
    );
    // The four words are plainly different.
    let all = [
        INCOMPLETE_DOWNLOAD,
        DAMAGED_ARCHIVE,
        UNSUPPORTED_FORMAT,
        STORAGE_FAILED,
    ];
    for (i, one) in all.iter().enumerate() {
        for other in &all[i + 1..] {
            assert_ne!(one.split(':').next(), other.split(':').next());
        }
    }
}

/// GameCube discs kept as `.rvz` against a Redump list of `.iso` files: the
/// disc inside is compared, a disc no list has is a real "in none", and a
/// file that cannot be read is neither.
#[test]
fn a_gamecube_rvz_is_compared_by_the_disc_inside_it() {
    use crate::dat::rvz_disc::{self, tests as made_up};
    use sha1::Digest;
    let mut f = Fixture::new();
    f.write_dat("unused");
    let file = |salt| made_up::rvz(&made_up::disc(salt), &Default::default());
    let (listed, unlisted) = (file(3), file(4));
    let disc = made_up::as_nod_reads(&listed);
    let sha1: String = sha1::Sha1::digest(&disc)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let list = |extension: &str, sha1: &str| {
        format!(
            "<datafile><header><name>Nintendo - GameCube - Datfile</name><description>Nintendo - GameCube - Datfile</description><version>1</version><author>redump.org</author><homepage>redump.org</homepage></header><game name=\"Synthetic Disc (Europe)\"><rom name=\"Synthetic Disc (Europe).{extension}\" size=\"{}\" sha1=\"{sha1}\"/></game></datafile>",
            disc.len()
        )
    };
    std::fs::write(&f.dat, list("iso", &sha1)).unwrap();
    f.add(1, "A name of my own.rvz", Some(&listed), Some("GameCube"));
    f.add(2, "Other.rvz", Some(&unlisted), Some("GameCube"));
    f.add(
        3,
        "Cut short.rvz",
        Some(&listed[..listed.len() / 2]),
        Some("GameCube"),
    );
    let preview = || {
        preview_library_verification(f.resolved(), f.db.clone(), "GameCube".into(), None).unwrap()
    };
    let run = || {
        preview()
            .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
            .unwrap()
    };
    let wii = made_up::Lies {
        kind: Some(2),
        ..Default::default()
    };
    let wii = made_up::rvz(&made_up::disc(5), &wii);
    f.add(5, "Wii inside.rvz", Some(&wii), Some("GameCube"));
    let totals = run();
    assert_eq!(
        (totals.verified, totals.no_match, totals.not_checked),
        (1, 1, 2),
        "{totals:?}"
    );
    let why = |totals: &VerificationTotals, name: &str| {
        let found = totals.unchecked.iter().find(|one| one.path.ends_with(name));
        found.map(|one| one.reason.clone())
    };
    assert_eq!(
        why(&totals, "Cut short.rvz").as_deref(),
        Some(rvz_disc::NOT_READ)
    );
    assert_eq!(
        why(&totals, "Wii inside.rvz").as_deref(),
        Some(rvz_disc::NOT_SUPPORTED)
    );
    for reason in [rvz_disc::NOT_READ, rvz_disc::NOT_SUPPORTED] {
        assert!(crate::dat::reaudit::reason_is_definitive(reason));
    }
    assert_eq!(
        crate::dat::collection_counts::plain_unsettled_reason(&format!(
            "Not settled by Redump: {}",
            rvz_disc::NOT_READ
        )),
        rvz_disc::NOT_READ_CAUSE
    );
    // The game is named as the disc, and verified by the disc's own SHA-1.
    let db = Database::open_read_only(&f.db).unwrap();
    let saved = db.library_dat_identities_for_item(1).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(
        saved[0].canonical.canonical_dat_name.as_deref(),
        Some("Synthetic Disc (Europe)")
    );
    // What is kept as the file's checksum is the file's, not the disc's.
    assert_ne!(saved[0].audited_hashes.sha1.as_deref(), Some(sha1.as_str()));

    // A list of other discs never names the first one.
    std::fs::write(&f.dat, list("iso", &"ab".repeat(20))).unwrap();
    let totals = run();
    assert_eq!((totals.verified, totals.no_match), (0, 2), "{totals:?}");
    // The same file as a Wii game is not read at all.
    f.add(4, "Wii.rvz", Some(&listed), Some("Wii"));
    assert!(
        !rvz_disc::is_gamecube_rvz(&f.root.join("Wii.rvz"), Some("Wii")),
        "Wii discs are left out"
    );
}

/// The words for a disc that was read and is in no list.
#[test]
fn a_disc_in_no_list_is_called_a_disc() {
    use crate::dat::game_check::{CheckWhy, GameCheck};
    let check = GameCheck {
        why: CheckWhy::NoMatch,
    };
    let said = check.sentence_for(Path::new("/games/Disc.rvz"));
    assert!(said.contains("this disc is in none of the lists"), "{said}");
    assert_eq!(
        check.sentence_for(Path::new("/games/Game.sfc")),
        check.sentence()
    );
}

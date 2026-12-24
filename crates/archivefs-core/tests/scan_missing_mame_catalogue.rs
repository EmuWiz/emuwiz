//! A folder scan that already finished is never turned into a failure because
//! the MAME catalogue used for the arcade follow-up check is missing,
//! unreadable or the wrong file. The scan succeeds, earlier saved arcade
//! results stay exactly as they were, and a scan that found arcade games says
//! so in one plain sentence. A scan without arcade games says nothing.
//!
//! Every file here is a private temporary one; the DAT settings live in the
//! test program's own private config folder.

archivefs_core::install_test_environment!();

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use archivefs_core::dat::mame_arcade_join::{
    ArcadeJoinClass, ArcadeJoinEvidence, ArcadeJoinReport, ArcadeJoinSummary,
};
use archivefs_core::dat::sources::default_dat_sources_config_path;
use archivefs_core::{
    Database, ScanPersistSummary, scan_all_enabled_sources_at, scan_source_folder_at,
};

/// The DAT settings file is one per test program: scenarios take turns.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const SEEDED_DIGEST: &str = "digest-saved-earlier";

struct Scene {
    _temp: tempfile::TempDir,
    config: PathBuf,
    database: PathBuf,
    games: PathBuf,
}

fn scene(with_arcade_folder: bool) -> Scene {
    let temp = tempfile::tempdir().unwrap();
    let games = temp.path().join("games");
    fs::create_dir_all(&games).unwrap();
    fs::write(games.join("Made Up Game.zip"), b"made up bytes").unwrap();
    if with_arcade_folder {
        fs::create_dir_all(games.join("arcade")).unwrap();
        fs::write(games.join("arcade/madeup.zip"), b"made up arcade bytes").unwrap();
    }
    let config = temp.path().join("config.toml");
    fs::write(
        &config,
        format!(
            "mount_root = \"{}\"\nratarmount_bin = \"ratarmount\"\n\n[[source]]\npath = \"{}\"\nenabled = true\n",
            temp.path().join("mounts").display(),
            games.display()
        ),
    )
    .unwrap();
    let database = temp.path().join("library.sqlite3");
    // An arcade check saved by an earlier scan.
    let mut db = Database::open_or_create(&database).unwrap();
    db.persist_mame_arcade_join(&saved_report()).unwrap();
    Scene {
        _temp: temp,
        config,
        database,
        games,
    }
}

fn saved_report() -> ArcadeJoinReport {
    ArcadeJoinReport {
        dat_path: PathBuf::from("mame-0.174.dat"),
        dat_sha256: SEEDED_DIGEST.into(),
        dat_version: "0.174".into(),
        dat_machine_count: 1,
        scan_root: PathBuf::from("arcade"),
        evidence: vec![ArcadeJoinEvidence {
            logical_set_name: "madeup".into(),
            dat_set_name: Some("madeup".into()),
            class: ArcadeJoinClass::ExactSetMatch,
            description: Some("Made Up".into()),
            manufacturer: None,
            year: None,
            clone_of: None,
            rom_of: None,
            parent_description: None,
            runnable: Some("yes".into()),
            mechanical: false,
            is_bios: false,
            is_device: false,
            disk_declarations: Some(Vec::new()),
            expected_member_count: 0,
            members: Vec::new(),
            dependencies: Vec::new(),
            launchable_normal_game: true,
            dat_version: "0.174".into(),
            dat_sha256: SEEDED_DIGEST.into(),
            dat_path: "mame-0.174.dat".into(),
            audited_at: "earlier".into(),
        }],
        summary: ArcadeJoinSummary::default(),
        layout_estimate: "split".into(),
    }
}

fn dat_settings(text: &str) {
    let path = default_dat_sources_config_path().unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn catalogue_entry(file: &Path) -> String {
    format!(
        "[[sources]]\nid = \"mame-0-174-arcade-xml\"\ndisplay_name = \"MAME.0.174.Arcade.XML.dat\"\npath = \"{}\"\nkind = \"file\"\nenabled = true\n",
        file.display()
    )
}

fn saved_results_unchanged(scene: &Scene) {
    let db = Database::open_or_create(&scene.database).unwrap();
    assert!(db.mame_arcade_join_exists_for_dat(SEEDED_DIGEST).unwrap());
    let rows = db.mame_arcade_join_for_dat(SEEDED_DIGEST).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].audited_at, "earlier",
        "not refreshed as checked now"
    );
}

fn both_scans(scene: &Scene) -> [ScanPersistSummary; 2] {
    [
        scan_source_folder_at(&scene.config, &scene.database, &scene.games, "test-one").unwrap(),
        scan_all_enabled_sources_at(&scene.config, &scene.database, "test-all").unwrap(),
    ]
}

#[test]
fn a_missing_catalogue_file_does_not_fail_the_scan_and_says_so() {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let scene = scene(true);
    let missing = scene.games.join("not-there/MAME.0.174.Arcade.XML.dat");
    dat_settings(&catalogue_entry(&missing));
    for summary in both_scans(&scene) {
        let note = summary
            .arcade_check_note
            .expect("a sentence for the person");
        assert!(note.starts_with("Arcade games were not checked"), "{note}");
        assert!(note.contains("could not be found"), "{note}");
        assert!(note.contains("DAT Catalogues"), "{note}");
        assert!(summary.folder_errors.is_empty());
    }
    saved_results_unchanged(&scene);
    // The folder itself was scanned and kept.
    let db = Database::open_or_create(&scene.database).unwrap();
    assert!(
        db.load_archives()
            .unwrap()
            .iter()
            .any(|a| a.absolute_path.ends_with("Made Up Game.zip"))
    );
}

#[test]
fn a_wrong_catalogue_file_is_skipped_the_same_way() {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let scene = scene(true);
    let wrong = scene.games.join("MAME.0.174.Arcade.XML.dat");
    fs::write(&wrong, b"<datafile></datafile>").unwrap();
    dat_settings(&catalogue_entry(&wrong));
    for summary in both_scans(&scene) {
        let note = summary
            .arcade_check_note
            .expect("a sentence for the person");
        assert!(note.contains("not the expected one"), "{note}");
    }
    saved_results_unchanged(&scene);
}

#[test]
fn unreadable_dat_settings_do_not_fail_the_scan_either() {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let scene = scene(true);
    dat_settings("this is = [not valid toml");
    for summary in both_scans(&scene) {
        let note = summary
            .arcade_check_note
            .expect("a sentence for the person");
        assert!(note.contains("settings could not be read"), "{note}");
    }
    saved_results_unchanged(&scene);
}

#[test]
fn a_scan_without_arcade_games_never_looks_at_the_catalogue_and_says_nothing() {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let scene = scene(false);
    // Both a missing catalogue and unreadable settings would be a problem
    // only for a scan that has arcade games.
    dat_settings(&catalogue_entry(&scene.games.join("not-there.dat")));
    for summary in both_scans(&scene) {
        assert_eq!(summary.arcade_check_note, None);
    }
    dat_settings("this is = [not valid toml");
    for summary in both_scans(&scene) {
        assert_eq!(summary.arcade_check_note, None);
    }
    saved_results_unchanged(&scene);
}

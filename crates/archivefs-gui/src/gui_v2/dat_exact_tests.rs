//! A saved exact DAT match makes a game verified in GUI-v2 with no click.
//! Everything runs through the real audit and save path on a temp database.

pub(super) fn catalogues(
    path: &std::path::Path,
) -> Result<
    std::collections::HashMap<
        String,
        archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
    >,
    String,
> {
    with_inputs(path, |inputs| {
        Ok(archivefs_core::dat::configured_catalogues::configured_catalogues(inputs))
    })
}

/// The one count of the collection, as Activity and Identify Games show it.
pub(super) fn counts(
    path: &std::path::Path,
) -> Result<archivefs_core::dat::collection_counts::CollectionCounts, String> {
    with_inputs(path, |inputs| {
        archivefs_core::dat::collection_counts::collection_counts(path, inputs)
    })
}

fn with_inputs<T>(
    path: &std::path::Path,
    work: impl FnOnce(
        archivefs_core::dat::catalogue_selection::CatalogueInventoryInputs<'_>,
    ) -> Result<T, String>,
) -> Result<T, String> {
    let config = archivefs_core::dat::sources::load_dat_sources_config_from(
        path.with_file_name("dat_sources.toml"),
    )
    .map_err(|error| error.to_string())?;
    let (local, problems) = archivefs_core::dat::sources::DatSourceRegistry::from_config(&config);
    assert!(problems.is_empty(), "{problems:?}");
    work(
        archivefs_core::dat::catalogue_selection::CatalogueInventoryInputs {
            local_registry: &local,
            managed_sources: &Default::default(),
            managed_root: &path.with_file_name("managed-dats"),
            limits: Default::default(),
        },
    )
}

pub(super) fn load_library(path: &std::path::Path) -> Result<super::library::Library, String> {
    super::backend::load_library_with_catalogues(path, &catalogues(path)?)
}

use super::library::{Game, Library};
use archivefs_core::Database;
use archivefs_core::dat::sources::DatSourceKind;
use archivefs_core::dat::sources::audit_cache::AuditCacheConfig;
use archivefs_core::dat::sources::audit_run::{DatAuditRequest, run_dat_audit_with_cache};
use archivefs_core::safe_read::TrustedRoots;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::AtomicBool;

const SOURCE: &str = "165";

fn hashes(path: &Path) -> archivefs_core::identity_source::hashing::LocalHashes {
    archivefs_core::identity_source::hashing::hash_file_reporting(
        path,
        &TrustedRoots::none(),
        None,
        &|_| {},
    )
    .unwrap()
}

pub(super) struct Fixture {
    _dir: tempfile::TempDir,
    pub(super) db: std::path::PathBuf,
    roms: std::path::PathBuf,
    dat: std::path::PathBuf,
}

/// `exact` names are DAT-listed with SHA-256; the extras cover every state
/// that must not verify a game.
pub(super) fn fixture(exact: &[String]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let mut games = String::new();
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let put = |name: &str, body: &[u8]| {
        std::fs::write(roms.join(name), body).unwrap();
        hashes(&roms.join(name))
    };
    for name in exact {
        let body = format!("exact rom {name}").into_bytes();
        let found = put(&format!("{name}.gbc"), &body);
        games += &format!(
            "<game name=\"{name}\"><rom name=\"{name}.gbc\" size=\"{}\" sha1=\"{}\"/></game>",
            body.len(),
            found.sha1
        );
        files.push((format!("{name}.gbc"), body));
    }
    // Two DAT games share one ROM hash: ExactMultipleCandidates.
    let shared = b"shared rom".to_vec();
    let found = put("ambiguous.gbc", &shared);
    for twin in ["Twin A (USA)", "Twin B (USA)"] {
        games += &format!(
            "<game name=\"{twin}\"><rom name=\"{twin}.gbc\" size=\"{}\" sha1=\"{}\"/></game>",
            shared.len(),
            found.sha1
        );
    }
    files.push(("ambiguous.gbc".into(), shared));
    // CRC32 + size only: Probable at best.
    let weak = b"weak rom".to_vec();
    let found = put("probable.gbc", &weak);
    games += &format!(
        "<game name=\"Weak (USA)\"><rom name=\"Weak (USA).gbc\" size=\"{}\" crc=\"{}\"/></game>",
        weak.len(),
        found.crc32
    );
    files.push(("probable.gbc".into(), weak));
    put("unlisted.gbc", b"not in any dat");
    files.push(("unlisted.gbc".into(), b"not in any dat".to_vec()));
    let dat = dir.path().join("gbc.dat");
    std::fs::write(
        &dat,
        format!(
            "<?xml version=\"1.0\"?><datafile><header><name>Nintendo - Game Boy Color</name>\
             <description>Nintendo - Game Boy Color</description><version>1</version>\
             <author>No-Intro</author><homepage>No-Intro</homepage></header>{games}</datafile>"
        ),
    )
    .unwrap();

    let mut registry = archivefs_core::dat::sources::DatSourceRegistry::new();
    registry
        .add(archivefs_core::dat::sources::DatSourceEntry::new(
            SOURCE.into(),
            "Synthetic No-Intro".into(),
            dat.clone(),
            DatSourceKind::File,
        ))
        .unwrap();
    archivefs_core::dat::sources::save_dat_sources_config_to(
        dir.path().join("dat_sources.toml"),
        &registry.to_config(),
    )
    .unwrap();
    let db = dir.path().join("library.sqlite3");
    Database::open_or_create(&db).unwrap().close().unwrap();
    let connection = rusqlite::Connection::open(&db).unwrap();
    connection
        .execute(
            "INSERT INTO source_folders(id,path,first_seen_at,last_seen_in_config_at) VALUES(1,?1,'now','now')",
            [roms.as_os_str().as_bytes()],
        )
        .unwrap();
    for (index, (name, bytes)) in files.iter().enumerate() {
        connection.execute(
            "INSERT INTO archives(id,source_folder_id,relative_path,absolute_path_cached,file_name_cached,archive_kind,display_name,normalized_name,size_bytes,first_seen_at,last_seen_at,created_at,updated_at)
             VALUES(?1,1,?2,?3,?2,'direct_game_image',?4,?4,?5,'now','now','now','now')",
            rusqlite::params![index as i64 + 1, name.as_bytes(), roms.join(name).as_os_str().as_bytes(), name, bytes.len() as i64],
        ).unwrap();
        // The system a scan gives a `.gbc` file, recorded as the extension
        // detector records it: a result is saved only for a game on a system
        // the catalogue speaks for (owner policy 2026-11-26). `unlisted.gbc`
        // keeps no system, so its "not in this catalogue" says nothing.
        if name != "unlisted.gbc" {
            connection.execute(
                "INSERT INTO platform_assignments(archive_id,platform,source,is_current,assigned_at) VALUES(?1,'Game Boy Color','registry_detector',1,'now')",
                [index as i64 + 1],
            ).unwrap();
        }
    }
    drop(connection);
    Fixture {
        _dir: dir,
        db,
        roms,
        dat,
    }
}

pub(super) fn audit_and_save(fixture: &Fixture) {
    audit_and_save_as(fixture, None);
}

/// [`audit_and_save`] with the catalogue configured for `platform`, as a
/// person sets it on the DAT page.
pub(super) fn audit_and_save_as(fixture: &Fixture, platform: Option<&str>) {
    let request = DatAuditRequest {
        source_id: SOURCE.into(),
        source_display_name: "No-Intro: Nintendo - Game Boy Color".into(),
        dat_path: fixture.dat.clone(),
        dat_kind: DatSourceKind::File,
        scan_root: fixture.roms.clone(),
        limits: Default::default(),
        policy: None,
        platform: platform.map(str::to_string),
    };
    let outcome = run_dat_audit_with_cache(
        &request,
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        &|_| {},
        AuditCacheConfig::Disabled,
    )
    .unwrap();
    let mut database = Database::open_or_create(&fixture.db).unwrap();
    database
        .persist_library_dat_identities_from_audit(&outcome)
        .unwrap();
}

pub(super) fn names(count: usize) -> Vec<String> {
    // Beta/Demo/Proto/Sample entries are exact matches like any other.
    let tags = ["", " (Beta)", " (Demo)", " (Proto)", " (Sample)"];
    (0..count)
        .map(|index| format!("Game {index:02} (USA){}", tags[index % tags.len()]))
        .collect()
}

fn state_of(fixture: &Fixture, file: &str) -> Option<String> {
    rusqlite::Connection::open(&fixture.db)
        .unwrap()
        .query_row(
            "SELECT l.verification_state FROM library_dat_identities l JOIN archives a ON a.id = l.archive_id WHERE a.display_name = ?1",
            [file],
            |row| row.get::<_, String>(0),
        )
        .ok()
}

#[test]
fn eighty_exact_dat_matches_are_all_verified_without_a_click() {
    let exact = names(80);
    let fixture = fixture(&exact);
    audit_and_save(&fixture);
    let library = load_library(&fixture.db).unwrap();

    let verified: Vec<_> = library
        .games
        .iter()
        .filter(|game| exact.iter().any(|name| game.title == format!("{name}.gbc")))
        .collect();
    assert_eq!(verified.len(), 80);
    for game in verified {
        assert!(game.archive.identity_report.is_none());
        assert!(game.identified, "{} should be verified", game.title);
        assert_eq!(game.identity_summary(), "Verified");
        assert_ne!(game.status(), "Not checked yet");
        assert_eq!(
            game.dat_exact_label().as_deref(),
            Some("Exact No-Intro match")
        );
    }
}

#[test]
fn only_a_single_exact_match_verifies_a_game() {
    let fixture = fixture(&names(2));
    audit_and_save(&fixture);
    // The states below really were persisted (or withheld), and none verifies.
    assert_eq!(
        state_of(&fixture, "Game 00 (USA).gbc").as_deref(),
        Some("verified_single_match")
    );
    assert_ne!(
        state_of(&fixture, "ambiguous.gbc").as_deref(),
        Some("verified_single_match")
    );
    assert_ne!(
        state_of(&fixture, "probable.gbc").as_deref(),
        Some("verified_single_match")
    );
    assert_ne!(
        state_of(&fixture, "unlisted.gbc").as_deref(),
        Some("verified_single_match")
    );

    let library = load_library(&fixture.db).unwrap();
    // Saved evidence is shown for what it is; none of it is a verification.
    for (file, label) in [
        ("ambiguous.gbc", "Ambiguous match"),
        ("probable.gbc", "Possible match"),
        // The fixture leaves `unlisted.gbc` with no system (a scan would put
        // it on GBC), so "not in this catalogue" is not evidence about it
        // (`negative_dat_result_applies`).
        ("unlisted.gbc", "Unknown platform"),
    ] {
        let game = library
            .games
            .iter()
            .find(|game| game.title == file)
            .unwrap();
        assert!(!game.identified, "{file} must not be verified");
        assert_eq!(game.identity_summary(), label, "{file}");
        assert!(game.dat_exact_label().is_none());
    }
}

/// A "not in this catalogue" result counts only for a game on the
/// catalogue's own platform: then it is shown, never as verified.
#[test]
fn a_same_platform_no_match_is_shown_and_another_platforms_is_not() {
    let fixture = fixture(&names(1));
    let connection = rusqlite::Connection::open(&fixture.db).unwrap();
    let set_platform = |platform: &str| {
        connection
            .execute_batch(&format!(
                "UPDATE platform_assignments SET is_current = 0; \
                 INSERT INTO platform_assignments(archive_id,platform,source,is_current,assigned_at) \
                 SELECT id,'{platform}','manual',1,'now' FROM archives;"
            ))
            .unwrap();
    };
    // Classified before the audit, as a scan would have done.
    set_platform("Game Boy Color");
    audit_and_save(&fixture);
    assert_eq!(
        state_of(&fixture, "unlisted.gbc").as_deref(),
        Some("no_match")
    );
    let label = |library: &Library| {
        library
            .games
            .iter()
            .find(|game| game.title == "unlisted.gbc")
            .map(|game| (game.identified, game.identity_summary()))
    };
    assert_eq!(
        label(&load_library(&fixture.db).unwrap()),
        Some((false, "Platform recognised · Catalogue match unavailable"))
    );
    // Reclassified to another platform: the saved row stays, as history only.
    set_platform("Game Boy Advance");
    assert_eq!(
        state_of(&fixture, "unlisted.gbc").as_deref(),
        Some("no_match")
    );
    assert_eq!(
        label(&load_library(&fixture.db).unwrap()),
        Some((false, "Platform recognised · Game not yet identified"))
    );
}

#[test]
fn corrupt_zip_is_not_checked_in_library_and_has_no_definitive_attention_negative() {
    let fixture = fixture(&names(1));
    let path = fixture.roms.join("broken.zip");
    std::fs::write(&path, b"PK\x03\x04unreadable archive control").unwrap();
    let connection = rusqlite::Connection::open(&fixture.db).unwrap();
    connection.execute(
        "INSERT INTO archives(id,source_folder_id,relative_path,absolute_path_cached,file_name_cached,archive_kind,display_name,normalized_name,first_seen_at,last_seen_at,created_at,updated_at)
         VALUES(100,1,CAST('broken.zip' AS BLOB),?1,CAST('broken.zip' AS BLOB),'zip','broken.zip','broken.zip','now','now','now','now')",
        [path.as_os_str().as_bytes()],
    ).unwrap();
    connection
        .execute_batch(
            "UPDATE platform_assignments SET is_current = 0;
         INSERT INTO platform_assignments(archive_id,platform,source,is_current,assigned_at)
         SELECT id,'Game Boy Color','manual',1,'now' FROM archives;",
        )
        .unwrap();
    drop(connection);
    audit_and_save(&fixture);
    assert_eq!(
        state_of(&fixture, "broken.zip").as_deref(),
        Some("no_usable_evidence")
    );
    let library = load_library(&fixture.db).unwrap();
    let broken = library
        .games
        .iter()
        .find(|game| game.title == "broken.zip")
        .unwrap();
    assert_eq!(
        broken.identity_summary(),
        "Platform recognised · Game not yet identified"
    );
    assert!(!broken.identified);
    assert!(broken.dat_exact_label().is_none());
    let unlisted = library
        .games
        .iter()
        .find(|game| game.title == "unlisted.gbc")
        .unwrap();
    assert_eq!(
        unlisted.identity_summary(),
        "Platform recognised · Catalogue match unavailable"
    );
    let db = Database::open_read_only(&fixture.db).unwrap();
    let attention = db.attention_snapshot().unwrap();
    let dat_items: Vec<_> = attention
        .items()
        .filter(|item| item.category == archivefs_core::attention::AttentionCategory::Dat)
        .collect();
    // Needs Attention combines verdict groups into one platform card. Its
    // total also includes the fixture's ambiguous record; the explanations
    // retain each verdict's own count, so the corrupt ZIP is not a no-match.
    assert_eq!(dat_items.len(), 1);
    assert_eq!(dat_items[0].affected_count, 3);
    assert!(
        dat_items[0]
            .summary
            .contains("1 saved identity records. No DAT entry matched the recorded evidence.")
    );
    assert!(dat_items[0].summary.contains(
        "1 saved identity records. There is not enough verified evidence to establish DAT authority."
    ));
}

/// A system taken back lets the games checked with that list be checked again,
/// and leaves the results of every other list alone.
#[test]
fn undo_of_a_system_has_the_games_of_that_list_checked_again() {
    use crate::dat_sources_page::{DatSourcesPageAction, DatSourcesPageState};
    let fixture = fixture(&names(3));
    audit_and_save(&fixture);
    let mut database = Database::open_or_create(&fixture.db).unwrap();
    let ids: Vec<i64> = load_library(&fixture.db)
        .unwrap()
        .games
        .iter()
        .filter(|game| game.identified)
        .map(|game| game.archive.id)
        .collect();
    assert!(!ids.is_empty());
    for id in &ids {
        let mut other = database
            .library_dat_identity_for_item(*id, SOURCE)
            .unwrap()
            .unwrap();
        other.source.source_id = "other".into();
        database.persist_library_dat_identity(*id, &other).unwrap();
    }
    drop(database);

    let config = fixture.db.with_file_name("dat_sources.toml");
    let list = |id: &str| {
        format!(
            "[[sources]]\nid = \"{id}\"\ndisplay_name = \"{id}\"\npath = \"{}\"\n\
             kind = \"file\"\nenabled = true\npriority = 100\n\n",
            fixture.dat.display()
        )
    };
    std::fs::write(&config, list(SOURCE)).unwrap();
    let mut page = DatSourcesPageState::load(config.clone(), Vec::new(), TrustedRoots::none())
        .with_database_path(Some(fixture.db.clone()));
    for platform in ["Game Boy Color", ""] {
        page.apply(DatSourcesPageAction::AssignPlatformNow {
            id: SOURCE.into(),
            platform: platform.into(),
        });
        let said = page.take_platform_assignment().unwrap();
        assert!(said.is_ok(), "{said:?}");
        let connection = rusqlite::Connection::open(&fixture.db).unwrap();
        let waits = |source: &str| -> i64 {
            connection
                .query_row(
                    "SELECT COUNT(*) FROM library_dat_identities
                     WHERE dat_source_id = ?1 AND revision_marked_stale = 1",
                    [source],
                    |row| row.get(0),
                )
                .unwrap()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while platform.is_empty() && waits(SOURCE) == 0 {
            assert!(std::time::Instant::now() < deadline, "never marked");
            page.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(waits(SOURCE) > 0, platform.is_empty());
        assert_eq!(waits("other"), 0);
    }

    // EmuWiz was closed before a list's results were marked.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let note = config.with_file_name("suggested_systems.json");
    let noted = || {
        std::fs::read_to_string(&note)
            .unwrap()
            .contains("still_to_mark")
    };
    while noted() {
        assert!(std::time::Instant::now() < deadline, "the note stays");
        page.poll();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    std::fs::write(&note, r#"{"catalogues":[],"still_to_mark":["other"]}"#).unwrap();
    assert!(noted());
    let mut page = DatSourcesPageState::load(config, Vec::new(), TrustedRoots::none())
        .with_database_path(Some(fixture.db.clone()));
    while noted() {
        assert!(
            std::time::Instant::now() < deadline,
            "the next start did not finish it"
        );
        page.poll();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let connection = rusqlite::Connection::open(&fixture.db).unwrap();
    let left: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM library_dat_identities
             WHERE dat_source_id = 'other' AND revision_marked_stale = 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
}

/// EmuWiz was closed after lists were saved and before what was verified was
/// carried over to them: nothing is shown as unverified meanwhile, and the next
/// start finishes it.
#[test]
fn a_start_finishes_carrying_results_over_to_lists_saved_before() {
    use crate::dat_sources_page::DatSourcesPageState;
    let fixture = fixture(&names(3));
    audit_and_save(&fixture);
    let rows = |more: &str| -> i64 {
        rusqlite::Connection::open(&fixture.db)
            .unwrap()
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM library_dat_identities
                     WHERE verification_state = 'verified_single_match' AND {more}"
                ),
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    let verified = rows("revision_marked_stale = 0");
    assert!(verified > 0);
    // The same list, entered under another name.
    let config = fixture.db.with_file_name("dat_sources.toml");
    std::fs::write(
        &config,
        format!(
            "[[sources]]\nid = \"renewed\"\ndisplay_name = \"renewed\"\npath = \"{}\"\n\
             kind = \"file\"\nenabled = true\npriority = 100\n\n",
            fixture.dat.display()
        ),
    )
    .unwrap();
    let note = config.with_file_name("suggested_systems.json");
    std::fs::write(&note, r#"{"catalogues":[],"still_to_carry":["renewed"]}"#).unwrap();
    let mut page = DatSourcesPageState::load(config, Vec::new(), TrustedRoots::none())
        .with_database_path(Some(fixture.db.clone()));
    assert!(page.results_are_moving(), "a check waits for it");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while page.results_are_moving() {
        assert!(std::time::Instant::now() < deadline, "never finished");
        assert_eq!(rows("revision_marked_stale = 0"), verified);
        page.poll();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(rows("dat_source_id = 'renewed'"), verified);
    assert_eq!(rows("revision_marked_stale = 0"), verified);
    assert!(
        !std::fs::read_to_string(&note)
            .unwrap()
            .contains("still_to_carry")
    );
}

/// The same list got a new place and another system in one save: its content is
/// the same, but what was found for the former system is checked again. The
/// mark is made after the carry-over, which would take it off.
#[test]
fn a_list_for_another_system_now_is_marked_although_its_content_is_the_same() {
    use crate::dat_sources_page::{DatSourcesPageAction, DatSourcesPageState};
    let fixture = fixture(&names(3));
    audit_and_save(&fixture);
    let waits = || -> (i64, i64) {
        rusqlite::Connection::open(&fixture.db)
            .unwrap()
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(revision_marked_stale), 0)
                 FROM library_dat_identities WHERE dat_source_id = ?1",
                [SOURCE],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    };
    let (all, marked) = waits();
    assert!(all > 0);
    assert_eq!(marked, 0);
    let moved = fixture.dat.with_file_name("moved.dat");
    std::fs::copy(&fixture.dat, &moved).unwrap();
    let config = fixture.db.with_file_name("dat_sources.toml");
    std::fs::write(
        &config,
        format!(
            "[[sources]]\nid = \"{SOURCE}\"\ndisplay_name = \"{SOURCE}\"\npath = \"{}\"\n\
             kind = \"file\"\nenabled = true\npriority = 100\nplatform = \"Game Boy\"\n\n",
            fixture.dat.display()
        ),
    )
    .unwrap();
    let mut page = DatSourcesPageState::load(config, Vec::new(), TrustedRoots::none())
        .with_database_path(Some(fixture.db.clone()));
    page.draft_for_tests(SOURCE, &moved, "Game Boy Color");
    page.apply(DatSourcesPageAction::Save);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while page.results_are_moving() {
        assert!(std::time::Instant::now() < deadline, "never finished");
        page.poll();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(waits(), (all, all));
}

#[test]
fn a_stale_exact_row_does_not_verify_a_game() {
    let fixture = fixture(&names(3));
    audit_and_save(&fixture);
    assert!(
        load_library(&fixture.db)
            .unwrap()
            .games
            .iter()
            .any(|game| game.identified)
    );
    Database::open_or_create(&fixture.db)
        .unwrap()
        .mark_library_dat_identities_stale_for_source(SOURCE)
        .unwrap();
    let library = load_library(&fixture.db).unwrap();
    assert!(library.games.iter().all(|game| !game.identified));
    assert!(library.games.iter().all(|game| game.identity_summary()
        == if game.platform == super::library::UNKNOWN_PLATFORM {
            "Unknown platform"
        } else {
            "Platform recognised · Game not yet identified"
        }));
}

#[test]
fn a_row_with_no_recorded_catalogue_is_not_given_a_provider_name() {
    let fixture = fixture(&names(1));
    audit_and_save(&fixture);
    rusqlite::Connection::open(&fixture.db)
        .unwrap()
        .execute("UPDATE library_dat_identities SET dat_ecosystem = NULL", [])
        .unwrap();
    let library = load_library(&fixture.db).unwrap();
    let game = library.games.iter().find(|game| game.identified).unwrap();
    assert_eq!(game.dat_exact_label().as_deref(), Some("Exact DAT match"));
}

#[test]
fn scan_time_identity_still_verifies_and_needs_no_dat_row() {
    use archivefs_core::game_identity::*;
    let fixture = fixture(&names(1));
    let mut archive = load_library(&fixture.db).unwrap().games[0].archive.clone();
    archive.identity_report = Some(GameIdentityReport {
        archive_path: archive.absolute_path.clone(),
        platform: IdentityPlatform::Arcade,
        format: IdentityImageFormat::LooseCartridgeRom,
        evidence: vec![IdentityEvidence {
            kind: IdentityKind::MameMachineName,
            status: IdentityStatus::Verified,
            value: Some("pacman".into()),
            confidence: IdentityConfidence::ExactBytes,
            provenance: IdentityProvenance {
                archive_path: archive.absolute_path.clone(),
                member_path: None,
                member_index: None,
                method: "fixture".into(),
            },
            diagnostic: "fixture".into(),
        }],
        warnings: vec![],
        bytes_read: 1,
        archive_members_inspected: 0,
        metadata_paths_inspected: 0,
        nested_container_depth: 0,
        complete: true,
    });
    let game = Game::from_archive(archive);
    assert!(game.identified);
    // Identified from the file itself with no catalogue row: settled, but it
    // never wears the word "Verified".
    assert_eq!(
        game.identity_summary(),
        super::library::IDENTIFIED_FROM_FILE_ONLY
    );
    assert!(game.dat_exact_label().is_none());
}

#[test]
fn saved_dat_status_is_visible_even_with_scan_identity_reports() {
    let fixture = fixture(&names(1));
    audit_and_save(&fixture);
    let library = load_library(&fixture.db).unwrap();
    let report = archivefs_core::game_identity::GameIdentityReport {
        archive_path: fixture.roms.join("unlisted.gbc"),
        platform: archivefs_core::game_identity::IdentityPlatform::Arcade,
        format: archivefs_core::game_identity::IdentityImageFormat::LooseCartridgeRom,
        evidence: vec![],
        warnings: vec![],
        bytes_read: 0,
        archive_members_inspected: 0,
        metadata_paths_inspected: 0,
        nested_container_depth: 0,
        complete: true,
    };
    for (name, state, label) in [
        (
            "unlisted.gbc",
            archivefs_core::LibraryDatState::NoMatch,
            "Platform recognised · Catalogue match unavailable",
        ),
        (
            "ambiguous.gbc",
            archivefs_core::LibraryDatState::Ambiguous,
            "Ambiguous match",
        ),
    ] {
        let mut game = library
            .games
            .iter()
            .find(|g| g.archive.relative_path == Path::new(name))
            .unwrap()
            .clone();
        game.platform = "Game Boy Color".into();
        game.archive.identity_report = Some(report.clone());
        game.dat_state = Some(state);
        assert_eq!(game.identity_summary(), label);
        assert_eq!(
            game.dat_identity_summary(),
            if state == archivefs_core::LibraryDatState::NoMatch {
                "No catalogue match"
            } else {
                label
            }
        );
    }
    let mut unchecked = library.games[0].clone();
    unchecked.dat_exact = None;
    unchecked.dat_state = None;
    unchecked.archive.identity_report = Some(report);
    assert_eq!(unchecked.dat_identity_summary(), "Not checked");
}

#[test]
fn details_show_loaded_dat_results_without_opening_review_identity_first() {
    let fixture = fixture(&names(1));
    rusqlite::Connection::open(&fixture.db).unwrap().execute_batch("UPDATE platform_assignments SET is_current = 0; INSERT INTO platform_assignments(archive_id,platform,source,is_current,assigned_at) SELECT id,'Game Boy Color','manual',1,'now' FROM archives").unwrap();
    audit_and_save(&fixture);
    let ctx = eframe::egui::Context::default();
    let mut app = super::tests::fixture(&ctx);
    app.library = std::sync::Arc::new(load_library(&fixture.db).unwrap());
    for (name, label) in [
        ("unlisted.gbc", "DAT: No catalogue match"),
        ("ambiguous.gbc", "DAT: Ambiguous match"),
    ] {
        let id = app
            .library
            .games
            .iter()
            .find(|g| g.archive.relative_path == Path::new(name))
            .unwrap()
            .archive
            .id;
        app.router.current = super::Route::Game(id);
        assert!(app.review.knowledge_for.is_none());
        let output = ctx.run(
            eframe::egui::RawInput {
                screen_rect: Some(eframe::egui::Rect::from_min_size(
                    eframe::egui::Pos2::ZERO,
                    eframe::egui::vec2(1280.0, 1600.0),
                )),
                ..Default::default()
            },
            |ctx| app.show(ctx),
        );
        fn contains(shape: &eframe::egui::Shape, wanted: &str) -> bool {
            match shape {
                eframe::egui::Shape::Text(t) => t.galley.text() == wanted,
                eframe::egui::Shape::Vec(v) => v.iter().any(|s| contains(s, wanted)),
                _ => false,
            }
        }
        assert!(
            output.shapes.iter().any(|s| contains(&s.shape, label)),
            "missing loaded evidence {label}"
        );
        assert!(app.review.knowledge_for.is_none());
    }
}

#[test]
fn a_disabled_or_removed_catalogue_does_not_supply_a_verified_badge() {
    for change in ["disabled", "removed"] {
        let fixture = fixture(&names(2));
        audit_and_save(&fixture);
        assert_eq!(
            load_library(&fixture.db)
                .unwrap()
                .games
                .iter()
                .filter(|game| game.dat_exact.is_some())
                .count(),
            2
        );
        let library = match change {
            "disabled" => {
                super::backend::load_library_with_catalogues(&fixture.db, &Default::default())
                    .unwrap()
            }
            _ => {
                std::fs::remove_file(&fixture.dat).unwrap();
                load_library(&fixture.db).unwrap()
            }
        };
        assert!(
            library.games.iter().all(|game| game.dat_exact.is_none()),
            "{change}"
        );
    }
}

/// Other contents of a list, whatever it calls its revision: what it verified
/// goes on counting and is asked again, and each game's verification ends
/// with the saved answer that it is in none of the lists, not before.
#[test]
fn a_changed_catalogue_keeps_its_verified_games_until_they_are_asked_again() {
    use archivefs_core::SavedDatEvidenceStatus as S;
    use archivefs_core::dat::catalogue_selection as choose;
    use archivefs_core::dat::configured_catalogues::resolve_configured_catalogue;
    use archivefs_core::dat::reaudit as re;
    use archivefs_core::dat::sources as dats;
    let fixture = fixture(&names(2));
    let settings = fixture.db.with_file_name("dat_sources.toml");
    // A list with a system and a passed validation, as checks use it.
    let register = || {
        let config = dats::load_dat_sources_config_from(&settings).unwrap();
        let (mut lists, _) = dats::DatSourceRegistry::from_config(&config);
        let entry = lists.get_mut(SOURCE).unwrap();
        entry.platform = Some("Game Boy Color".into());
        entry.health = dats::validation::validate_dat_source(entry, Default::default())
            .0
            .to_health(&entry.path, entry.kind);
        dats::save_dat_sources_config_to(&settings, &lists.to_config()).unwrap();
        lists
    };
    register();
    audit_and_save_as(&fixture, Some("Game Boy Color"));
    let verified = || -> Vec<String> {
        let library = load_library(&fixture.db).unwrap();
        let games = library.games.iter().filter(|game| game.dat_exact.is_some());
        let mut names: Vec<_> = games.map(|game| game.title.clone()).collect();
        names.sort();
        names
    };
    let both = ["Game 00 (USA).gbc", "Game 01 (USA) (Beta).gbc"];
    assert_eq!(verified(), both);

    // The same revision by name, and the first game's dump is another one. One
    // entry of this list has no checksum that could rule a file out, so it
    // cannot say of a game that it is not in it.
    let first = hashes(&fixture.roms.join(both[0])).sha1;
    let weak = format!(
        "crc=\"{}\"",
        hashes(&fixture.roms.join("probable.gbc")).crc32
    );
    let body = std::fs::read_to_string(&fixture.dat).unwrap();
    assert!(body.contains(&first) && body.contains(&weak));
    let unsure = body.replace(&first, &"7".repeat(40));
    // The same list with a checksum for every entry.
    let sure = unsure.replace(&weak, &format!("sha1=\"{}\"", "8".repeat(40)));
    let managed = fixture.db.with_file_name("managed-dats");
    let none = Default::default();
    for (list, settles) in [(unsure, false), (sure, true)] {
        std::fs::write(&fixture.dat, list).unwrap();
        let lists = register();
        let inputs = || choose::CatalogueInventoryInputs {
            local_registry: &lists,
            managed_sources: &none,
            managed_root: &managed,
            limits: Default::default(),
        };
        let now = catalogues(&fixture.db).unwrap();
        let status = |id: i64| {
            let database = Database::open_read_only(&fixture.db).unwrap();
            let rows = database.saved_dat_evidence_status_for(&now, id).unwrap();
            rows.iter().map(|row| row.status).collect::<Vec<_>>()
        };
        assert_eq!(verified(), both, "nobody has asked the new list yet");
        for id in [1, 2] {
            assert_eq!(status(id), [S::OlderRevision], "named as what it is");
        }
        let plan = re::plan_first_matching(
            &fixture.db,
            &now,
            &|platform| choose::resolve_catalogue_for_platform(platform, inputs()),
            &|id| resolve_configured_catalogue(id, inputs()),
        )
        .unwrap();
        let asked = |id: i64| {
            let mut items = plan.plan.groups.iter().flat_map(|group| &group.items);
            items.any(|item| item.archive_id == id)
        };
        assert!(asked(1) && asked(2), "both are asked again");
        let run = |stopped: bool| {
            re::run_reaudit(
                &fixture.db,
                &plan.plan,
                &|id| resolve_configured_catalogue(id, inputs()),
                &TrustedRoots::none(),
                &AtomicBool::new(stopped),
                Default::default(),
                &|_| {},
            )
        };
        let _ = run(true);
        assert_eq!(verified(), both, "a stopped check has no answer");
        let report = run(false).unwrap();
        assert_eq!(status(2), [S::Current], "it has its new answer: {report:?}");
        if settles {
            assert_eq!(verified(), both[1..], "the answer ends it: {report:?}");
        } else {
            assert_eq!(verified(), both, "no answer ends nothing: {report:?}");
            assert_eq!(status(1), [S::OlderRevision], "and it is named so");
        }
    }
}

fn assert_saved_summary_is_not_current(fixture: &Fixture) {
    let database = Database::open_read_only(&fixture.db).unwrap();
    let snapshot = crate::database_load::load_snapshot_from(
        &database,
        &fixture.db,
        &fixture.db.with_file_name("config.toml"),
    )
    .unwrap_or_else(|_| panic!("fixture snapshot"));
    assert!(
        snapshot.dat_identities[&1]
            .iter()
            .all(|summary| summary.provenance_freshness
                != archivefs_core::dat::library_identity_summary::DatProvenanceFreshness::Current),
        "Game Details must not claim stale or unproven content is Current"
    );
}

fn assert_loose_current_evidence_is_revoked(change: impl FnOnce(&std::path::Path)) {
    let exact = names(1);
    let fixture = fixture(&exact);
    audit_and_save(&fixture);
    let title = format!("{}.gbc", exact[0]);
    assert!(
        load_library(&fixture.db)
            .unwrap()
            .games
            .iter()
            .find(|g| g.title == title)
            .unwrap()
            .identified
    );
    let conn = rusqlite::Connection::open(&fixture.db).unwrap();
    let before: Vec<u8> = conn
        .query_row(
            "SELECT facts_json FROM library_dat_identities WHERE archive_id=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    change(&fixture.roms.join(&title));
    let library = load_library(&fixture.db).unwrap();
    assert!(
        !library
            .games
            .iter()
            .find(|g| g.title == title)
            .unwrap()
            .identified,
        "saved database size alone cannot prove that the audited file is still current"
    );
    assert_saved_summary_is_not_current(&fixture);
    let after: Vec<u8> = conn
        .query_row(
            "SELECT facts_json FROM library_dat_identities WHERE archive_id=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(after, before, "saved evidence remains available for review");
}

#[test]
fn current_evidence_regression_deleted_loose_file_is_not_verified() {
    assert_loose_current_evidence_is_revoked(|path| std::fs::remove_file(path).unwrap());
}

#[test]
fn current_evidence_regression_same_size_replacement_is_not_verified() {
    assert_loose_current_evidence_is_revoked(|path| {
        let mut bytes = std::fs::read(path).unwrap();
        bytes[0] ^= 1;
        let replacement = path.with_extension("replacement");
        std::fs::write(&replacement, bytes).unwrap();
        std::fs::rename(replacement, path).unwrap();
    });
}

#[test]
fn current_evidence_regression_legacy_loose_match_needs_bound_file_proof() {
    let fixture = fixture(&names(1));
    audit_and_save(&fixture);
    let conn = rusqlite::Connection::open(&fixture.db).unwrap();
    conn.execute("UPDATE library_dat_identities SET facts_json=CAST(json_remove(CAST(facts_json AS TEXT),'$.audit_file') AS BLOB)", []).unwrap();
    assert!(
        load_library(&fixture.db)
            .unwrap()
            .games
            .iter()
            .all(|g| g.dat_exact.is_none()),
        "historical hashes without their audited file fingerprint do not establish current content"
    );
    assert!(state_of(&fixture, &format!("{}.gbc", names(1)[0])).is_some());
    assert_saved_summary_is_not_current(&fixture);
}

#[test]
fn current_evidence_regression_digestless_folder_catalogue_is_not_current() {
    let fixture = fixture(&names(1));
    let folder = fixture._dir.path().join("catalogues");
    std::fs::create_dir(&folder).unwrap();
    std::fs::copy(&fixture.dat, folder.join("games.dat")).unwrap();
    let mut registry = archivefs_core::dat::sources::DatSourceRegistry::new();
    registry
        .add(archivefs_core::dat::sources::DatSourceEntry::new(
            SOURCE.into(),
            "Folder DAT".into(),
            folder.clone(),
            DatSourceKind::Folder,
        ))
        .unwrap();
    archivefs_core::dat::sources::save_dat_sources_config_to(
        fixture.db.with_file_name("dat_sources.toml"),
        &registry.to_config(),
    )
    .unwrap();
    let outcome = run_dat_audit_with_cache(
        &DatAuditRequest {
            source_id: SOURCE.into(),
            source_display_name: "Folder DAT".into(),
            dat_path: folder,
            dat_kind: DatSourceKind::Folder,
            scan_root: fixture.roms.clone(),
            limits: Default::default(),
            policy: None,
            platform: None,
        },
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        &|_| {},
        AuditCacheConfig::Disabled,
    )
    .unwrap();
    assert!(outcome.catalogue_sha256.is_none());
    Database::open_or_create(&fixture.db)
        .unwrap()
        .persist_library_dat_identities_from_audit(&outcome)
        .unwrap();
    assert!(
        load_library(&fixture.db)
            .unwrap()
            .games
            .iter()
            .all(|g| g.dat_exact.is_none()),
        "a version label and two absent digests cannot prove current catalogue bytes"
    );
    assert!(state_of(&fixture, &format!("{}.gbc", names(1)[0])).is_some());
    assert_saved_summary_is_not_current(&fixture);
}

#[test]
fn current_evidence_regression_same_size_in_place_write_is_not_verified() {
    assert_loose_current_evidence_is_revoked(|path| {
        let mut bytes = std::fs::read(path).unwrap();
        bytes[0] ^= 1;
        std::fs::write(path, bytes).unwrap();
    });
}

#[test]
fn current_evidence_regression_audit_proof_is_bound_to_database_path() {
    let fixture = fixture(&names(1));
    audit_and_save(&fixture);
    let other = fixture._dir.path().join("other.gbc");
    std::fs::write(&other, b"different file").unwrap();
    let conn = rusqlite::Connection::open(&fixture.db).unwrap();
    conn.execute(
        "UPDATE archives SET absolute_path_cached=?1 WHERE id=1",
        [other.as_os_str().as_bytes()],
    )
    .unwrap();
    assert!(
        load_library(&fixture.db)
            .unwrap()
            .games
            .iter()
            .all(|game| game.dat_exact.is_none())
    );
    assert_saved_summary_is_not_current(&fixture);
}

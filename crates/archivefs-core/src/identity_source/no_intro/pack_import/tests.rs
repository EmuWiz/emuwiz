use std::fs;
use std::path::{Path, PathBuf};

use tempfile::tempdir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use super::*;
use crate::identity_source::no_intro::load_no_intro_pack_snapshots_at;

const GB_DAT: &str = r#"<?xml version="1.0"?>
<datafile><header><name>Nintendo - Game Boy</name><version>20250101</version><author>No-Intro</author></header>
<game name="Test"><rom name="test.gb" size="1" crc="AAAAAAAA"/></game></datafile>"#;
const GBA_DAT: &str = r#"<?xml version="1.0"?>
<datafile><header><name>Nintendo - Game Boy Advance</name><version>20250102</version><author>No-Intro</author></header>
<game name="Test"><rom name="test.gba" size="1" crc="BBBBBBBB"/></game></datafile>"#;
const TOSEC_DAT: &str = r#"<?xml version="1.0"?>
<datafile><header><name>Atari ST</name><author>TOSEC</author></header>
<game name="Test"><rom name="test.st" size="1" crc="AAAAAAAA"/></game></datafile>"#;
const AFTERMARKET_DAT: &str = r#"<?xml version="1.0"?>
<datafile><header><name>Nintendo - Love Pack (Aftermarket)</name><version>20260827</version><author>No-Intro</author></header>
<game name="Test"><rom name="test.gb" size="1" crc="CCCCCCCC"/></game></datafile>"#;
const GB_DAT_OLDER: &str = r#"<?xml version="1.0"?>
<datafile><header><name>Nintendo - Game Boy</name><version>20241231</version><author>No-Intro</author></header>
<game name="Test"><rom name="test.gb" size="1" crc="AAAAAAAA"/></game></datafile>"#;
const GB_DAT_NEWER: &str = r#"<?xml version="1.0"?>
<datafile><header><name>Nintendo - Game Boy</name><version>20260101</version><author>No-Intro</author></header>
<game name="Test"><rom name="test.gb" size="1" crc="DDDDDDDD"/></game></datafile>"#;
const GB_DAT_SAME_REVISION: &str = r#"<?xml version="1.0"?>
<datafile><header><name>Nintendo - Game Boy</name><version>20260101</version><author>No-Intro</author></header>
<game name="Test"><rom name="test.gb" size="1" crc="EEEEEEEE"/></game></datafile>"#;
const GB_DAT_RENAMED: &str = r#"<?xml version="1.0"?>
<datafile><header><name>Nintendo - Game Boy</name><version>20260101</version><author>No-Intro</author></header>
<game name="Renamed"><rom name="renamed.gb" size="1" crc="AAAAAAAA"/></game></datafile>"#;

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) -> PathBuf {
    let file = fs::File::create(path).unwrap();
    let mut zip = ZipWriter::new(file);
    for (name, bytes) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(&mut zip, bytes).unwrap();
    }
    zip.finish().unwrap();
    path.to_path_buf()
}

fn write_dat(dir: &Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, contents).unwrap();
    path
}

#[test]
fn valid_pack_imports_multiple_dat_members_and_ignores_noise() {
    let dir = tempdir().unwrap();
    let pack = write_zip(
        &dir.path().join("pack.zip"),
        &[
            ("Nintendo/gb.dat", GB_DAT.as_bytes()),
            ("Nintendo/gba.dat", GBA_DAT.as_bytes()),
            ("README.txt", b"downloaded through the browser"),
        ],
    );
    let storage = dir.path().join("store");
    let report = import_no_intro_pack_at(&pack, &storage).unwrap();
    assert_eq!(report.status, NoIntroPackImportStatus::Updated);
    assert_eq!(report.accepted.len(), 2);
    assert!(report.rejected.is_empty());
    assert!(report.accepted.iter().all(|source| {
        import_no_intro_dat(&source.artifact_path).is_ok() && source.entry_count > 0
    }));
    assert!(storage.join("state.json").is_file());
}

#[test]
fn same_pack_is_idempotent_and_survives_reload() {
    let dir = tempdir().unwrap();
    let pack = write_zip(
        &dir.path().join("pack.zip"),
        &[("gb.dat", GB_DAT.as_bytes())],
    );
    let storage = dir.path().join("store");
    let first = import_no_intro_pack_at(&pack, &storage).unwrap();
    let second = import_no_intro_pack_at(&pack, &storage).unwrap();
    assert_eq!(second.status, NoIntroPackImportStatus::Unchanged);
    assert_eq!(first.pack_sha256, second.pack_sha256);
    assert_eq!(second.accepted[0].system_name, "Nintendo - Game Boy");
    assert_eq!(second.accepted[0].artifact_name, "gb.dat");
    let loaded = load_current_no_intro_pack_at(&storage).unwrap().unwrap();
    assert_eq!(loaded[0].system_name, "Nintendo - Game Boy");
    assert_eq!(loaded[0].artifact_name, "gb.dat");
}

#[test]
fn staging_does_not_activate_and_explicit_activation_marks_recheck() {
    let dir = tempdir().unwrap();
    let pack = write_zip(
        &dir.path().join("pack.zip"),
        &[("gb.dat", GB_DAT.as_bytes())],
    );
    let pack_before = fs::read(&pack).unwrap();
    let storage = dir.path().join("store");
    let staged = stage_no_intro_pack_at(&pack, &storage).unwrap();
    assert!(!storage.join("state.json").exists());
    assert!(!storage.join("managed/no-intro-pack/state.json").exists());
    assert!(storage.join("staged.json").is_file());
    assert_eq!(
        compare_staged_no_intro_pack_at(&storage).unwrap(),
        Some(NoIntroPackComparison::NoActiveSnapshot)
    );
    let activated = activate_staged_no_intro_pack_at(&storage).unwrap();
    assert_eq!(
        activated.verification,
        crate::identity_source::managed_snapshot::VerificationFreshness::NeedsRecheck
    );
    assert_eq!(activated.import.pack_sha256, staged.pack_sha256);
    assert!(load_current_no_intro_pack_at(&storage).unwrap().is_some());
    assert!(storage.join("managed/no-intro-pack/state.json").is_file());
    assert!(!storage.join("staged.json").exists());
    assert_eq!(fs::read(&pack).unwrap(), pack_before);
}

#[test]
fn staged_snapshot_compares_by_content_and_same_content_is_deterministic() {
    let dir = tempdir().unwrap();
    let pack = write_zip(
        &dir.path().join("pack.zip"),
        &[("gb.dat", GB_DAT.as_bytes())],
    );
    let storage = dir.path().join("store");
    import_no_intro_pack_at(&pack, &storage).unwrap();
    stage_no_intro_pack_at(&pack, &storage).unwrap();
    assert_eq!(
        compare_staged_no_intro_pack_at(&storage).unwrap(),
        Some(NoIntroPackComparison::SameSnapshot)
    );
}

#[test]
fn delta_is_hash_led_and_reports_metadata_and_renames_deterministically() {
    let dir = tempdir().unwrap();
    let storage = dir.path().join("store");
    let first_pack = write_zip(
        &dir.path().join("first.zip"),
        &[("gb.dat", GB_DAT.as_bytes())],
    );
    import_no_intro_pack_at(&first_pack, &storage).unwrap();
    let candidate_pack = write_zip(
        &dir.path().join("candidate.zip"),
        &[("gb.dat", GB_DAT_RENAMED.as_bytes())],
    );
    stage_no_intro_pack_at(&candidate_pack, &storage).unwrap();
    let active = load_current_no_intro_pack_at(&storage).unwrap().unwrap();
    let candidate = load_staged_no_intro_pack_at(&storage).unwrap().unwrap();
    let delta = compare_no_intro_sources(&active, &candidate);
    assert_eq!(
        compare_staged_no_intro_entries_at(&storage).unwrap(),
        Some(delta.clone()),
        "read one list at a time it counts the same"
    );
    assert_eq!(delta.entries_added, 0);
    assert_eq!(delta.entries_removed, 0);
    assert_eq!(delta.hash_changes, 0);
    assert_eq!(delta.renamed_canonical_entries, 1);
    assert_eq!(
        delta.metadata_changes,
        vec!["Nintendo - Game Boy|Unknown".to_string()]
    );
}

/// Two systems, one list in both packs, one only in the new one, and an entry
/// that left and one that came.
#[test]
fn the_staged_lists_read_one_by_one_count_like_the_whole_packs() {
    let dir = tempdir().unwrap();
    let storage = dir.path().join("store");
    let list = |version: &str, games: &[(&str, &str)]| {
        let games: String = games
            .iter()
            .map(|(name, crc)| {
                format!(
                    "<game name=\"{name}\"><description>{name}</description>\
                     <rom name=\"{name}.gb\" size=\"1\" crc=\"{crc}\"/></game>"
                )
            })
            .collect();
        format!(
            "<?xml version=\"1.0\"?><datafile><header><name>Nintendo - Game Boy</name>\
             <description>Nintendo - Game Boy</description><version>{version}</version>\
             <author>No-Intro</author><homepage>No-Intro</homepage></header>{games}</datafile>"
        )
    };
    let old = list(
        "20260101-000000",
        &[("A", "0000000A"), ("B", "0000000B"), ("C", "0000000C")],
    );
    let new = list("20260201-000000", &[("A2", "0000000A"), ("B", "000000BB")]);
    let first = write_zip(
        &dir.path().join("first.zip"),
        &[("gb.dat", old.as_bytes()), ("gba.dat", GBA_DAT.as_bytes())],
    );
    import_no_intro_pack_at(&first, &storage).unwrap();
    assert_eq!(compare_staged_no_intro_entries_at(&storage).unwrap(), None);
    let second = write_zip(
        &dir.path().join("second.zip"),
        &[
            ("gb.dat", new.as_bytes()),
            ("gba.dat", GBA_DAT.as_bytes()),
            ("love.dat", AFTERMARKET_DAT.as_bytes()),
        ],
    );
    stage_no_intro_pack_at(&second, &storage).unwrap();
    let whole = compare_no_intro_sources(
        &load_current_no_intro_pack_at(&storage).unwrap().unwrap(),
        &load_staged_no_intro_pack_at(&storage).unwrap().unwrap(),
    );
    assert!(whole.renamed_canonical_entries > 0 && whole.entries_added > 0);
    assert_eq!(
        compare_staged_no_intro_entries_at(&storage).unwrap(),
        Some(whole)
    );
}

/// Records of an older EmuWiz have no counts of games and files.
#[test]
fn a_record_without_counts_still_gives_them() {
    let dir = tempdir().unwrap();
    let storage = dir.path().join("store");
    let pack = write_zip(
        &dir.path().join("pack.zip"),
        &[("gb.dat", GB_DAT.as_bytes())],
    );
    let staged = stage_no_intro_pack_at(&pack, &storage).unwrap();
    let record = storage.join("staged.json");
    let mut body: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&record).unwrap()).unwrap();
    let member = body["accepted_members"][0].as_object_mut().unwrap();
    assert!(member.remove("entry_count").is_some() && member.remove("rom_count").is_some());
    fs::write(&record, body.to_string()).unwrap();
    let used = activate_staged_no_intro_pack_at(&storage).unwrap();
    assert!(used.import.accepted[0].entry_count > 0);
    assert_eq!(used.import.accepted, staged.accepted);
}

#[test]
fn staged_revision_comparison_distinguishes_newer_same_and_older_packs() {
    let dir = tempdir().unwrap();
    let storage = dir.path().join("store");
    let first_pack = write_zip(
        &dir.path().join("first.zip"),
        &[("gb.dat", GB_DAT.as_bytes())],
    );
    import_no_intro_pack_at(&first_pack, &storage).unwrap();

    let newer_pack = write_zip(
        &dir.path().join("newer.zip"),
        &[("gb.dat", GB_DAT_NEWER.as_bytes())],
    );
    stage_no_intro_pack_at(&newer_pack, &storage).unwrap();
    assert_eq!(
        compare_staged_no_intro_pack_at(&storage).unwrap(),
        Some(NoIntroPackComparison::NewerRevision)
    );
    activate_staged_no_intro_pack_at(&storage).unwrap();

    let same_revision_pack = write_zip(
        &dir.path().join("same-revision.zip"),
        &[("gb.dat", GB_DAT_SAME_REVISION.as_bytes())],
    );
    stage_no_intro_pack_at(&same_revision_pack, &storage).unwrap();
    assert_eq!(
        compare_staged_no_intro_pack_at(&storage).unwrap(),
        // Neither is newer and each has what the other lacks: yours stays.
        Some(NoIntroPackComparison::SameSnapshot)
    );

    let older_pack = write_zip(
        &dir.path().join("older.zip"),
        &[("gb.dat", GB_DAT_OLDER.as_bytes())],
    );
    stage_no_intro_pack_at(&older_pack, &storage).unwrap();
    assert_eq!(
        compare_staged_no_intro_pack_at(&storage).unwrap(),
        Some(NoIntroPackComparison::SameSnapshot)
    );
}

#[test]
fn rollback_restores_previous_pointer_without_deleting_newer_snapshot() {
    let dir = tempdir().unwrap();
    let storage = dir.path().join("store");
    let first_pack = write_zip(
        &dir.path().join("first.zip"),
        &[("gb.dat", GB_DAT.as_bytes())],
    );
    let second_pack = write_zip(
        &dir.path().join("second.zip"),
        &[("gba.dat", GBA_DAT.as_bytes())],
    );
    let first = import_no_intro_pack_at(&first_pack, &storage).unwrap();
    let second = import_no_intro_pack_at(&second_pack, &storage).unwrap();
    let rolled_back = rollback_no_intro_pack_at(&storage).unwrap();
    assert_eq!(rolled_back.import.pack_sha256, first.pack_sha256);
    assert_eq!(
        rolled_back.verification,
        crate::identity_source::managed_snapshot::VerificationFreshness::NeedsRecheck
    );
    assert!(second.snapshot_path.is_dir());
    assert!(storage.join("managed/no-intro-pack/state.json").is_file());
    assert_eq!(
        load_current_no_intro_pack_at(&storage).unwrap().unwrap()[0].system_name,
        "Nintendo - Game Boy"
    );
}

#[test]
fn a_changed_pack_publishes_a_new_snapshot_atomically() {
    let dir = tempdir().unwrap();
    let storage = dir.path().join("store");
    let first_pack = write_zip(
        &dir.path().join("first.zip"),
        &[("gb.dat", GB_DAT.as_bytes())],
    );
    let first = import_no_intro_pack_at(&first_pack, &storage).unwrap();
    let second_pack = write_zip(
        &dir.path().join("second.zip"),
        &[("gba.dat", GBA_DAT.as_bytes())],
    );
    let second = import_no_intro_pack_at(&second_pack, &storage).unwrap();
    assert_eq!(second.status, NoIntroPackImportStatus::Updated);
    assert_ne!(first.pack_sha256, second.pack_sha256);
    assert_ne!(first.snapshot_path, second.snapshot_path);
    assert!(second.accepted[0].artifact_path.is_file());
}

#[test]
fn non_no_intro_dat_is_rejected_by_content() {
    let dir = tempdir().unwrap();
    let pack = write_zip(
        &dir.path().join("pack.zip"),
        &[("wrong.dat", TOSEC_DAT.as_bytes())],
    );
    let report = import_no_intro_pack_at(&pack, &dir.path().join("store")).unwrap();
    assert!(report.accepted.is_empty());
    assert_eq!(report.rejected.len(), 1);
    assert!(report.rejected[0].reason.contains("not No-Intro"));
}

#[test]
fn corrupt_dat_prevents_publication_and_preserves_previous_snapshot() {
    let dir = tempdir().unwrap();
    let storage = dir.path().join("store");
    let good = write_zip(
        &dir.path().join("good.zip"),
        &[("gb.dat", GB_DAT.as_bytes())],
    );
    let first = import_no_intro_pack_at(&good, &storage).unwrap();
    let bad = write_zip(
        &dir.path().join("bad.zip"),
        &[(
            "broken.dat",
            b"<?xml version=\"1.0\"?><datafile><header><name>Nintendo - Game Boy</name><author>No-Intro</author>",
        )],
    );
    let error = import_no_intro_pack_at(&bad, &storage).unwrap_err();
    assert!(matches!(
        error,
        NoIntroPackImportError::IncompleteDat { .. }
    ));
    let state = fs::read_to_string(storage.join("state.json")).unwrap();
    assert!(state.contains(&first.pack_sha256));
    assert!(first.snapshot_path.join("dats/0.dat").is_file());
}

#[test]
fn malformed_zip_is_refused_without_state() {
    let dir = tempdir().unwrap();
    let pack = dir.path().join("broken.zip");
    fs::write(&pack, b"not a zip").unwrap();
    let storage = dir.path().join("store");
    assert!(matches!(
        import_no_intro_pack_at(&pack, &storage),
        Err(NoIntroPackImportError::InvalidArchive { .. })
    ));
    assert!(!storage.join("state.json").exists());
}

#[test]
fn traversal_member_is_refused() {
    let dir = tempdir().unwrap();
    let pack = write_zip(
        &dir.path().join("pack.zip"),
        &[("../escape.dat", GB_DAT.as_bytes())],
    );
    let error = import_no_intro_pack_at(&pack, &dir.path().join("store")).unwrap_err();
    assert!(matches!(error, NoIntroPackImportError::Traversal { .. }));
}

#[test]
fn absolute_and_windows_style_member_paths_are_refused() {
    for name in [
        "/absolute/evil.dat",
        "C:\\absolute\\evil.dat",
        "../../evil.dat",
    ] {
        let dir = tempdir().unwrap();
        let pack = write_zip(&dir.path().join("pack.zip"), &[(name, GB_DAT.as_bytes())]);
        let error = import_no_intro_pack_at(&pack, &dir.path().join("store")).unwrap_err();
        assert!(
            matches!(error, NoIntroPackImportError::Traversal { .. }),
            "{name}: {error}"
        );
    }
}

#[test]
fn oversized_zip_is_refused_before_archive_processing() {
    let dir = tempdir().unwrap();
    let pack = dir.path().join("oversized.zip");
    let file = fs::File::create(&pack).unwrap();
    file.set_len(NO_INTRO_PACK_MAX_BYTES + 1).unwrap();
    let error = import_no_intro_pack_at(&pack, &dir.path().join("store")).unwrap_err();
    assert!(matches!(
        error,
        NoIntroPackImportError::LimitExceeded { .. }
    ));
}

#[test]
fn oversized_member_name_is_refused() {
    let dir = tempdir().unwrap();
    let name = format!("{}.dat", "n".repeat(NO_INTRO_PACK_MAX_MEMBER_NAME_BYTES));
    let pack = write_zip(&dir.path().join("pack.zip"), &[(&name, GB_DAT.as_bytes())]);
    let error = import_no_intro_pack_at(&pack, &dir.path().join("store")).unwrap_err();
    assert!(matches!(error, NoIntroPackImportError::Traversal { .. }));
}

#[test]
fn oversized_dat_member_is_rejected_without_publication() {
    let dir = tempdir().unwrap();
    let bytes = vec![0_u8; (NO_INTRO_PACK_MAX_DAT_BYTES + 1) as usize];
    let pack = write_zip(&dir.path().join("pack.zip"), &[("oversized.dat", &bytes)]);
    let report = import_no_intro_pack_at(&pack, &dir.path().join("store")).unwrap();
    assert!(report.accepted.is_empty());
    assert_eq!(report.rejected.len(), 1);
}

#[test]
fn directories_are_ignored_without_becoming_dat_members() {
    let dir = tempdir().unwrap();
    let pack_path = dir.path().join("pack.zip");
    let file = fs::File::create(&pack_path).unwrap();
    let mut zip = ZipWriter::new(file);
    zip.add_directory("Nintendo/", SimpleFileOptions::default())
        .unwrap();
    zip.finish().unwrap();
    let report = import_no_intro_pack_at(&pack_path, &dir.path().join("store")).unwrap();
    assert!(report.accepted.is_empty());
    assert!(report.rejected.is_empty());
}

#[test]
fn identical_member_payload_reuses_content_addressed_snapshot() {
    let dir = tempdir().unwrap();
    let first_pack = write_zip(
        &dir.path().join("first.zip"),
        &[("first.dat", GB_DAT.as_bytes())],
    );
    let second_pack = write_zip(
        &dir.path().join("second.zip"),
        &[("second.dat", GB_DAT.as_bytes())],
    );
    let storage = dir.path().join("store");
    let first = import_no_intro_pack_at(&first_pack, &storage).unwrap();
    let second = import_no_intro_pack_at(&second_pack, &storage).unwrap();
    assert_eq!(first.snapshot_path, second.snapshot_path);
    let snapshots = fs::read_dir(storage.join("snapshots")).unwrap().count();
    assert_eq!(snapshots, 1);
    let lifecycle = load_no_intro_pack_snapshots_at(&storage).unwrap();
    assert_eq!(lifecycle.len(), 2);
    assert_eq!(
        lifecycle[0].coverage[0].dat_member_identity,
        lifecycle[1].coverage[0].dat_member_identity
    );
}

#[test]
fn excessive_member_count_is_refused_before_extraction() {
    let dir = tempdir().unwrap();
    let pack_path = dir.path().join("many.zip");
    let file = fs::File::create(&pack_path).unwrap();
    let mut zip = ZipWriter::new(file);
    for index in 0..=NO_INTRO_PACK_MAX_MEMBERS {
        zip.start_file(format!("noise/{index}.txt"), SimpleFileOptions::default())
            .unwrap();
    }
    zip.finish().unwrap();
    let error = import_no_intro_pack_at(&pack_path, &dir.path().join("store")).unwrap_err();
    assert!(matches!(
        error,
        NoIntroPackImportError::LimitExceeded { .. }
    ));
}

#[test]
fn inspection_is_non_mutating_and_classifies_from_dat_metadata() {
    let dir = tempdir().unwrap();
    let pack = write_zip(
        &dir.path().join("ordinary-name.zip"),
        &[("catalogue.dat", AFTERMARKET_DAT.as_bytes())],
    );
    let inspection = inspect_no_intro_pack_at(&pack).unwrap();
    assert_eq!(
        inspection.classification,
        NoIntroPackClassification::Aftermarket
    );
    assert_eq!(inspection.accepted.len(), 1);
    assert_eq!(
        inspection.accepted[0].system_name,
        "Nintendo - Love Pack (Aftermarket)"
    );
    assert!(!dir.path().join("state.json").exists());
}

#[test]
fn aggregate_dat_bound_has_explicit_edges() {
    assert!(validate_total_dat_bytes(NO_INTRO_PACK_MAX_TOTAL_DAT_BYTES).is_ok());
    assert!(matches!(
        validate_total_dat_bytes(NO_INTRO_PACK_MAX_TOTAL_DAT_BYTES + 1),
        Err(NoIntroPackImportError::LimitExceeded { .. })
    ));
}

#[test]
fn official_no_intro_header_shape_is_recognised_without_filename_authority() {
    let dir = tempdir().unwrap();
    let dat = write_dat(
        dir.path(),
        "unrelated-name.dat",
        r#"<?xml version="1.0"?><datafile><header><name>Nintendo - NES</name><version>2026</version><author>Contributor One, Contributor Two</author><homepage>No-Intro</homepage><url>https://www.no-intro.org</url></header><game name="Test"><rom name="test.nes" size="1" crc="AAAAAAAA"/></game></datafile>"#,
    );
    let source = import_no_intro_dat(&dat).unwrap();
    assert_eq!(
        source.dat.source.ecosystem,
        crate::dat::model::DatEcosystem::NoIntro
    );
}

#[test]
fn lookalike_no_intro_host_is_rejected() {
    let dir = tempdir().unwrap();
    let dat = write_dat(
        dir.path(),
        "not-no-intro.dat",
        r#"<?xml version="1.0"?><datafile><header><name>Nintendo - NES</name><homepage>No-Intro</homepage><url>https://www.no-intro.org.example</url></header><game name="Test"><rom name="test.nes" size="1" crc="AAAAAAAA"/></game></datafile>"#,
    );
    assert!(matches!(
        import_no_intro_dat(&dat),
        Err(NoIntroImportError::NotNoIntro { .. })
    ));
}

#[test]
#[ignore = "manual verification against real Downloads ZIPs; not portable to CI"]
fn manual_real_love_pack_verification() {
    let standard_zip =
        Path::new("/home/davedap/Downloads/No-Intro Love Pack (DAT) (2026-08-27).zip");
    let aftermarket_zip = Path::new(
        "/home/davedap/Downloads/No-Intro Love Pack (DAT) (Aftermarket) (2026-08-27).zip",
    );
    assert!(standard_zip.is_file(), "standard pack missing");
    assert!(aftermarket_zip.is_file(), "aftermarket pack missing");

    let storage = tempdir().unwrap();
    let root = storage.path().join("no_intro_pack");

    // ---- Inspect standard pack ----
    let inspection = inspect_no_intro_pack_at(standard_zip).unwrap();
    eprintln!(
        "STANDARD INSPECT: accepted={} rejected={} classification={:?}",
        inspection.accepted.len(),
        inspection.rejected.len(),
        inspection.classification
    );
    for r in &inspection.rejected {
        eprintln!("STANDARD REJECTED: member={} reason={}", r.member, r.reason);
    }

    // ---- Import standard pack ----
    let report1 = import_no_intro_pack_at(standard_zip, &root).unwrap();
    eprintln!(
        "STANDARD IMPORT: status={:?} accepted={} rejected={}",
        report1.status,
        report1.accepted.len(),
        report1.rejected.len()
    );
    for r in &report1.rejected {
        eprintln!(
            "STANDARD IMPORT REJECTED: member={} reason={}",
            r.member, r.reason
        );
    }

    // ---- Inspect aftermarket pack ----
    let inspection2 = inspect_no_intro_pack_at(aftermarket_zip).unwrap();
    eprintln!(
        "AFTERMARKET INSPECT: accepted={} rejected={} classification={:?}",
        inspection2.accepted.len(),
        inspection2.rejected.len(),
        inspection2.classification
    );
    for r in &inspection2.rejected {
        eprintln!(
            "AFTERMARKET REJECTED: member={} reason={}",
            r.member, r.reason
        );
    }

    // ---- Import/merge aftermarket pack ----
    let report2 = import_no_intro_pack_at(aftermarket_zip, &root).unwrap();
    eprintln!(
        "AFTERMARKET IMPORT: status={:?} accepted={} rejected={}",
        report2.status,
        report2.accepted.len(),
        report2.rejected.len()
    );
    for r in &report2.rejected {
        eprintln!(
            "AFTERMARKET IMPORT REJECTED: member={} reason={}",
            r.member, r.reason
        );
    }

    // ---- Verify all 18 standard-only DATs survived the merge ----
    let standard_names: std::collections::HashSet<_> = report1
        .accepted
        .iter()
        .map(|s| s.system_name.clone())
        .collect();
    let merged_names: std::collections::HashSet<_> = report2
        .accepted
        .iter()
        .map(|s| s.system_name.clone())
        .collect();
    let lost: Vec<_> = standard_names.difference(&merged_names).collect();
    eprintln!("LOST FROM STANDARD AFTER MERGE: {lost:?}");
    eprintln!("MERGED TOTAL: {}", report2.accepted.len());

    // ---- Reload from disk ----
    let reloaded = load_current_no_intro_pack_at(&root).unwrap().unwrap();
    eprintln!("RELOADED: accepted={}", reloaded.len());
    assert_eq!(reloaded.len(), report2.accepted.len());

    // ---- Reimport identical packs: expect Unchanged ----
    let report1_again = import_no_intro_pack_at(standard_zip, &root).unwrap();
    eprintln!("STANDARD REIMPORT status={:?}", report1_again.status);
    let report2_again = import_no_intro_pack_at(aftermarket_zip, &root).unwrap();
    eprintln!("AFTERMARKET REIMPORT status={:?}", report2_again.status);

    // ---- Confirm packing_policy is Standard for real No-Intro DATs ----
    let non_standard: Vec<_> = report2
        .accepted
        .iter()
        .filter(|s| {
            let list = import_no_intro_dat(&s.artifact_path).unwrap();
            list.dat.source.packing_policy != crate::dat::model::DatPackingPolicy::Standard
        })
        .map(|s| s.system_name.clone())
        .collect();
    eprintln!("NON-STANDARD PACKING POLICY MEMBERS: {non_standard:?}");

    // ---- Confirm ZIP hashes unchanged ----
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(fs::read(standard_zip).unwrap());
    let digest1 = hasher.finalize();
    let hex1: String = digest1.iter().map(|b| format!("{b:02x}")).collect();
    eprintln!("STANDARD ZIP SHA256 AFTER: {hex1}");
    let mut hasher2 = Sha256::new();
    hasher2.update(fs::read(aftermarket_zip).unwrap());
    let digest2 = hasher2.finalize();
    let hex2: String = digest2.iter().map(|b| format!("{b:02x}")).collect();
    eprintln!("AFTERMARKET ZIP SHA256 AFTER: {hex2}");
}

/// A record as EmuWiz wrote it before it kept a registry of packs: no
/// coverage, no registry file. It used to read as "current, 0 systems".
#[test]
fn an_old_record_without_a_registry_still_says_what_it_covers() {
    use crate::identity_source::no_intro::{
        NoIntroLifecycleHealth, load_no_intro_snapshots_in_use_at, report_no_intro_lifecycle,
    };
    let dir = tempdir().unwrap();
    let member = |name: &str, system: &str, fill: char| {
        serde_json::json!({
            "member": name,
            "artifact_sha256": fill.to_string().repeat(64),
            "system_name": system,
            "variant": serde_json::to_value(
                crate::identity_source::no_intro::NoIntroVariant::Headerless
            ).unwrap(),
            "upstream_version": "20231012-000000",
            "entry_count": 3,
            "rom_count": 3,
        })
    };
    let record = serde_json::json!({
        "schema_version": 1,
        "pack_sha256": "c".repeat(64),
        "accepted_members": [
            member("gb.dat", "Nintendo - Game Boy", 'a'),
            member("gba.dat", "Nintendo - Game Boy Advance", 'b'),
            member("scans.dat", "Some Unknown Handheld", 'd'),
        ],
    })
    .to_string();
    let path = dir.path().join("state.json");
    fs::write(&path, &record).unwrap();

    // The registry alone knows nothing, which is not "current".
    let registered = load_no_intro_pack_snapshots_at(dir.path()).unwrap();
    assert!(registered.is_empty());
    assert_eq!(
        report_no_intro_lifecycle(&registered).health,
        NoIntroLifecycleHealth::NoCurrent
    );

    let in_use = load_no_intro_snapshots_in_use_at(dir.path()).unwrap();
    let report = report_no_intro_lifecycle(&in_use);
    assert_eq!(report.summary.known_platforms, 2, "{report:?}");
    assert_eq!(report.summary.unknown_platforms, 1);
    // Never compared with anything newer, so not called current either.
    assert_eq!(report.health, NoIntroLifecycleHealth::Unknown);
    assert_eq!(
        report.snapshots[0].members[0].upstream_version.as_deref(),
        Some("20231012-000000")
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), record, "left as it is");
    assert!(
        fs::read_dir(dir.path()).unwrap().count() == 1,
        "nothing was written"
    );

    // No pack at all is still no pack.
    let empty = tempdir().unwrap();
    assert!(
        load_no_intro_snapshots_in_use_at(empty.path())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_damaged_list_is_named_and_the_others_are_imported_from_a_folder_too() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("unpacked");
    fs::create_dir_all(folder.join("No-Intro")).unwrap();
    write_dat(&folder.join("No-Intro"), "gb.dat", GB_DAT);
    write_dat(
        &folder.join("No-Intro"),
        "gba.dat",
        &GBA_DAT[..GBA_DAT.len() / 2],
    );
    let report = import_no_intro_pack_at(&folder, &dir.path().join("store")).unwrap();
    assert_eq!(report.accepted.len(), 1);
    assert_eq!(report.rejected.len(), 1);
    assert!(report.rejected[0].damaged);
    assert!(report.rejected[0].member.ends_with("gba.dat"));
}

#[test]
fn a_list_given_twice_is_compared_by_its_date() {
    let dir = tempdir().unwrap();
    let storage = dir.path().join("store");
    let first = write_zip(
        &dir.path().join("first.zip"),
        &[("gb.dat", GB_DAT.as_bytes())],
    );
    import_no_intro_pack_at(&first, &storage).unwrap();
    let numbered = GB_DAT.replace("20250101", "#408 + x002");
    let both = write_zip(
        &dir.path().join("both.zip"),
        &[
            ("a.dat", numbered.as_bytes()),
            ("b.dat", GB_DAT_NEWER.as_bytes()),
        ],
    );
    stage_no_intro_pack_at(&both, &storage).unwrap();
    assert_eq!(
        compare_staged_no_intro_pack_at(&storage).unwrap(),
        Some(NoIntroPackComparison::NewerRevision)
    );
}

/// A pack that is newer but for some lists: each list is settled by itself,
/// nothing in use is lost, and nobody has to be asked.
#[test]
fn a_mixed_pack_brings_what_is_newer_and_loses_nothing() {
    let dir = tempdir().unwrap();
    let storage = dir.path().join("store");
    let in_use = write_zip(
        &dir.path().join("in-use.zip"),
        &[
            ("gb.dat", GB_DAT.as_bytes()),
            ("gba.dat", GBA_DAT.as_bytes()),
            ("love.dat", AFTERMARKET_DAT.as_bytes()),
        ],
    );
    import_no_intro_pack_at(&in_use, &storage).unwrap();
    let older_gba = GBA_DAT.replace("20250102", "20240102");
    let another = GB_DAT.replace("Game Boy", "Virtual Boy");
    let mixed = write_zip(
        &dir.path().join("mixed.zip"),
        &[
            ("gba.dat", older_gba.as_bytes()),
            ("gb.dat", GB_DAT_NEWER.as_bytes()),
            ("vb.dat", another.as_bytes()),
        ],
    );
    let report = stage_no_intro_pack_at(&mixed, &storage).unwrap();
    let lists: Vec<_> = report
        .accepted
        .iter()
        .map(|list| {
            (
                &*list.system_name,
                list.upstream_version.as_deref().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        lists,
        [
            ("Nintendo - Game Boy", "20260101"),
            ("Nintendo - Virtual Boy", "20250101"),
            ("Nintendo - Game Boy Advance", "20250102"),
            ("Nintendo - Love Pack (Aftermarket)", "20260827"),
            // What the newer one no longer has.
            ("Nintendo - Game Boy", "20250101"),
        ]
    );
    assert_eq!(report.rejected.len(), 1);
    assert!(report.rejected[0].yours_stays);
    assert_eq!(report.rejected[0].reason, "yours is newer");
    assert_eq!(
        compare_staged_no_intro_pack_at(&storage).unwrap(),
        Some(NoIntroPackComparison::NewerRevision)
    );
    activate_staged_no_intro_pack_at(&storage).unwrap();

    // Another file with the same lists, in another order, changes nothing.
    let again = write_zip(
        &dir.path().join("again.zip"),
        &[
            ("vb.dat", another.as_bytes()),
            ("gb.dat", GB_DAT_NEWER.as_bytes()),
        ],
    );
    stage_no_intro_pack_at(&again, &storage).unwrap();
    assert_eq!(
        compare_staged_no_intro_pack_at(&storage).unwrap(),
        Some(NoIntroPackComparison::SameSnapshot)
    );
}

fn gb(version: &str, games: &[(&str, &str)]) -> String {
    let games: String = games
        .iter()
        .map(|(name, crc)| {
            format!(
                "<game name=\"{name}\"><rom name=\"{name}.gb\" size=\"1\" crc=\"{crc}\"/></game>\n"
            )
        })
        .collect();
    format!(
        "<?xml version=\"1.0\"?>\n<datafile><header><name>Nintendo - Game Boy</name>\
         <version>{version}</version><author>No-Intro</author></header>\n{games}</datafile>"
    )
}

fn in_use(storage: &Path) -> Vec<(String, Vec<String>)> {
    let lists = load_current_no_intro_pack_at(storage).unwrap().unwrap();
    lists
        .iter()
        .map(|list| {
            let parsed = crate::dat::parsers::parse_dat_file(
                &list.artifact_path,
                crate::dat::limits::DatLimits::default(),
            )
            .unwrap();
            let games = parsed.dat.games.into_iter().map(|game| game.name).collect();
            (list.upstream_version.clone().unwrap(), games)
        })
        .collect()
}

/// A game verified by an entry the newer list dropped keeps its evidence, by
/// the older revision's date; what both have is the newer list's alone.
#[test]
fn entries_a_newer_list_dropped_stay_as_its_older_revision() {
    let dir = tempdir().unwrap();
    let storage = dir.path().join("store");
    let use_pack = |name: &str, lists: &[String]| {
        let named: Vec<_> = lists
            .iter()
            .enumerate()
            .map(|(n, list)| (format!("{n}.dat"), list.as_bytes()))
            .collect();
        let named: Vec<_> = named.iter().map(|(n, list)| (&**n, *list)).collect();
        let pack = write_zip(&dir.path().join(name), &named);
        stage_no_intro_pack_at(&pack, &storage).unwrap();
        activate_staged_no_intro_pack_at(&storage).unwrap();
    };
    let list = |version: &str, games: &[&str]| {
        (
            version.to_string(),
            games.iter().map(|g| g.to_string()).collect::<Vec<_>>(),
        )
    };

    let first = [
        ("Alpha", "0000000A"),
        ("Beta", "0000000B"),
        ("Gamma", "0000000C"),
    ];
    use_pack("1.zip", &[gb("20260101", &first), gb("#12", &first)]);
    // Beta is gone, and Gamma has a new name.
    let second = [("Alpha", "0000000A"), ("Gamma (Europe)", "0000000C")];
    use_pack("2.zip", &[gb("20260201", &second)]);
    let after_second = [
        list("20260201", &["Alpha", "Gamma (Europe)"]),
        list("20260101", &["Beta"]),
    ];
    assert_eq!(in_use(&storage), after_second);

    // A still newer one drops another, and the first stays as well.
    use_pack("3.zip", &[gb("20260301", &second[1..])]);
    assert_eq!(
        in_use(&storage),
        [
            list("20260301", &["Gamma (Europe)"]),
            list("20260201", &["Alpha"]),
            list("20260101", &["Beta"]),
        ]
    );
    rollback_no_intro_pack_at(&storage).unwrap();
    assert_eq!(in_use(&storage), after_second);

    // Once a list has them all again, no older revision is needed.
    use_pack("4.zip", &[gb("20260401", &first)]);
    assert_eq!(
        in_use(&storage),
        [list("20260401", &["Alpha", "Beta", "Gamma"])]
    );
}

/// Some packs hold a list twice, by its numbers and by its date. When yours
/// stays, both stay.
#[test]
fn a_list_in_use_twice_stays_twice() {
    let dir = tempdir().unwrap();
    let storage = dir.path().join("store");
    let (one, two) = (
        gb("#408 + x002", &[("Alpha", "0000000A")]),
        gb("20260201", &[("Alpha", "0000000A"), ("Beta", "0000000B")]),
    );
    let mine = write_zip(
        &dir.path().join("mine.zip"),
        &[("1.dat", one.as_bytes()), ("2.dat", two.as_bytes())],
    );
    import_no_intro_pack_at(&mine, &storage).unwrap();
    let older = write_zip(
        &dir.path().join("older.zip"),
        &[("1.dat", gb("20260101", &[("Alpha", "0000000A")]).as_bytes())],
    );
    let report = stage_no_intro_pack_at(&older, &storage).unwrap();
    assert_eq!(report.accepted.len(), 2);
    assert_eq!(
        compare_staged_no_intro_pack_at(&storage).unwrap(),
        Some(NoIntroPackComparison::SameSnapshot)
    );
}

/// A CRC alone verifies nothing. A newer list that dropped the SHA-1 leaves the
/// older entry in use, unless it gives the file another name.
#[test]
fn an_entry_that_lost_its_sha1_stays_unless_it_was_renamed() {
    const SHA1: &str = "1111111111111111111111111111111111111111";
    for (new_name, stays) in [("Alpha", true), ("Alpha (Europe)", false)] {
        let dir = tempdir().unwrap();
        let storage = dir.path().join("store");
        let old = gb("20260101", &[("Alpha", "0000000A"), ("Beta", "0000000B")]).replace(
            "crc=\"0000000A\"",
            &format!("crc=\"0000000A\" sha1=\"{SHA1}\""),
        );
        let new = gb("20260201", &[(new_name, "0000000A"), ("Beta", "0000000B")]);
        for (name, list) in [("1.zip", old), ("2.zip", new)] {
            let pack = write_zip(&dir.path().join(name), &[("1.dat", list.as_bytes())]);
            stage_no_intro_pack_at(&pack, &storage).unwrap();
            activate_staged_no_intro_pack_at(&storage).unwrap();
        }
        let lists = in_use(&storage);
        assert_eq!(lists[0].0, "20260201");
        let older: Vec<_> = lists[1..].to_vec();
        let wanted = [("20260101".to_string(), vec!["Alpha".to_string()])];
        assert_eq!(older, if stays { &wanted[..] } else { &[] }, "{new_name}");
    }
}

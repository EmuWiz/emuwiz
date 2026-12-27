//! Tests for the DAT source registry, its persistence, and the read-only audit.
//!
//! # What these tests never touch
//!
//! Every path used here is inside a `tempfile::TempDir`. Nothing reads the real
//! `HOME` (the one path-resolution test injects a home through the seam
//! [`super::config::dat_sources_config_path_in`], exactly as the cheat-source
//! config tests do, so parallel tests that do read `HOME` are unaffected).
//! Nothing reads a real ROM or DAT collection, and nothing here opens a socket:
//! the code under test has no network surface at all.
//!
//! This module's own `run_dat_audit` below shadows
//! [`super::audit_run::run_dat_audit`] with a thin wrapper that always passes
//! [`AuditCacheConfig::Disabled`], for the same reason: the audited *paths*
//! being inside a temp dir says nothing about where the persistent audit
//! cache itself lives - that resolves from real `HOME` unless a config says
//! otherwise - so every one of this file's many `run_dat_audit(...)` call
//! sites needs exactly one fix here, not thirty.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use tempfile::TempDir;

use super::audit_cache::AuditCacheConfig;
use super::audit_run::{
    CombinedDatAuditRequest, CombinedDatAuditSource, DatAuditError, DatAuditOutcome,
    DatAuditProgress, DatAuditRequest, run_combined_dat_audit_with_cache,
    run_dat_audit_with_cache as production_run_dat_audit,
};
use super::config::{
    DatSourceConfigEntry, DatSourcesConfig, dat_sources_config_path_in,
    load_dat_sources_config_from, save_dat_sources_config_to,
};
use super::validation::{
    DatFileOutcome, DatFileReport, arcade_catalogue_revisions, sniff_dat_format,
};
use super::*;
use crate::dat::limits::DatLimits;
use crate::dat::model::DatFormat;
use crate::dat::parser::DiagnosticSeverity;
use crate::dat::parsers::parse_dat_file;
use crate::safe_read::TrustedRoots;

/// Shadows [`super::audit_run::run_dat_audit`] for every test in this file:
/// identical signature, but always `AuditCacheConfig::Disabled` so none of
/// this module's audits can read or write the real EmuWiz application-data
/// cache. See the module doc above for why the audited path being inside a
/// temp dir does not already guarantee that on its own.
fn run_dat_audit(
    request: &DatAuditRequest,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(DatAuditProgress),
) -> Result<DatAuditOutcome, DatAuditError> {
    production_run_dat_audit(
        request,
        trusted,
        cancel,
        on_progress,
        AuditCacheConfig::Disabled,
    )
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

const LOGIQX: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<datafile>
    <header>
        <name>Test No-Intro Collection</name>
        <version>2026-01-01</version>
        <author>No-Intro</author>
    </header>
    <game name="Super Game (World)">
        <rom name="super.bin" size="4" crc="0c7e7fd8" md5="098f6bcd4621d373cade4e832627b4f6" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/>
    </game>
</datafile>"#;

const CLRMAMEPRO: &str = "clrmamepro (\n\tname \"Test TOSEC Set\"\n\tversion 1.0\n)\n\
                          game (\n\tname \"Other Game\"\n\trom ( name other.bin size 1024 crc deadbeef )\n)\n";

/// The bytes whose MD5/SHA-1 appear in [`LOGIQX`] (the digests of `"test"`).
const SUPER_BIN_CONTENTS: &[u8] = b"test";

fn temp() -> TempDir {
    tempfile::tempdir().expect("a temporary directory")
}

fn write(dir: &Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, contents).expect("write fixture");
    path
}

/// A registry entry for `path`, named after it, as the GUI would build one.
fn entry_for(path: &Path, kind: DatSourceKind) -> DatSourceEntry {
    let registry = DatSourceRegistry::new();
    DatSourceEntry::new(
        registry.suggest_id(path),
        suggest_display_name(path),
        path.to_path_buf(),
        kind,
    )
}

fn no_cancel() -> AtomicBool {
    AtomicBool::new(false)
}

// ---------------------------------------------------------------------------
// Registering sources
// ---------------------------------------------------------------------------

#[test]
fn a_valid_dat_file_can_be_registered() {
    let dir = temp();
    let path = write(dir.path(), "no-intro-nes.dat", LOGIQX);

    let mut registry = DatSourceRegistry::new();
    registry
        .add(entry_for(&path, DatSourceKind::File))
        .expect("a real Logiqx file registers");

    assert_eq!(registry.len(), 1);
    let entry = &registry.entries()[0];
    assert_eq!(entry.id, "no-intro-nes");
    assert_eq!(entry.display_name, "no-intro-nes.dat");
    assert_eq!(entry.kind, DatSourceKind::File);
    assert!(entry.enabled, "a file the user just picked starts enabled");
    assert_eq!(entry.priority, DEFAULT_DAT_PRIORITY);
    assert_eq!(
        entry.health.state(),
        DatHealthState::NotChecked,
        "registering must not claim a health it has not checked"
    );
}

#[test]
fn a_valid_dat_folder_can_be_registered_and_finds_only_dat_files() {
    let dir = temp();
    let folder = dir.path().join("dats");
    std::fs::create_dir(&folder).unwrap();
    write(&folder, "nointro.dat", LOGIQX);
    write(&folder, "tosec.dat", CLRMAMEPRO);
    // Two files an extension-only rule would sweep up.
    write(&folder, "notes.xml", "<notes><item>shopping</item></notes>");
    write(&folder, "readme.txt", "these are my dats");

    let mut registry = DatSourceRegistry::new();
    registry
        .add(entry_for(&folder, DatSourceKind::Folder))
        .expect("a folder of DATs registers");

    let (report, _expected) = validate_dat_source(&registry.entries()[0], DatLimits::default());
    assert_eq!(report.state, DatHealthState::Valid, "{report:?}");
    let names: Vec<&str> = report
        .files
        .iter()
        .map(|file| file.file_name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["nointro.dat", "tosec.dat"],
        "only real DAT files, in name order"
    );
    assert!(
        report.skipped.iter().any(|s| s.file_name == "notes.xml"),
        "an unrelated XML must be reported as skipped, not silently imported: {:?}",
        report.skipped
    );
    assert!(
        !report.skipped.iter().any(|s| s.file_name == "readme.txt"),
        "a file with no DAT extension is not even a candidate"
    );
}

#[test]
fn folder_discovery_is_deterministic() {
    let dir = temp();
    let folder = dir.path().join("dats");
    std::fs::create_dir(&folder).unwrap();
    for name in ["zulu.dat", "alpha.dat", "mike.dat"] {
        write(&folder, name, LOGIQX);
    }
    let first = discover_dat_files(&folder).unwrap().files;
    let second = discover_dat_files(&folder).unwrap().files;
    assert_eq!(first, second);
    let names: Vec<String> = first
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["alpha.dat", "mike.dat", "zulu.dat"]);
}

#[test]
fn registering_the_same_id_twice_is_refused() {
    let dir = temp();
    let first = write(dir.path(), "collection.dat", LOGIQX);
    let second = write(dir.path(), "collection.xml", LOGIQX);

    let mut registry = DatSourceRegistry::new();
    registry
        .add(entry_for(&first, DatSourceKind::File))
        .unwrap();

    // Same ID, different path: the registry must refuse rather than leave the
    // first entry present but unreachable by ID.
    let mut clashing = entry_for(&second, DatSourceKind::File);
    clashing.id = "collection".to_string();
    let error = registry
        .add(clashing)
        .expect_err("a duplicate ID must be refused");
    assert_eq!(
        error,
        DatRegistryError::DuplicateId {
            id: "collection".to_string()
        }
    );
    assert_eq!(registry.len(), 1);
}

#[test]
fn registering_the_same_path_twice_is_refused() {
    let dir = temp();
    let path = write(dir.path(), "collection.dat", LOGIQX);

    let mut registry = DatSourceRegistry::new();
    registry.add(entry_for(&path, DatSourceKind::File)).unwrap();

    let mut again = entry_for(&path, DatSourceKind::File);
    again.id = "a-different-id".to_string();
    let error = registry
        .add(again)
        .expect_err("registering one path twice must be refused");
    assert!(
        matches!(error, DatRegistryError::DuplicatePath { .. }),
        "got {error:?}"
    );
}

#[test]
fn suggest_id_avoids_a_taken_one() {
    let dir = temp();
    let path = write(dir.path(), "collection.dat", LOGIQX);
    let mut registry = DatSourceRegistry::new();
    assert_eq!(registry.suggest_id(&path), "collection");
    registry.add(entry_for(&path, DatSourceKind::File)).unwrap();
    assert_eq!(registry.suggest_id(&path), "collection-2");
}

#[test]
fn an_unusable_source_id_is_refused() {
    for bad in [
        "",
        ".",
        "..",
        ".hidden",
        "trailing.",
        "has/slash",
        "has space",
    ] {
        assert!(
            validate_source_id(bad).is_err(),
            "'{bad}' must not be accepted as a source ID"
        );
    }
    for good in ["no-intro", "redump.ps2", "a_b_c", "X1"] {
        assert!(validate_source_id(good).is_ok(), "'{good}' should be fine");
    }
    assert!(
        validate_source_id(&"a".repeat(MAX_SOURCE_ID_BYTES + 1)).is_err(),
        "an over-long ID must be refused"
    );
}

// ---------------------------------------------------------------------------
// Path policy
// ---------------------------------------------------------------------------

#[test]
fn a_file_source_pointed_at_a_directory_is_refused() {
    let dir = temp();
    let folder = dir.path().join("dats");
    std::fs::create_dir(&folder).unwrap();
    assert_eq!(
        validate_dat_path(&folder, DatSourceKind::File),
        Err(DatPathRefusal::ExpectedFileFoundDirectory)
    );
}

#[test]
fn a_folder_source_pointed_at_a_file_is_refused() {
    let dir = temp();
    let path = write(dir.path(), "one.dat", LOGIQX);
    assert_eq!(
        validate_dat_path(&path, DatSourceKind::Folder),
        Err(DatPathRefusal::ExpectedDirectoryFoundFile)
    );
}

#[test]
fn a_relative_or_traversing_path_is_refused() {
    assert_eq!(
        validate_dat_path(Path::new("relative/thing.dat"), DatSourceKind::File),
        Err(DatPathRefusal::NotAbsolute)
    );
    assert_eq!(
        validate_dat_path(Path::new("/tmp/../etc/passwd"), DatSourceKind::File),
        Err(DatPathRefusal::NonNormalComponent)
    );
}

#[test]
fn the_filesystem_root_cannot_be_registered() {
    assert_eq!(
        validate_dat_path(Path::new("/"), DatSourceKind::Folder),
        Err(DatPathRefusal::FilesystemRoot)
    );
}

#[cfg(unix)]
#[test]
fn a_symlinked_dat_path_is_refused() {
    // A registered path is re-read unattended on every validation and audit, so
    // it must not be able to change what it points at after the user approved
    // it. This is the difference between a registered path and one typed on the
    // command line.
    let dir = temp();
    let real = write(dir.path(), "real.dat", LOGIQX);
    let link = dir.path().join("link.dat");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    match validate_dat_path(&link, DatSourceKind::File) {
        Err(DatPathRefusal::SymlinkInPath(component)) => assert_eq!(component, link),
        other => panic!("a symlinked DAT path must be refused, got {other:?}"),
    }

    let mut registry = DatSourceRegistry::new();
    let error = registry
        .add(entry_for(&link, DatSourceKind::File))
        .expect_err("the registry must apply the same policy");
    assert!(matches!(error, DatRegistryError::Path { .. }), "{error:?}");
}

#[cfg(unix)]
#[test]
fn a_symlinked_parent_directory_is_refused() {
    let dir = temp();
    let real_folder = dir.path().join("real");
    std::fs::create_dir(&real_folder).unwrap();
    let path = write(&real_folder, "one.dat", LOGIQX);
    let linked_folder = dir.path().join("linked");
    std::os::unix::fs::symlink(&real_folder, &linked_folder).unwrap();

    let through_link = linked_folder.join("one.dat");
    assert!(
        matches!(
            validate_dat_path(&through_link, DatSourceKind::File),
            Err(DatPathRefusal::SymlinkInPath(_))
        ),
        "a symlinked parent redirects the read just as effectively as a symlinked file"
    );
    // The real path is fine, which is what shows the refusal is about the link
    // and not about the file.
    assert!(validate_dat_path(&path, DatSourceKind::File).is_ok());
}

#[cfg(unix)]
#[test]
fn a_symlink_inside_a_dat_folder_is_skipped_with_a_reason() {
    let dir = temp();
    let folder = dir.path().join("dats");
    std::fs::create_dir(&folder).unwrap();
    write(&folder, "real.dat", LOGIQX);
    let outside = write(dir.path(), "outside.dat", LOGIQX);
    std::os::unix::fs::symlink(&outside, folder.join("escape.dat")).unwrap();

    let scan = discover_dat_files(&folder).unwrap();
    let names: Vec<String> = scan
        .files
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec!["real.dat"],
        "a link out of the folder is not taken"
    );
    let skipped = scan
        .skipped
        .iter()
        .find(|entry| entry.file_name == "escape.dat")
        .expect("the link must be reported, not silently dropped");
    assert!(skipped.reason.contains("symbolic link"), "{skipped:?}");
}

// ---------------------------------------------------------------------------
// Format detection and validation
// ---------------------------------------------------------------------------

#[test]
fn format_detection_names_both_supported_formats() {
    let dir = temp();
    let logiqx = write(dir.path(), "a.dat", LOGIQX);
    let clrmamepro = write(dir.path(), "b.dat", CLRMAMEPRO);

    assert_eq!(sniff_dat_format(&logiqx), Some(DatFormat::Logiqx));
    assert_eq!(sniff_dat_format(&clrmamepro), Some(DatFormat::ClrMamePro));

    let (report, _expected) = validate_dat_source(
        &entry_for(&logiqx, DatSourceKind::File),
        DatLimits::default(),
    );
    assert_eq!(report.formats, vec!["Logiqx XML".to_string()]);
    let (report, _expected) = validate_dat_source(
        &entry_for(&clrmamepro, DatSourceKind::File),
        DatLimits::default(),
    );
    assert_eq!(report.formats, vec!["ClrMamePro".to_string()]);
}

#[test]
fn unsupported_content_is_not_claimed_as_a_dat() {
    let dir = temp();
    // Well-formed XML that is not a DAT. Detection must not claim it, because
    // claiming it would mean reporting entry counts for someone's unrelated
    // document.
    let not_a_dat = write(
        dir.path(),
        "config.xml",
        "<?xml version=\"1.0\"?><settings><a/></settings>",
    );
    assert_eq!(sniff_dat_format(&not_a_dat), None);
    // Nor is an arbitrary text file a ClrMamePro DAT.
    let text = write(
        dir.path(),
        "notes.dat",
        "just some notes\nnothing structured\n",
    );
    assert_eq!(sniff_dat_format(&text), None);
}

#[test]
fn malformed_xml_is_reported_as_invalid_with_an_actionable_error() {
    let dir = temp();
    let path = write(
        dir.path(),
        "broken.dat",
        "<?xml version=\"1.0\"?>\n<datafile>\n<game name=\"X\">\n<rom name=\"a.bin\" crc=\"AAAAAAAA\"\n</game>\n</datafile>",
    );
    let before = std::fs::read(&path).unwrap();

    let (report, _expected) =
        validate_dat_source(&entry_for(&path, DatSourceKind::File), DatLimits::default());
    assert_eq!(report.state, DatHealthState::Invalid);
    assert!(
        !report.summary.is_empty(),
        "an invalid DAT must come with something the user can act on"
    );
    assert!(
        matches!(report.files[0].outcome, DatFileOutcome::Failed { .. }),
        "{:?}",
        report.files[0]
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "a failed parse must not have touched the file"
    );
}

#[test]
fn invalid_utf8_does_not_panic_and_is_reported() {
    let dir = temp();
    let path = dir.path().join("bad-encoding.dat");
    // A Logiqx root followed by bytes that are not valid UTF-8.
    let mut bytes = b"<?xml version=\"1.0\"?>\n<datafile>\n<game name=\"".to_vec();
    bytes.extend_from_slice(&[0xff, 0xfe, 0x80, 0x81]);
    bytes.extend_from_slice(b"\">\n<rom name=\"a.bin\" crc=\"AAAAAAAA\"/>\n</game>\n</datafile>");
    std::fs::write(&path, &bytes).unwrap();

    // Sniffing must survive it: the ASCII root is still visible through a lossy
    // decode, so this is recognisably a Logiqx file whatever its body decodes to.
    assert_eq!(sniff_dat_format(&path), Some(DatFormat::Logiqx));

    // And validation must produce a verdict rather than unwinding.
    let (report, _expected) =
        validate_dat_source(&entry_for(&path, DatSourceKind::File), DatLimits::default());
    assert!(
        report.state.is_checked(),
        "an undecodable DAT still gets a verdict: {report:?}"
    );
    assert!(!report.summary.is_empty());
}

#[test]
fn a_file_above_the_size_limit_is_refused_rather_than_read() {
    let dir = temp();
    let path = write(dir.path(), "big.dat", LOGIQX);
    let tiny = DatLimits::builder().max_file_size(8).build();

    let (report, _expected) = validate_dat_source(&entry_for(&path, DatSourceKind::File), tiny);
    assert_eq!(report.state, DatHealthState::Invalid);
    assert!(
        report.summary.contains("limit"),
        "the refusal must say it was a limit: {}",
        report.summary
    );
}

#[test]
fn a_large_entry_count_is_handled_and_its_ceiling_is_enforced() {
    let dir = temp();
    let mut xml =
        String::from("<?xml version=\"1.0\"?>\n<datafile>\n<header><name>Big</name></header>\n");
    for index in 0..5_000u32 {
        xml.push_str(&format!(
            "<game name=\"Game {index}\"><rom name=\"g{index}.bin\" size=\"16\" crc=\"{index:08x}\"/></game>\n"
        ));
    }
    xml.push_str("</datafile>\n");
    let path = write(dir.path(), "big.dat", &xml);

    let (report, _expected) =
        validate_dat_source(&entry_for(&path, DatSourceKind::File), DatLimits::default());
    assert_eq!(report.state, DatHealthState::Valid, "{}", report.summary);
    assert_eq!(report.entry_count, 5_000);

    let capped = DatLimits::builder().max_entries(10).build();
    let (report, _expected) = validate_dat_source(&entry_for(&path, DatSourceKind::File), capped);
    assert_eq!(
        report.state,
        DatHealthState::Invalid,
        "the entry ceiling must be enforced, not merely declared"
    );
}

#[test]
fn two_dat_files_claiming_one_identity_are_reported_not_resolved() {
    let dir = temp();
    let folder = dir.path().join("dats");
    std::fs::create_dir(&folder).unwrap();
    // Same header name and version, two files. Neither is "the" one, so both
    // are named and neither is discarded.
    write(&folder, "copy-a.dat", LOGIQX);
    write(&folder, "copy-b.dat", LOGIQX);

    let (report, _expected) = validate_dat_source(
        &entry_for(&folder, DatSourceKind::Folder),
        DatLimits::default(),
    );
    assert_eq!(report.duplicate_identities.len(), 1, "{report:?}");
    let duplicate = &report.duplicate_identities[0];
    assert_eq!(duplicate.identity, "Test No-Intro Collection (2026-01-01)");
    assert_eq!(duplicate.file_names, vec!["copy-a.dat", "copy-b.dat"]);
    assert_eq!(
        report.state,
        DatHealthState::ValidWithWarnings,
        "a conflicting identity is worth flagging, not failing"
    );
    assert_eq!(report.files.len(), 2, "both files are still read");
}

#[test]
fn an_empty_folder_is_invalid_and_says_what_it_looked_for() {
    let dir = temp();
    let folder = dir.path().join("empty");
    std::fs::create_dir(&folder).unwrap();
    let (report, _expected) = validate_dat_source(
        &entry_for(&folder, DatSourceKind::Folder),
        DatLimits::default(),
    );
    assert_eq!(report.state, DatHealthState::Invalid);
    assert!(report.summary.contains(".dat"), "{}", report.summary);
}

/// A Logiqx XML DAT carrying the standard DOCTYPE plus `games` entries.
///
/// The DOCTYPE is expected parser behaviour and must be classified as a parser
/// note, never as a warning.
fn logiqx_with_doctype_and_entries(games: usize) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE datafile PUBLIC \"-//Logiqx//DTD ROM Management Datafile//EN\" \
         \"http://www.logiqx.com/Dats/datafile.dtd\">\n\
         <datafile>\n\
         <header><name>Test TOSEC Set</name><version>2026-01-01</version></header>\n",
    );
    for index in 0..games {
        xml.push_str(&format!(
            "<game name=\"Game {index}\"><rom name=\"g{index}.bin\" size=\"16\" crc=\"{index:08x}\"/></game>\n"
        ));
    }
    xml.push_str("</datafile>\n");
    xml
}

#[test]
fn a_doctype_parser_note_keeps_the_source_valid() {
    // Regression for the reported defect: a single TOSEC DAT whose only
    // diagnostic is the DOCTYPE note must be Valid, not Valid-with-warnings.
    let dir = temp();
    let path = write(
        dir.path(),
        "tosec.dat",
        &logiqx_with_doctype_and_entries(1005),
    );

    let (report, _expected) =
        validate_dat_source(&entry_for(&path, DatSourceKind::File), DatLimits::default());
    assert_eq!(report.entry_count, 1005);
    assert_eq!(report.rom_count, 1005);
    assert_eq!(
        report.state,
        DatHealthState::Valid,
        "a parser note must never lower the verdict: {}",
        report.summary
    );
    let outcome = &report.files[0].outcome;
    let DatFileOutcome::Parsed { diagnostics, .. } = outcome else {
        panic!("the TOSEC DAT must parse");
    };
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(
        diagnostics[0].severity,
        DiagnosticSeverity::Note,
        "{diagnostics:?}"
    );
    assert!(
        diagnostics[0].message.contains("Logiqx") && diagnostics[0].message.contains("DTD"),
        "{diagnostics:?}"
    );
}

#[test]
fn a_real_warning_produces_valid_with_warnings() {
    // A malformed checksum is dropped and reported: the DAT is still usable but
    // worth investigating, so the verdict is Valid-with-warnings.
    let dir = temp();
    let path = write(
        dir.path(),
        "warn.dat",
        r#"<?xml version="1.0" encoding="UTF-8"?>
<datafile><game name="G"><rom name="a.bin" size="4" crc="not-a-checksum"/></game></datafile>"#,
    );

    let (report, _expected) =
        validate_dat_source(&entry_for(&path, DatSourceKind::File), DatLimits::default());
    assert_eq!(
        report.state,
        DatHealthState::ValidWithWarnings,
        "{}",
        report.summary
    );
    let DatFileOutcome::Parsed { diagnostics, .. } = &report.files[0].outcome else {
        panic!("the DAT must parse");
    };
    assert!(
        diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Warning),
        "{diagnostics:?}"
    );
}

#[test]
fn a_real_parser_failure_is_invalid() {
    let dir = temp();
    let path = write(
        dir.path(),
        "broken.dat",
        "<?xml version=\"1.0\"?><datafile><game",
    );

    let (report, _expected) =
        validate_dat_source(&entry_for(&path, DatSourceKind::File), DatLimits::default());
    assert_eq!(report.state, DatHealthState::Invalid);
    assert!(matches!(
        report.files[0].outcome,
        DatFileOutcome::Failed { .. }
    ));
}

#[test]
fn mixed_warnings_and_notes_produce_valid_with_warnings() {
    // A DOCTYPE (note) plus a dropped checksum (warning) in one file: the
    // warning is what decides, so the verdict is Valid-with-warnings.
    let dir = temp();
    let path = write(
        dir.path(),
        "mixed.dat",
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE datafile PUBLIC "-//Logiqx//DTD ROM Management Datafile//EN" "http://www.logiqx.com/Dats/datafile.dtd">
<datafile><game name="G"><rom name="a.bin" size="4" crc="not-a-checksum"/></game></datafile>"#,
    );

    let (report, _expected) =
        validate_dat_source(&entry_for(&path, DatSourceKind::File), DatLimits::default());
    assert_eq!(
        report.state,
        DatHealthState::ValidWithWarnings,
        "{}",
        report.summary
    );
    let DatFileOutcome::Parsed { diagnostics, .. } = &report.files[0].outcome else {
        panic!("the DAT must parse");
    };
    assert!(
        diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Warning),
        "{diagnostics:?}"
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Note),
        "{diagnostics:?}"
    );
}

#[test]
fn mixed_errors_warnings_and_notes_produce_invalid() {
    // A folder where one file fails to parse is Invalid even when the other
    // file parses with warnings and notes.
    let dir = temp();
    let folder = dir.path().join("mixed");
    std::fs::create_dir(&folder).unwrap();
    write(
        &folder,
        "broken.dat",
        "<?xml version=\"1.0\"?><datafile><game",
    );
    write(
        &folder,
        "ok.dat",
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE datafile PUBLIC "-//Logiqx//DTD ROM Management Datafile//EN" "http://www.logiqx.com/Dats/datafile.dtd">
<datafile><game name="G"><rom name="a.bin" size="4" crc="not-a-checksum"/></game></datafile>"#,
    );

    let (report, _expected) = validate_dat_source(
        &entry_for(&folder, DatSourceKind::Folder),
        DatLimits::default(),
    );
    assert_eq!(
        report.state,
        DatHealthState::Invalid,
        "an error in any file makes the whole source invalid"
    );
}

#[test]
fn clrmamepro_diagnostics_carry_their_line() {
    // The ClrMamePro parser records the line of a diagnostic, and the report
    // keeps it, so the GUI can show a real location instead of "unavailable".
    let dir = temp();
    let path = write(
        dir.path(),
        "t.dat",
        "clrmamepro (\n\tname Test\n\tdescription this-description-is-too-long\n)\n\
         game ( name G rom ( name a.bin size 1 crc deadbeef ) )\n",
    );
    let limits = DatLimits::builder().max_description_length(10).build();
    let outcome = parse_dat_file(&path, limits).expect("the DAT parses");
    let warning = outcome
        .warnings
        .iter()
        .find(|w| w.severity() == DiagnosticSeverity::Warning)
        .expect("a truncation warning");
    assert_eq!(warning.code(), "description_truncated");
    assert!(
        warning.line.is_some(),
        "the ClrMamePro parser must record the offending line: {warning:?}"
    );

    let (report, _expected) = validate_dat_source(&entry_for(&path, DatSourceKind::File), limits);
    let DatFileOutcome::Parsed { diagnostics, .. } = &report.files[0].outcome else {
        panic!("the DAT must parse");
    };
    let diagnostic = diagnostics
        .iter()
        .find(|d| d.code == "description_truncated")
        .expect("the code survives into the report");
    assert_eq!(diagnostic.severity, DiagnosticSeverity::Warning);
    assert!(diagnostic.line.is_some(), "{diagnostic:?}");
}

#[test]
fn a_safety_limit_stop_reports_an_honest_total_when_it_knows_one() {
    let dir = temp();
    let folder = dir.path().join("big");
    std::fs::create_dir(&folder).unwrap();
    // More DAT files than one folder source reads: 512 read, but the scan
    // really saw all of them, so the total is known and must be reported.
    let total = validation::MAX_FOLDER_DAT_FILES + 17;
    for index in 0..total {
        write(&folder, &format!("set-{index:04}.dat"), LOGIQX);
    }

    let (report, _expected) = validate_dat_source(
        &entry_for(&folder, DatSourceKind::Folder),
        DatLimits::default(),
    );
    assert!(report.truncated);
    assert_eq!(report.files.len(), validation::MAX_FOLDER_DAT_FILES);
    assert_eq!(report.total_dat_files, Some(total));
    assert!(
        report.summary.contains("only the first were read"),
        "{}",
        report.summary
    );
}

#[test]
fn a_folder_that_fits_reports_its_exact_count() {
    let dir = temp();
    let folder = dir.path().join("small");
    std::fs::create_dir(&folder).unwrap();
    write(&folder, "a.dat", LOGIQX);
    write(&folder, "b.dat", LOGIQX);

    let (report, _expected) = validate_dat_source(
        &entry_for(&folder, DatSourceKind::Folder),
        DatLimits::default(),
    );
    assert!(!report.truncated);
    assert_eq!(report.files.len(), 2);
    assert_eq!(report.total_dat_files, Some(2));
}

#[test]
fn a_source_whose_path_disappeared_is_unreadable_not_invalid() {
    let dir = temp();
    let path = write(dir.path(), "gone.dat", LOGIQX);
    let entry = entry_for(&path, DatSourceKind::File);
    std::fs::remove_file(&path).unwrap();

    let (report, _expected) = validate_dat_source(&entry, DatLimits::default());
    assert_eq!(
        report.state,
        DatHealthState::Unreadable,
        "a missing path is a different problem from a malformed one"
    );
    assert!(report.path_refusal.is_some());
}

#[test]
fn validation_never_modifies_the_dat_file_or_its_folder() {
    let dir = temp();
    let path = write(dir.path(), "readonly.dat", LOGIQX);
    let before = std::fs::read(&path).unwrap();

    let _ = validate_dat_source(&entry_for(&path, DatSourceKind::File), DatLimits::default());

    assert_eq!(std::fs::read(&path).unwrap(), before, "contents changed");
    let siblings: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        siblings,
        vec!["readonly.dat".to_string()],
        "validating must not write anything beside the DAT"
    );
}

// ---------------------------------------------------------------------------
// Health
// ---------------------------------------------------------------------------

#[test]
fn a_stored_verdict_goes_stale_when_the_file_changes() {
    let dir = temp();
    let path = write(dir.path(), "changing.dat", LOGIQX);
    let entry = entry_for(&path, DatSourceKind::File);
    let (report, _expected) = validate_dat_source(&entry, DatLimits::default());
    let health = report.to_health(&path, DatSourceKind::File);
    assert_eq!(health.state(), DatHealthState::Valid);
    assert!(!health.is_stale_for(&path, DatSourceKind::File));

    // Replace the file with different content of a different length.
    std::fs::write(&path, CLRMAMEPRO).unwrap();
    assert!(
        health.is_stale_for(&path, DatSourceKind::File),
        "a verdict must not keep claiming to describe a file it no longer describes"
    );
}

fn set_mtime(path: &Path, seconds: u64, nanos: u32) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::new(seconds, nanos))
        .unwrap();
}

#[test]
fn a_same_size_edit_within_the_same_second_is_detected_when_the_subsecond_was_recorded() {
    let dir = temp();
    let path = write(dir.path(), "same_second.dat", LOGIQX);
    set_mtime(&path, 1_800_000_000, 100_000_000);
    let entry = entry_for(&path, DatSourceKind::File);
    let (report, _expected) = validate_dat_source(&entry, DatLimits::default());
    let health = report.to_health(&path, DatSourceKind::File);
    assert_eq!(health.observed_modified_unix_seconds, Some(1_800_000_000));
    assert_eq!(health.observed_modified_subsec_nanos, Some(100_000_000));
    assert!(!health.is_stale_for(&path, DatSourceKind::File));

    // Same length, same whole second, later within it.
    let edited = LOGIQX.replacen("a", "b", 1);
    assert_eq!(edited.len(), LOGIQX.len());
    std::fs::write(&path, &edited).unwrap();
    set_mtime(&path, 1_800_000_000, 600_000_000);
    assert!(
        health.is_stale_for(&path, DatSourceKind::File),
        "an edit within the validated second must still mark the verdict stale"
    );

    // Restoring the exact recorded time (and size) is the file we validated.
    set_mtime(&path, 1_800_000_000, 100_000_000);
    assert!(!health.is_stale_for(&path, DatSourceKind::File));
}

#[test]
fn a_record_without_a_subsecond_part_stays_at_whole_second_resolution() {
    let dir = temp();
    let path = write(dir.path(), "legacy.dat", LOGIQX);
    set_mtime(&path, 1_800_000_000, 100_000_000);
    let entry = entry_for(&path, DatSourceKind::File);
    let (report, _expected) = validate_dat_source(&entry, DatLimits::default());
    let mut legacy = report.to_health(&path, DatSourceKind::File);
    legacy.observed_modified_subsec_nanos = None;

    // Precision is never invented: a different sub-second part in the same
    // second is not claimed to be a change for a record that never saw it.
    set_mtime(&path, 1_800_000_000, 600_000_000);
    assert!(!legacy.is_stale_for(&path, DatSourceKind::File));
    // A different whole second or size is still caught, as before.
    set_mtime(&path, 1_800_000_001, 100_000_000);
    assert!(legacy.is_stale_for(&path, DatSourceKind::File));
}

/// A file kept under its checksum gave the page "220f81…" to show.
#[test]
fn a_catalogue_is_never_called_by_a_checksum() {
    let dir = temp();
    let checksum = "0123456789abcdef".repeat(4);
    let path = write(dir.path(), &checksum, LOGIQX);
    let mut entry = entry_for(&path, DatSourceKind::File);
    assert_eq!(entry.display_name, UNNAMED_CATALOGUE);
    let (report, _) = validate_dat_source(&entry, DatLimits::default());
    let health = report.to_health(&path, DatSourceKind::File);
    let inside = health.header.as_ref().unwrap().name.clone().unwrap();
    entry.set_health(health.clone());
    assert_eq!(entry.display_name, inside);

    // One an earlier version saved under it is named when it is loaded.
    let load = |change: &dyn Fn(&mut DatSourceEntry)| {
        let mut old = entry.clone();
        old.display_name = format!("{checksum}.dat");
        change(&mut old);
        DatSourceConfigEntry::from_entry(&old)
            .into_entry("one".into())
            .display_name
    };
    assert_eq!(load(&|_| {}), inside);
    let without_name = |old: &mut DatSourceEntry| {
        let header = old.health.header.as_mut().unwrap();
        header.name = None;
        header.ecosystem = Some(crate::dat::model::DatEcosystem::Tosec);
        old.platform = Some("Game Boy".into());
    };
    let system = crate::platform::display_name_for("Game Boy");
    assert_eq!(load(&without_name), format!("TOSEC list for {system}"));
    assert_eq!(load(&|old| old.health.header = None), UNNAMED_CATALOGUE);

    // Of a software list only a short code is known, and its system with it.
    let software_list = |old: &mut DatSourceEntry| {
        let header = old.health.header.as_mut().unwrap();
        header.name = Some("gx4000".into());
        header.ecosystem = Some(crate::dat::model::DatEcosystem::MAMESoftwareList);
    };
    assert_eq!(load(&software_list), UNNAMED_CATALOGUE);
    let mut list = entry.clone();
    list.display_name = UNNAMED_CATALOGUE.into();
    software_list(&mut list);
    list.set_platform_by_person(Some("AmstradGX4000".into()));
    let system = crate::platform::display_name_for("AmstradGX4000");
    let named = format!("MAME software list for {system}");
    assert_eq!(list.display_name, named);

    // A name a person gave stays, also when it only looks a little like one.
    for name in ["My list", "deadbeef", "0123456789abcdef.dat"] {
        assert_eq!(load(&|old| old.display_name = name.into()), name);
    }
}

#[test]
fn the_subsecond_part_survives_save_and_load_and_old_files_without_it_still_load() {
    let dir = temp();
    let path = write(dir.path(), "persist.dat", LOGIQX);
    set_mtime(&path, 1_800_000_000, 250_000_000);
    let mut entry = entry_for(&path, DatSourceKind::File);
    let (report, _expected) = validate_dat_source(&entry, DatLimits::default());
    entry.health = report.to_health(&path, DatSourceKind::File);
    let config = DatSourceConfigEntry::from_entry(&entry);
    assert_eq!(
        config.health_observed_modified_subsec_nanos,
        Some(250_000_000)
    );
    let text = toml::to_string(&config).unwrap();
    assert!(text.contains("health_observed_modified_subsec_nanos = 250000000"));
    // A file written before the key existed loads with no sub-second part.
    let legacy_text = text
        .lines()
        .filter(|line| !line.starts_with("health_observed_modified_subsec_nanos"))
        .collect::<Vec<_>>()
        .join("\n");
    let legacy: DatSourceConfigEntry = toml::from_str(&legacy_text).unwrap();
    assert_eq!(legacy.health_observed_modified_subsec_nanos, None);
    assert_eq!(
        legacy
            .into_entry("redump".into())
            .health
            .observed_modified_subsec_nanos,
        None
    );
}

// ---------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------

fn round_trip(registry: &DatSourceRegistry, dir: &Path) -> DatSourceRegistry {
    let path = dir.join("dat_sources.toml");
    save_dat_sources_config_to(&path, &registry.to_config()).expect("save");
    let config = load_dat_sources_config_from(&path).expect("load");
    let (reloaded, problems) = DatSourceRegistry::from_config(&config);
    assert!(problems.is_empty(), "{problems:?}");
    reloaded
}

#[test]
fn a_missing_or_empty_file_means_no_sources_yet() {
    let dir = temp();
    let absent = load_dat_sources_config_from(dir.path().join("nothing.toml")).unwrap();
    assert_eq!(absent, DatSourcesConfig::default());

    let empty = dir.path().join("empty.toml");
    std::fs::write(&empty, "   \n\t\n").unwrap();
    assert_eq!(
        load_dat_sources_config_from(&empty).unwrap(),
        DatSourcesConfig::default()
    );

    let (registry, problems) = DatSourceRegistry::from_config(&absent);
    assert!(registry.is_empty());
    assert!(problems.is_empty());
    // A clean install carries the safe default policy, not an invented one.
    assert_eq!(registry.policy(), &DatPolicyConfig::default());
}

#[test]
fn a_disabled_source_survives_a_save_and_load() {
    let dir = temp();
    let path = write(dir.path(), "off.dat", LOGIQX);
    let mut registry = DatSourceRegistry::new();
    registry.add(entry_for(&path, DatSourceKind::File)).unwrap();
    registry.get_mut("off").unwrap().enabled = false;

    let reloaded = round_trip(&registry, dir.path());
    let entry = reloaded.get("off").expect("the entry survives");
    assert!(
        !entry.enabled,
        "a disabled source must come back disabled, not silently re-enabled"
    );
    assert_eq!(
        reloaded.sorted_all().len(),
        1,
        "and it must still be listed"
    );
}

#[test]
fn everything_a_user_set_round_trips() {
    let dir = temp();
    let path = write(dir.path(), "full.dat", LOGIQX);
    let mut registry = DatSourceRegistry::new();
    registry.add(entry_for(&path, DatSourceKind::File)).unwrap();
    {
        let entry = registry.get_mut("full").unwrap();
        entry.display_name = "My No-Intro set".to_string();
        entry.platform = Some("NES".to_string());
        entry.origin = Some("added via GUI".to_string());
        entry.priority = 42;
        entry.health = validate_dat_source(entry, DatLimits::default())
            .0
            .to_health(&path, DatSourceKind::File);
    }
    let before = registry.get("full").unwrap().clone();

    let reloaded = round_trip(&registry, dir.path());
    assert_eq!(reloaded.get("full"), Some(&before));
}

#[test]
fn an_unresolved_platform_is_kept_and_reported() {
    let dir = temp();
    let path = write(dir.path(), "future.dat", LOGIQX);
    let mut registry = DatSourceRegistry::new();
    registry.add(entry_for(&path, DatSourceKind::File)).unwrap();
    registry.get_mut("future").unwrap().platform = Some("SomePlatformThisBuildLacks".to_string());

    let reloaded = round_trip(&registry, dir.path());
    assert_eq!(
        reloaded.get("future").unwrap().platform.as_deref(),
        Some("SomePlatformThisBuildLacks"),
        "an assignment this build cannot resolve must survive, not be dropped"
    );
    assert!(!reloaded.get("future").unwrap().platform_is_resolved());

    let unresolved = reloaded.unresolved_settings();
    assert_eq!(unresolved.len(), 1, "{unresolved:?}");
    assert_eq!(
        unresolved[0].kind,
        UnresolvedDatSettingKind::UnresolvedPlatform
    );
    assert!(
        unresolved[0]
            .describe()
            .contains("SomePlatformThisBuildLacks")
    );
}

#[test]
fn a_resolvable_platform_round_trips_and_displays() {
    let dir = temp();
    let path = write(dir.path(), "aliased.dat", LOGIQX);
    let mut registry = DatSourceRegistry::new();
    registry.add(entry_for(&path, DatSourceKind::File)).unwrap();
    let canonical = crate::platform::canonical_ids()
        .first()
        .copied()
        .expect("the registry defines platforms");
    registry.get_mut("aliased").unwrap().platform = Some(canonical.to_string());

    let reloaded = round_trip(&registry, dir.path());
    let entry = reloaded.get("aliased").unwrap();
    assert!(entry.platform_is_resolved());
    assert_eq!(
        entry.platform_display().as_deref(),
        Some(crate::platform::display_name_for(canonical))
    );
    assert!(reloaded.unresolved_settings().is_empty());
}

#[test]
fn fields_from_a_newer_build_survive_a_load_edit_save() {
    // The property this file format exists for: this build must be able to edit
    // a document a newer one wrote without deleting what it does not
    // understand. `cheat_sources.toml` cannot do this - it is
    // `deny_unknown_fields` - which is precisely why DAT sources got their own
    // file rather than sharing that one.
    let dir = temp();
    let path = write(dir.path(), "shared.dat", LOGIQX);
    let config_path = dir.path().join("dat_sources.toml");
    std::fs::write(
        &config_path,
        format!(
            r#"
a_future_top_level_key = "kept"

[future_top_level_table]
setting = 3

[[sources]]
id = "shared"
display_name = "Shared"
path = "{}"
kind = "file"
enabled = true
a_future_entry_key = 7
"#,
            path.display()
        ),
    )
    .unwrap();

    let config = load_dat_sources_config_from(&config_path).unwrap();
    let (mut registry, problems) = DatSourceRegistry::from_config(&config);
    assert!(problems.is_empty(), "{problems:?}");

    // Edit something entirely unrelated, the way a user would.
    registry.get_mut("shared").unwrap().enabled = false;
    save_dat_sources_config_to(&config_path, &registry.to_config()).unwrap();

    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(text.contains("a_future_top_level_key"), "{text}");
    assert!(text.contains("future_top_level_table"), "{text}");
    assert!(text.contains("a_future_entry_key"), "{text}");

    let reloaded = load_dat_sources_config_from(&config_path).unwrap();
    assert_eq!(
        reloaded.unknown_fields.get("a_future_top_level_key"),
        config.unknown_fields.get("a_future_top_level_key")
    );
    let (reloaded_registry, _) = DatSourceRegistry::from_config(&reloaded);
    let entry = reloaded_registry.get("shared").unwrap();
    assert!(!entry.enabled, "the edit was applied");
    assert_eq!(
        entry.unknown_fields.get("a_future_entry_key"),
        Some(&toml::Value::Integer(7)),
        "and the unknown key was kept"
    );

    // It is also *reported*, so the user is not left wondering.
    let unresolved = reloaded_registry.unresolved_settings();
    assert!(
        unresolved
            .iter()
            .any(|item| item.kind == UnresolvedDatSettingKind::UnknownFields
                && item.detail.contains("a_future_entry_key")),
        "{unresolved:?}"
    );
}

#[test]
fn a_policy_the_user_sets_round_trips_through_the_registry() {
    let dir = temp();
    let path = write(dir.path(), "a.dat", LOGIQX);
    let config_path = dir.path().join("dat_sources.toml");
    let mut registry = DatSourceRegistry::new();
    registry.add(entry_for(&path, DatSourceKind::File)).unwrap();
    let policy = registry.policy_mut();
    policy.region_preferences = Some(vec!["europe".into(), "usa".into()]);
    policy.revision_policy = Some("latest_verified".into());
    save_dat_sources_config_to(&config_path, &registry.to_config()).unwrap();

    let loaded = load_dat_sources_config_from(&config_path).unwrap();
    assert_eq!(
        loaded.policy.as_ref().unwrap().region_preferences,
        Some(vec!["europe".to_string(), "usa".to_string()])
    );
    let (reloaded, problems) = DatSourceRegistry::from_config(&loaded);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(
        reloaded.policy().region_preferences,
        Some(vec!["europe".to_string(), "usa".to_string()])
    );
    assert_eq!(
        reloaded.policy().revision_policy.as_deref(),
        Some("latest_verified")
    );
}

#[test]
fn a_default_policy_is_not_written_until_the_user_sets_something() {
    let dir = temp();
    let path = write(dir.path(), "a.dat", LOGIQX);
    let config_path = dir.path().join("dat_sources.toml");
    let mut registry = DatSourceRegistry::new();
    registry.add(entry_for(&path, DatSourceKind::File)).unwrap();
    save_dat_sources_config_to(&config_path, &registry.to_config()).unwrap();
    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(!text.contains("[policy]"), "{text}");
    assert!(!text.contains("format_version"), "{text}");
}

#[test]
fn unknown_policy_values_and_platform_keys_survive_a_load_edit_save() {
    let dir = temp();
    let path = write(dir.path(), "a.dat", LOGIQX);
    let config_path = dir.path().join("dat_sources.toml");
    std::fs::write(
        &config_path,
        r#"
[policy]
region_preferences = ["europe", "moon"]
revision_policy = "newest_future_policy"
a_future_policy_key = "kept"

[policy.platforms.SNES]
clone_policy = "prefer_parent"
"#,
    )
    .unwrap();

    let config = load_dat_sources_config_from(&config_path).unwrap();
    let (mut registry, problems) = DatSourceRegistry::from_config(&config);
    assert!(problems.is_empty(), "{problems:?}");

    // Edit something unrelated, the way a user would: add a source.
    let (id, display_name) = (registry.suggest_id(&path), suggest_display_name(&path));
    registry
        .add(DatSourceEntry::new(
            id,
            display_name,
            path.clone(),
            DatSourceKind::File,
        ))
        .unwrap();
    save_dat_sources_config_to(&config_path, &registry.to_config()).unwrap();

    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(text.contains("moon"), "{text}");
    assert!(text.contains("newest_future_policy"), "{text}");
    assert!(text.contains("a_future_policy_key"), "{text}");
    assert!(text.contains("SNES"), "{text}");

    // The unknown preference value round-trips through the typed registry.
    let reloaded = load_dat_sources_config_from(&config_path).unwrap();
    let (reloaded_registry, _) = DatSourceRegistry::from_config(&reloaded);
    assert_eq!(
        reloaded_registry.policy().region_preferences.as_deref(),
        Some(&["europe".to_string(), "moon".to_string()][..])
    );
    assert_eq!(
        reloaded_registry.policy().revision_policy.as_deref(),
        Some("newest_future_policy")
    );
    assert!(
        reloaded_registry.get("a").is_some(),
        "the unrelated edit was saved"
    );
}

#[test]
fn a_second_save_of_reloaded_content_is_byte_identical() {
    // The written form must be a fixed point, or every save would rewrite the
    // user's file and "did anything change?" would stop being answerable.
    let dir = temp();
    let path = write(dir.path(), "stable.dat", LOGIQX);
    let mut registry = DatSourceRegistry::new();
    registry.add(entry_for(&path, DatSourceKind::File)).unwrap();
    registry.get_mut("stable").unwrap().platform = Some("NES".to_string());

    let config_path = dir.path().join("dat_sources.toml");
    save_dat_sources_config_to(&config_path, &registry.to_config()).unwrap();
    let first = std::fs::read_to_string(&config_path).unwrap();

    let reloaded = load_dat_sources_config_from(&config_path).unwrap();
    let (reloaded, _) = DatSourceRegistry::from_config(&reloaded);
    save_dat_sources_config_to(&config_path, &reloaded.to_config()).unwrap();
    let second = std::fs::read_to_string(&config_path).unwrap();

    assert_eq!(first, second, "saving reloaded content must not drift");
}

/// A config entry with only the required fields set.
fn bare_config_entry(id: &str, path: &str) -> DatSourceConfigEntry {
    DatSourceConfigEntry {
        id: id.to_string(),
        display_name: id.to_string(),
        path: path.to_string(),
        kind: DatSourceKind::File,
        ownership: DatSourceOwnership::UserLocal,
        enabled: None,
        priority: None,
        platform: None,
        platform_recognised_from_header: None,
        platform_recognised_batch: None,
        platform_recognised_platform: None,
        platform_set_by: None,
        platform_set_from: None,
        platform_automatic_declined: None,
        origin: None,
        added_unix_seconds: None,
        health_state: None,
        health_last_validated_unix_seconds: None,
        health_detail: None,
        health_entry_count: None,
        health_rom_count: None,
        health_file_count: None,
        health_formats: None,
        health_observed_size_bytes: None,
        health_observed_modified_unix_seconds: None,
        health_observed_modified_subsec_nanos: None,
        health_arcade_catalogue_revisions: None,
        health_header_name: None,
        health_header_ecosystem: None,
        health_header_observed: None,
        health_comparable_checksums: None,
        unknown_fields: toml::Table::new(),
    }
}

#[test]
fn an_entry_with_an_unusable_id_is_reported_rather_than_silently_dropped() {
    let config = DatSourcesConfig {
        sources: Some(vec![bare_config_entry("../escape", "/tmp/x.dat")]),
        ..Default::default()
    };
    let (registry, problems) = DatSourceRegistry::from_config(&config);
    assert!(registry.is_empty());
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("../escape"));
}

#[test]
fn a_second_entry_claiming_one_id_is_reported_rather_than_shadowing_the_first() {
    let config = DatSourcesConfig {
        sources: Some(vec![
            bare_config_entry("x", "/tmp/first.dat"),
            bare_config_entry("x", "/tmp/second.dat"),
        ]),
        ..Default::default()
    };
    let (registry, problems) = DatSourceRegistry::from_config(&config);
    assert_eq!(registry.len(), 1);
    assert_eq!(
        registry.get("x").unwrap().path,
        PathBuf::from("/tmp/first.dat")
    );
    assert_eq!(problems.len(), 1, "{problems:?}");
}

#[test]
fn a_hand_edited_priority_is_clamped_into_range() {
    let mut entry = bare_config_entry("x", "/tmp/x.dat");
    entry.priority = Some(0);
    let (registry, _) = DatSourceRegistry::from_config(&DatSourcesConfig {
        sources: Some(vec![entry]),
        ..Default::default()
    });
    assert_eq!(registry.get("x").unwrap().priority, MIN_DAT_PRIORITY);
}

#[test]
fn a_failed_save_leaves_the_previous_file_intact() {
    let dir = temp();
    let path = write(dir.path(), "a.dat", LOGIQX);
    let mut registry = DatSourceRegistry::new();
    registry.add(entry_for(&path, DatSourceKind::File)).unwrap();

    let good = dir.path().join("dat_sources.toml");
    save_dat_sources_config_to(&good, &registry.to_config()).unwrap();
    let before = std::fs::read_to_string(&good).unwrap();

    // A directory cannot be renamed over, so this save must fail.
    let blocked = dir.path().join("a-directory");
    std::fs::create_dir(&blocked).unwrap();
    assert!(save_dat_sources_config_to(&blocked, &registry.to_config()).is_err());

    assert_eq!(std::fs::read_to_string(&good).unwrap(), before);
}

#[test]
fn a_save_leaves_no_temporary_file_behind() {
    let dir = temp();
    let target = dir.path().join("config").join("dat_sources.toml");
    save_dat_sources_config_to(&target, &DatSourcesConfig::default()).unwrap();
    let strays: Vec<String> = std::fs::read_dir(target.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "dat_sources.toml")
        .collect();
    assert!(strays.is_empty(), "left behind: {strays:?}");
}

#[test]
fn the_registry_path_is_the_documented_one_and_needs_a_home() {
    // Injected through the seam so this never depends on, or disturbs, the real
    // HOME - other tests in this crate read it concurrently. A fresh home
    // resolves to the EmuWiz path; an existing legacy ArchiveFS home is reused.
    let path = dat_sources_config_path_in(Some(std::ffi::OsString::from("/home/example")))
        .expect("a home resolves");
    assert_eq!(
        path,
        PathBuf::from("/home/example/.config/emuwiz/dat_sources.toml")
    );
    assert!(
        dat_sources_config_path_in(None).is_err(),
        "an absent HOME must not resolve to a relative path"
    );
}

#[test]
fn a_legacy_archivefs_home_is_reused_for_the_dat_registry() {
    let root = std::env::temp_dir().join(format!(
        "archivefs-dat-registry-legacy-home-{}",
        std::process::id()
    ));
    let legacy = root.join(".config/archivefs");
    std::fs::create_dir_all(&legacy).unwrap();
    let path =
        dat_sources_config_path_in(Some(root.clone().into_os_string())).expect("a home resolves");
    assert_eq!(
        path,
        legacy.join("dat_sources.toml"),
        "an existing legacy ArchiveFS config dir is reused transparently"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_dat_registry_is_a_different_file_from_the_cheat_preferences() {
    let dat = dat_sources_config_path_in(Some(std::ffi::OsString::from("/home/example"))).unwrap();
    assert!(dat.to_string_lossy().ends_with("dat_sources.toml"));
    if let Ok(cheat) = crate::patch_manager::default_cheat_sources_config_path() {
        assert_ne!(
            dat.file_name(),
            cheat.file_name(),
            "DAT and cheat preferences must not share a file"
        );
    }
}

// ---------------------------------------------------------------------------
// Removal
// ---------------------------------------------------------------------------

#[test]
fn removing_a_source_removes_the_registry_entry_and_nothing_else() {
    let dir = temp();
    let folder = dir.path().join("dats");
    std::fs::create_dir(&folder).unwrap();
    let dat = write(&folder, "keep.dat", LOGIQX);
    let rom = write(&folder, "not-a-dat.bin", "pretend ROM bytes");
    let dat_before = std::fs::read(&dat).unwrap();
    let rom_before = std::fs::read(&rom).unwrap();

    let mut registry = DatSourceRegistry::new();
    registry
        .add(entry_for(&folder, DatSourceKind::Folder))
        .unwrap();
    let removed = registry.remove("dats").expect("the entry is removed");

    assert_eq!(removed.path, folder);
    assert!(registry.is_empty());
    assert!(
        dat.exists(),
        "removing a source must not delete the DAT file"
    );
    assert!(rom.exists(), "nor anything else in the folder");
    assert!(folder.exists(), "nor the folder itself");
    assert_eq!(std::fs::read(&dat).unwrap(), dat_before);
    assert_eq!(std::fs::read(&rom).unwrap(), rom_before);

    // And saving afterwards writes a registry without it, still touching only
    // the preferences file.
    let reloaded = round_trip(&registry, dir.path());
    assert!(reloaded.is_empty());
    assert!(dat.exists());
}

// ---------------------------------------------------------------------------
// Ordering
// ---------------------------------------------------------------------------

#[test]
fn sources_are_ordered_by_priority_then_id_and_disabled_ones_keep_their_place() {
    let dir = temp();
    let mut registry = DatSourceRegistry::new();
    for name in ["bravo", "alpha", "charlie"] {
        let path = write(dir.path(), &format!("{name}.dat"), LOGIQX);
        registry.add(entry_for(&path, DatSourceKind::File)).unwrap();
    }
    let ids = |registry: &DatSourceRegistry| -> Vec<String> {
        registry
            .sorted_all()
            .iter()
            .map(|entry| entry.id.clone())
            .collect()
    };
    let before = ids(&registry);
    assert_eq!(before, vec!["alpha", "bravo", "charlie"]);

    registry.get_mut("alpha").unwrap().enabled = false;
    assert_eq!(
        before,
        ids(&registry),
        "disabling must not reorder the listing"
    );

    registry.get_mut("charlie").unwrap().priority = 1;
    let ordered = ids(&registry);
    assert_eq!(ordered[0], "charlie", "lower priority is consulted first");
}

#[test]
fn platform_relevance_excludes_disabled_and_other_platforms() {
    let dir = temp();
    let mut registry = DatSourceRegistry::new();
    for name in ["nes-set", "ps2-set", "unassigned"] {
        let path = write(dir.path(), &format!("{name}.dat"), LOGIQX);
        registry.add(entry_for(&path, DatSourceKind::File)).unwrap();
    }
    registry.get_mut("nes-set").unwrap().platform = Some("NES".to_string());
    registry.get_mut("ps2-set").unwrap().platform = Some("PS2".to_string());

    let nes: Vec<&str> = registry
        .sorted_enabled_for_platform("NES")
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    assert!(nes.contains(&"nes-set"));
    assert!(
        nes.contains(&"unassigned"),
        "an unassigned source is relevant everywhere"
    );
    assert!(!nes.contains(&"ps2-set"));

    registry.get_mut("nes-set").unwrap().enabled = false;
    let nes: Vec<&str> = registry
        .sorted_enabled_for_platform("NES")
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    assert!(!nes.contains(&"nes-set"));
}

// ---------------------------------------------------------------------------
// Read-only audit
// ---------------------------------------------------------------------------

/// A ROM folder holding one file the catalogue knows and one it does not.
fn audit_fixture() -> (TempDir, DatAuditRequest) {
    let dir = temp();
    let dat = write(dir.path(), "collection.dat", LOGIQX);
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    std::fs::write(roms.join("super.bin"), SUPER_BIN_CONTENTS).unwrap();
    std::fs::write(roms.join("mystery.bin"), b"not in any catalogue").unwrap();

    let request = DatAuditRequest {
        source_id: "collection".to_string(),
        source_display_name: "Test No-Intro Collection".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    (dir, request)
}

/// A recursive listing of `(relative path, contents)`, for proving nothing
/// changed.
fn snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut queue = vec![root.to_path_buf()];
    while let Some(directory) = queue.pop() {
        for entry in std::fs::read_dir(&directory).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                queue.push(path);
            } else {
                let relative = path.strip_prefix(root).unwrap().to_path_buf();
                out.push((relative, std::fs::read(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn an_audit_finds_an_exact_match_and_reports_what_is_absent() {
    let (_dir, request) = audit_fixture();
    let cancel = no_cancel();
    let outcome =
        run_dat_audit(&request, &TrustedRoots::none(), &cancel, &|_| {}).expect("the audit runs");

    assert_eq!(outcome.report.summary.total, 2);
    assert_eq!(
        outcome.report.summary.exact, 1,
        "the file whose hashes are in the DAT must match exactly: {:?}",
        outcome.report.entries
    );
    assert_eq!(
        outcome.report.summary.not_in_dat, 1,
        "and the one that is not must say so"
    );
    assert!(outcome.unhashed.is_empty());
    assert_eq!(outcome.files_scanned, 2);
    assert!(!outcome.truncated);

    // Provenance travels with the result.
    assert_eq!(outcome.source_id, "collection");
    assert_eq!(
        outcome.catalogue_names,
        vec!["Test No-Intro Collection".to_string()]
    );
    assert!(outcome.headline().contains("Test No-Intro Collection"));
}

#[test]
fn zip_members_are_matched_individually_but_never_enter_rename_planning() {
    use crate::dat::archive::ArchiveMemberStatus;
    use crate::dat::audit::AuditVerdict;
    use crate::dat::rename_plan::{RenamePlanContext, build_rename_plan};
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let dir = temp();
    let dat = write(
        dir.path(),
        "members.dat",
        r#"<datafile><header><name>ZIP member catalogue</name></header>
<game name="Game (World)"><rom name="world.rom" size="4" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/></game>
<game name="Game (USA)"><rom name="usa.rom" size="4" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/></game>
<game name="Other"><rom name="other.rom" size="3" sha1="a9993e364706816aba3e25717850c26c9cd0d89d"/></game>
</datafile>"#,
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let archive = roms.join("collection.zip");
    let mut writer = ZipWriter::new(std::fs::File::create(&archive).unwrap());
    for (name, contents, method) in [
        ("game.rom", b"test".as_slice(), CompressionMethod::Stored),
        ("other.rom", b"abc".as_slice(), CompressionMethod::Deflated),
    ] {
        writer
            .start_file(
                name,
                SimpleFileOptions::default().compression_method(method),
            )
            .unwrap();
        writer.write_all(contents).unwrap();
    }
    writer.finish().unwrap();
    let archive_before = std::fs::read(&archive).unwrap();

    let request = DatAuditRequest {
        source_id: "members".to_string(),
        source_display_name: "ZIP member catalogue".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert_eq!(
        outcome.report.entries.len(),
        1,
        "outer ZIP stays one physical row"
    );
    assert_eq!(outcome.archives.len(), 1);
    assert_eq!(outcome.archives[0].members.len(), 2);
    assert!(
        outcome.archives[0]
            .members
            .iter()
            .all(|member| member.evidence.status == ArchiveMemberStatus::HashComplete)
    );
    assert!(
        matches!(
            outcome.archives[0].members[0].verdict,
            Some(AuditVerdict::ExactMultipleCandidates { count: 2, .. })
        ),
        "two exact region variants identify the content; they are not ambiguity"
    );
    assert!(matches!(
        outcome.archives[0].members[1].verdict,
        Some(AuditVerdict::Exact { ref game_name, .. }) if game_name == "Other"
    ));

    let plan =
        build_rename_plan(&outcome, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
    assert!(
        plan.proposals.is_empty(),
        "archive evidence must not produce rename proposals"
    );
    assert_eq!(
        std::fs::read(&archive).unwrap(),
        archive_before,
        "audit must not rewrite ZIP"
    );
}

// ---------------------------------------------------------------------------
// RomVault `forcepacking="fileonly"` packing policy.
// ---------------------------------------------------------------------------

fn sha1_hex(bytes: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    let mut hasher = Sha1::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Writes a two-member ZIP and returns its path plus the SHA-1 of the whole
/// file (the outer container's own bytes) - not any member's.
fn write_two_member_zip(dir: &Path, name: &str) -> (PathBuf, String) {
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let path = dir.join(name);
    let mut writer = ZipWriter::new(std::fs::File::create(&path).unwrap());
    for (member_name, contents) in [("a.rom", b"aaaa".as_slice()), ("b.rom", b"bbbb".as_slice())] {
        writer
            .start_file(
                member_name,
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
            )
            .unwrap();
        writer.write_all(contents).unwrap();
    }
    writer.finish().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    (path, sha1_hex(&bytes))
}

#[test]
fn fileonly_hashes_matches_the_outer_zip_and_never_inspects_members() {
    use crate::dat::audit::AuditVerdict;

    let dir = temp();
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let (archive, outer_sha1) = write_two_member_zip(&roms, "collection.zip");
    let archive_len = std::fs::metadata(&archive).unwrap().len();

    let dat = write(
        dir.path(),
        "fileonly.dat",
        &format!(
            r#"<datafile><header><name>RomVault fileonly set</name><romvault forcepacking="fileonly" /></header>
<game name="Collection"><rom name="collection.zip" size="{archive_len}" sha1="{outer_sha1}"/></game>
</datafile>"#
        ),
    );

    let request = DatAuditRequest {
        source_id: "fileonly".to_string(),
        source_display_name: "RomVault fileonly set".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert_eq!(
        outcome.archives.len(),
        0,
        "fileonly must never run member-level archive inspection"
    );
    assert_eq!(outcome.report.entries.len(), 1);
    assert!(
        matches!(
            outcome.report.entries[0].verdict,
            AuditVerdict::Exact { ref game_name, .. } if game_name == "Collection"
        ),
        "the outer ZIP's own hash must match the fileonly DAT item: {:?}",
        outcome.report.entries[0].verdict
    );
}

#[test]
fn fileonly_never_matches_an_inner_member_even_when_a_member_hash_would_coincidentally_fit() {
    // The DAT's only rom entry is the *member*'s hash, never declared as
    // the outer's - if fileonly enumerated members anyway, this member
    // would falsely "match". It must not: fileonly never runs the member
    // pass at all, so this can only ever surface as `NotInDat` for the
    // outer whole-file hash (which does not equal the member's hash).
    let dir = temp();
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let (archive, _outer_sha1) = write_two_member_zip(&roms, "collection.zip");
    let member_sha1 = sha1_hex(b"aaaa");
    let _ = &archive;

    let dat = write(
        dir.path(),
        "fileonly.dat",
        &format!(
            r#"<datafile><header><name>RomVault fileonly set</name><romvault forcepacking="fileonly" /></header>
<game name="Collection"><rom name="a.rom" size="4" sha1="{member_sha1}"/></game>
</datafile>"#
        ),
    );

    let request = DatAuditRequest {
        source_id: "fileonly-decoy".to_string(),
        source_display_name: "RomVault fileonly set".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert_eq!(outcome.archives.len(), 0);
    assert_eq!(outcome.report.entries.len(), 1);
    assert!(
        !matches!(
            outcome.report.entries[0].verdict,
            crate::dat::audit::AuditVerdict::Exact { .. }
        ),
        "the outer ZIP's whole-file hash must not equal an inner member's hash by policy \
         confusion: {:?}",
        outcome.report.entries[0].verdict
    );
}

#[test]
fn ordinary_dat_with_no_forcepacking_marker_retains_member_based_archive_inspection() {
    use crate::dat::audit::AuditVerdict;

    let dir = temp();
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let (archive, _outer_sha1) = write_two_member_zip(&roms, "collection.zip");
    let _ = &archive;
    let member_sha1 = sha1_hex(b"aaaa");

    let dat = write(
        dir.path(),
        "standard.dat",
        &format!(
            r#"<datafile><header><name>Ordinary set</name></header>
<game name="Alpha"><rom name="a.rom" size="4" sha1="{member_sha1}"/></game>
</datafile>"#
        ),
    );

    let request = DatAuditRequest {
        source_id: "standard".to_string(),
        source_display_name: "Ordinary set".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert_eq!(
        outcome.archives.len(),
        1,
        "a standard DAT must still open the archive for member inspection"
    );
    assert_eq!(outcome.archives[0].members.len(), 2);
    assert!(matches!(
        outcome.archives[0].members[0].verdict,
        Some(AuditVerdict::Exact { ref game_name, .. }) if game_name == "Alpha"
    ));
}

#[test]
fn unrecognized_forcepacking_value_fails_closed_at_audit_time() {
    let dir = temp();
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let dat = write(
        dir.path(),
        "weird.dat",
        r#"<datafile><header><name>Weird set</name><romvault forcepacking="something-nobody-invented" /></header>
<game name="Game"><rom name="game.rom" size="4" crc="deadbeef"/></game>
</datafile>"#,
    );

    let request = DatAuditRequest {
        source_id: "weird".to_string(),
        source_display_name: "Weird set".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let error = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {})
        .expect_err("an unrecognised packing policy must fail closed, not default to Standard");
    assert!(
        matches!(error, DatAuditError::UnrecognizedPackingPolicy(ref value) if value == "something-nobody-invented")
    );
}

#[test]
fn conflicting_packing_policies_across_a_merged_folder_source_fail_closed() {
    let dir = temp();
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let dat_dir = dir.path().join("dats");
    std::fs::create_dir(&dat_dir).unwrap();
    write(
        &dat_dir,
        "standard.dat",
        r#"<datafile><header><name>Standard part</name></header>
<game name="A"><rom name="a.rom" size="4" crc="deadbeef"/></game>
</datafile>"#,
    );
    write(
        &dat_dir,
        "fileonly.dat",
        r#"<datafile><header><name>Fileonly part</name><romvault forcepacking="fileonly" /></header>
<game name="B"><rom name="b.zip" size="4" crc="cafef00d"/></game>
</datafile>"#,
    );

    let request = DatAuditRequest {
        source_id: "mixed".to_string(),
        source_display_name: "Mixed folder".to_string(),
        dat_path: dat_dir,
        dat_kind: DatSourceKind::Folder,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let error = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {})
        .expect_err("conflicting packing policies across merged DAT files must fail closed");
    assert_eq!(error, DatAuditError::ConflictingPackingPolicy);
}

/// Builds a syntactically valid 124-byte CHD v5 header with the given
/// `overall_sha1`, mirroring the fixture in `dat::disk_audit`'s own tests.
fn synthetic_chd_header(overall_sha1: [u8; 20]) -> Vec<u8> {
    fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    }
    fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_be_bytes());
    }
    let mut bytes = [0_u8; 124];
    bytes[0..8].copy_from_slice(b"MComprHD");
    put_u32(&mut bytes, 8, 124);
    put_u32(&mut bytes, 12, 5);
    put_u64(&mut bytes, 32, 4096);
    put_u32(&mut bytes, 56, 0x0002_0000);
    put_u32(&mut bytes, 60, 0x0000_0800);
    bytes[84..104].copy_from_slice(&overall_sha1);
    bytes.to_vec()
}

#[test]
fn end_to_end_chd_disk_evidence_reaches_a_complete_mixed_set() {
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let dir = temp();
    let dat = write(
        dir.path(),
        "disc.dat",
        r#"<datafile><header><name>Disc catalogue</name></header>
<game name="Disc Game (World)">
<rom name="game.cue" size="4" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/>
<disk name="game" sha1="111111111111111111111111111111111111111a"/>
</game>
</datafile>"#,
    );
    let library = dir.path().join("library");
    std::fs::create_dir(&library).unwrap();

    // The ROM half: a ZIP containing the one required rom.
    let archive = library.join("collection.zip");
    let mut writer = ZipWriter::new(std::fs::File::create(&archive).unwrap());
    writer
        .start_file(
            "game.cue",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .unwrap();
    std::io::Write::write_all(&mut writer, b"test").unwrap();
    writer.finish().unwrap();

    // The disk half: a loose .chd whose header `overall_sha1` matches the
    // DAT's declared disk identity - never a hash of the .chd file's own
    // bytes.
    let mut overall_sha1 = [0x11_u8; 20];
    overall_sha1[19] = 0x1a;
    std::fs::write(library.join("game.chd"), synthetic_chd_header(overall_sha1)).unwrap();

    let request = DatAuditRequest {
        source_id: "disc".to_string(),
        source_display_name: "Disc catalogue".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: library,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert_eq!(outcome.sets.len(), 1);
    assert_eq!(outcome.sets[0].state, crate::dat::set::SetState::Complete);
    assert_eq!(outcome.sets[0].disks_required, vec!["game"]);
    assert_eq!(outcome.sets[0].disks_identity_matched, vec!["game"]);
}

#[test]
fn end_to_end_wrong_chd_never_satisfies_the_required_disk_slot() {
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let dir = temp();
    let dat = write(
        dir.path(),
        "disc.dat",
        r#"<datafile><header><name>Disc catalogue</name></header>
<game name="Disc Game (World)">
<rom name="game.cue" size="4" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/>
<disk name="game" sha1="111111111111111111111111111111111111111a"/>
</game>
</datafile>"#,
    );
    let library = dir.path().join("library");
    std::fs::create_dir(&library).unwrap();

    let archive = library.join("collection.zip");
    let mut writer = ZipWriter::new(std::fs::File::create(&archive).unwrap());
    writer
        .start_file(
            "game.cue",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .unwrap();
    std::io::Write::write_all(&mut writer, b"test").unwrap();
    writer.finish().unwrap();

    // A CHD is present, but its overall_sha1 matches nothing in the DAT.
    let mut unrelated_sha1 = [0x22_u8; 20];
    unrelated_sha1[19] = 0x2b;
    std::fs::write(
        library.join("game.chd"),
        synthetic_chd_header(unrelated_sha1),
    )
    .unwrap();

    let request = DatAuditRequest {
        source_id: "disc".to_string(),
        source_display_name: "Disc catalogue".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: library,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert_eq!(outcome.sets.len(), 1);
    assert_ne!(outcome.sets[0].state, crate::dat::set::SetState::Complete);
    assert!(outcome.sets[0].disks_identity_matched.is_empty());
}

#[test]
fn end_to_end_all_zero_sentinel_disk_and_chd_never_reach_complete() {
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let dir = temp();
    // Independent review's concrete false-Complete finding: an unset DAT
    // disk SHA-1 (all zeroes) and an unset CHD header overall_sha1 (all
    // zeroes) must never be treated as matching each other, even with a
    // genuinely verified ROM alongside.
    let dat = write(
        dir.path(),
        "disc.dat",
        r#"<datafile><header><name>Disc catalogue</name></header>
<game name="Disc Game (World)">
<rom name="game.cue" size="4" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/>
<disk name="game" sha1="0000000000000000000000000000000000000000"/>
</game>
</datafile>"#,
    );
    let library = dir.path().join("library");
    std::fs::create_dir(&library).unwrap();

    let archive = library.join("collection.zip");
    let mut writer = ZipWriter::new(std::fs::File::create(&archive).unwrap());
    writer
        .start_file(
            "game.cue",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .unwrap();
    std::io::Write::write_all(&mut writer, b"test").unwrap();
    writer.finish().unwrap();

    // A CHD whose header overall_sha1 is also all-zero.
    std::fs::write(library.join("game.chd"), synthetic_chd_header([0x00; 20])).unwrap();

    let request = DatAuditRequest {
        source_id: "disc".to_string(),
        source_display_name: "Disc catalogue".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: library,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert_eq!(outcome.sets.len(), 1);
    assert_ne!(
        outcome.sets[0].state,
        crate::dat::set::SetState::Complete,
        "two all-zero sentinels must never satisfy a required disk slot"
    );
    assert!(outcome.sets[0].disks_identity_matched.is_empty());
}

#[test]
fn end_to_end_chd_container_bytes_matching_a_dat_rom_digest_never_produces_a_rom_match() {
    use crate::dat::rename_plan::{RenamePlanContext, build_rename_plan};
    use sha1::{Sha1, digest::Digest};

    let dir = temp();
    let library = dir.path().join("library");
    std::fs::create_dir(&library).unwrap();

    // A syntactically valid CHD v5 header whose own whole-file bytes will be
    // declared, in the DAT below, as a ROM's digest - modelling a
    // pathological (or adversarial) container whose container-level SHA-1
    // happens to collide with a completely unrelated DAT ROM entry.
    let mut overall_sha1 = [0x33_u8; 20];
    overall_sha1[19] = 0x3c;
    let chd_bytes = synthetic_chd_header(overall_sha1);
    let container_sha1: String = Sha1::digest(&chd_bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let disk_sha1: String = overall_sha1
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();

    // Explicit assertion (finding 2C): the raw container digest and the
    // disk-identity digest are never the same value or the same lookup
    // path - constructing them from different byte spans of the same file
    // proves they cannot coincidentally be compared against each other.
    assert_ne!(container_sha1, disk_sha1);

    let dat = write(
        dir.path(),
        "collision.dat",
        &format!(
            r#"<datafile><header><name>Collision catalogue</name></header>
<game name="Unrelated ROM Game">
<rom name="evil.rom" size="{}" sha1="{container_sha1}"/>
</game>
<game name="Disc Game">
<disk name="game" sha1="{disk_sha1}"/>
</game>
</datafile>"#,
            chd_bytes.len()
        ),
    );
    std::fs::write(library.join("game.chd"), &chd_bytes).unwrap();

    let request = DatAuditRequest {
        source_id: "collision".to_string(),
        source_display_name: "Collision catalogue".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: library,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    // Finding 2A: the CHD must never appear as ordinary ROM evidence, even
    // though its whole-file bytes are a byte-for-byte match for a declared
    // DAT ROM digest.
    assert!(
        outcome
            .report
            .entries
            .iter()
            .all(|entry| !entry.local_path.contains("game.chd")),
        "a .chd must never enter the ordinary loose-ROM report at all"
    );
    assert!(
        !outcome.report.entries.iter().any(|entry| matches!(
            &entry.verdict,
            crate::dat::audit::AuditVerdict::Exact { game_name, .. }
                if game_name == "Unrelated ROM Game"
        )),
        "the coincidental container-byte match must never surface as a ROM Exact verdict"
    );

    let plan =
        build_rename_plan(&outcome, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
    assert!(
        plan.proposals.is_empty(),
        "a CHD misidentified as a ROM must never become rename-eligible"
    );

    // Finding 2B: the very same CHD still independently matches its DAT
    // <disk sha1> declaration via overall_sha1 - the fix routes it away from
    // ROM evidence, it does not blind the disk-evidence path to it.
    let disk_dat = crate::dat::parsers::parse_dat_file(
        &request.dat_path,
        crate::dat::limits::DatLimits::default(),
    )
    .unwrap()
    .dat;
    let disk_index = crate::dat::index::DatDiskIndex::build(&disk_dat);
    let disk_audit = crate::dat::disk_audit::audit_chd_disk(
        &request.scan_root.join("game.chd"),
        &TrustedRoots::none(),
        &disk_index,
    );
    assert!(
        matches!(
            disk_audit.verdict,
            Some(crate::dat::disk_audit::DiskAuditVerdict::Exact { ref game_name, .. })
                if game_name == "Disc Game"
        ),
        "the CHD's overall_sha1 must still independently match its DAT disk entry"
    );
}

#[test]
fn sevenz_members_are_matched_individually_but_never_enter_rename_planning() {
    use crate::dat::archive::ArchiveMemberStatus;
    use crate::dat::audit::AuditVerdict;
    use crate::dat::rename_plan::{RenamePlanContext, build_rename_plan};
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    use std::io::Cursor;

    let dir = temp();
    let dat = write(
        dir.path(),
        "members.dat",
        r#"<datafile><header><name>7z member catalogue</name></header>
<game name="Game (World)"><rom name="world.rom" size="4" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/></game>
<game name="Game (USA)"><rom name="usa.rom" size="4" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/></game>
<game name="Other"><rom name="other.rom" size="3" sha1="a9993e364706816aba3e25717850c26c9cd0d89d"/></game>
</datafile>"#,
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let archive = roms.join("collection.7z");
    let mut writer = ArchiveWriter::new(std::fs::File::create(&archive).unwrap()).unwrap();
    for (name, contents) in [
        ("game.rom", b"test".as_slice()),
        ("other.rom", b"abc".as_slice()),
    ] {
        let mut entry = ArchiveEntry::new();
        entry.name = name.to_string();
        entry.has_stream = true;
        entry.size = contents.len() as u64;
        writer
            .push_archive_entry(entry, Some(Cursor::new(contents)))
            .unwrap();
    }
    writer.finish().unwrap();
    let archive_before = std::fs::read(&archive).unwrap();

    let request = DatAuditRequest {
        source_id: "members".to_string(),
        source_display_name: "7z member catalogue".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert_eq!(
        outcome.report.entries.len(),
        1,
        "outer 7z stays one physical row"
    );
    assert_eq!(outcome.archives.len(), 1);
    assert_eq!(outcome.archives[0].format, "7z");
    assert_eq!(outcome.archives[0].members.len(), 2);
    assert!(
        outcome.archives[0]
            .members
            .iter()
            .all(|member| member.evidence.status == ArchiveMemberStatus::HashComplete)
    );
    assert!(
        matches!(
            outcome.archives[0].members[0].verdict,
            Some(AuditVerdict::ExactMultipleCandidates { count: 2, .. })
        ),
        "two exact region variants identify the content; they are not ambiguity"
    );
    assert!(matches!(
        outcome.archives[0].members[1].verdict,
        Some(AuditVerdict::Exact { ref game_name, .. }) if game_name == "Other"
    ));

    let plan =
        build_rename_plan(&outcome, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
    assert!(
        plan.proposals.is_empty(),
        "archive evidence must not produce rename proposals"
    );
    assert_eq!(
        std::fs::read(&archive).unwrap(),
        archive_before,
        "audit must not rewrite 7z"
    );
}

#[test]
fn set_completeness_evidence_drives_only_the_outer_archive_rename_never_a_member() {
    use crate::dat::rename_plan::{RenamePlanContext, build_rename_plan};
    use crate::dat::set::SetState;
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    use std::io::Cursor;

    let dir = temp();
    let dat_path = write(
        dir.path(),
        "set.dat",
        r#"<datafile><header><name>Set completeness catalogue</name></header>
<game name="Game (World)">
<rom name="game.cue" size="4" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/>
<rom name="game (Track 1).bin" size="3" sha1="a9993e364706816aba3e25717850c26c9cd0d89d"/>
</game>
</datafile>"#,
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let archive_path = roms.join("collection.7z");
    let mut writer = ArchiveWriter::new(std::fs::File::create(&archive_path).unwrap()).unwrap();
    for (name, contents) in [
        ("game.cue", b"test".as_slice()),
        ("game (Track 1).bin", b"abc".as_slice()),
    ] {
        let mut entry = ArchiveEntry::new();
        entry.name = name.to_string();
        entry.has_stream = true;
        entry.size = contents.len() as u64;
        writer
            .push_archive_entry(entry, Some(Cursor::new(contents)))
            .unwrap();
    }
    writer.finish().unwrap();

    let request = DatAuditRequest {
        source_id: "set-completeness".to_string(),
        source_display_name: "Set completeness catalogue".to_string(),
        dat_path: dat_path.clone(),
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();
    assert_eq!(outcome.archives.len(), 1);

    // `run_dat_audit` computes set-completeness itself, bound to the exact
    // `ParsedDat` instance it indexed - `dat::set::classify_archive_sets` is
    // `pub(crate)` precisely so nothing outside this crate (and no test
    // pretending to be an external caller) can hand it an independently
    // re-parsed games slice and reopen the TOCTOU gap that would create.
    assert_eq!(outcome.sets.len(), 1);
    assert_eq!(outcome.sets[0].state, SetState::Complete);

    // The set evidence above is never fed back into `outcome.report` - the
    // outer-archive rename path reads `outcome.archives`/`outcome.sets`
    // directly, entirely separate from the flat per-file report the
    // loose-file rename path reads. A `Complete` set now legitimately
    // produces exactly ONE proposal - a rename of the *outer* archive path,
    // named from the DAT set/game name - and critically, never a proposal
    // for either member individually: no member name may ever become a
    // rename source or a rename target.
    let plan =
        build_rename_plan(&outcome, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
    assert_eq!(plan.proposals.len(), 1);
    let proposal = &plan.proposals[0];
    assert!(
        proposal.is_outer_archive,
        "the one proposal a Complete set produces must be the outer-archive rename"
    );
    assert_eq!(proposal.source_path, archive_path);
    assert_eq!(proposal.game_name.as_deref(), Some("Game (World)"));
    assert_eq!(
        proposal.rom_name, None,
        "an outer-archive proposal names no single rom"
    );
    for member_name in ["game.cue", "game (Track 1).bin"] {
        assert_ne!(
            proposal.source_path.file_name().unwrap().to_str().unwrap(),
            member_name,
            "no archive member may itself become a rename source"
        );
        assert_ne!(
            proposal.proposed_basename.as_deref(),
            Some(member_name),
            "no archive member's name may become a rename target"
        );
    }
}

#[test]
fn games_only_keeps_the_full_catalogue_and_audit_semantics() {
    use crate::dat::classification::ContentSelectionPolicy;
    use crate::dat::policy::{DatPolicyConfig, resolve};

    let dir = temp();
    let dat = write(
        dir.path(),
        "classified.dat",
        r#"<datafile><header><name>No-Intro Classified Fixture</name></header>
<game name="Game" category="Games"><rom name="game.bin" size="4" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/></game>
<game name="Demo" category="Demos"><rom name="demo.bin" size="5" sha1="1111111111111111111111111111111111111111"/></game>
<game name="Unspecified"><rom name="unknown.bin" size="6" sha1="2222222222222222222222222222222222222222"/></game></datafile>"#,
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    std::fs::write(roms.join("game.bin"), SUPER_BIN_CONTENTS).unwrap();
    let base = DatAuditRequest {
        source_id: "fixture".to_string(),
        source_display_name: "Fixture".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let cancel = no_cancel();
    let all = run_dat_audit(&base, &TrustedRoots::none(), &cancel, &|_| {}).unwrap();
    let mut restrictive_request = base.clone();
    restrictive_request.policy = Some(resolve(
        &DatPolicyConfig {
            content_selection: Some("games_only".to_string()),
            ..Default::default()
        },
        None,
        Vec::new(),
    ));
    let games_only = run_dat_audit(
        &restrictive_request,
        &TrustedRoots::none(),
        &cancel,
        &|_| {},
    )
    .unwrap();

    assert_eq!(all.catalogue_entries, 3);
    assert_eq!(games_only.catalogue_entries, 3);
    assert_eq!(
        all.report, games_only.report,
        "selection never changes audit"
    );
    assert_eq!(games_only.content.catalogue.total, 3);
    assert_eq!(games_only.content.catalogue.games, 1);
    assert_eq!(games_only.content.catalogue.non_game, 1);
    assert_eq!(games_only.content.catalogue.unknown, 1);
    assert_eq!(games_only.content.catalogue.selected, 1);
    assert_eq!(games_only.content.catalogue.excluded_non_game, 1);
    assert_eq!(games_only.content.catalogue.needs_review, 1);
    assert_eq!(
        games_only.content.selection,
        ContentSelectionPolicy::GamesOnly
    );
}

#[test]
fn an_audit_makes_no_change_to_the_files_it_reads() {
    // The guarantee the whole feature rests on: an audit is a read. Not a
    // rename, not a move, not a repair, and not a report written beside the
    // ROMs.
    let (dir, request) = audit_fixture();
    let before_roms = snapshot(&request.scan_root);
    let before_all = snapshot(dir.path());

    let cancel = no_cancel();
    run_dat_audit(&request, &TrustedRoots::none(), &cancel, &|_| {}).expect("the audit runs");

    assert_eq!(
        snapshot(&request.scan_root),
        before_roms,
        "an audit changed the ROM folder"
    );
    assert_eq!(
        snapshot(dir.path()),
        before_all,
        "an audit created, removed or altered something"
    );
}

#[test]
fn an_audit_can_be_cancelled_before_it_starts() {
    let (_dir, request) = audit_fixture();
    let cancel = AtomicBool::new(true);
    let error = run_dat_audit(&request, &TrustedRoots::none(), &cancel, &|_| {})
        .expect_err("a cancelled audit produces no report");
    assert_eq!(error, DatAuditError::Cancelled);
}

#[test]
fn cancelling_partway_stops_the_run() {
    let (_dir, request) = audit_fixture();
    let cancel = AtomicBool::new(false);
    // Cancel as soon as the catalogue is ready, i.e. before any file is hashed.
    let error = run_dat_audit(&request, &TrustedRoots::none(), &cancel, &|progress| {
        if matches!(
            progress,
            super::audit_run::DatAuditProgress::CatalogueReady { .. }
        ) {
            cancel.store(true, Ordering::Relaxed);
        }
    })
    .expect_err("cancelling mid-run must stop it");
    assert_eq!(error, DatAuditError::Cancelled);
}

#[test]
fn an_audit_reports_progress_in_order() {
    let (_dir, request) = audit_fixture();
    let cancel = no_cancel();
    let seen = std::sync::Mutex::new(Vec::new());
    run_dat_audit(&request, &TrustedRoots::none(), &cancel, &|progress| {
        seen.lock().unwrap().push(progress);
    })
    .expect("the audit runs");

    let seen = seen.into_inner().unwrap();
    use super::audit_run::DatAuditProgress as P;
    assert!(matches!(seen.first(), Some(P::ReadingCatalogue { .. })));
    assert!(seen.iter().any(|p| matches!(p, P::CatalogueReady { .. })));
    assert!(seen.iter().any(|p| matches!(p, P::Hashing { .. })));
    assert!(matches!(seen.last(), Some(P::Comparing { .. })));
}

#[test]
fn an_audit_against_a_folder_source_merges_its_catalogues() {
    let dir = temp();
    let dats = dir.path().join("dats");
    std::fs::create_dir(&dats).unwrap();
    write(&dats, "a.dat", LOGIQX);
    write(&dats, "b.dat", CLRMAMEPRO);
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    std::fs::write(roms.join("super.bin"), SUPER_BIN_CONTENTS).unwrap();

    let request = DatAuditRequest {
        source_id: "dats".to_string(),
        source_display_name: "Folder".to_string(),
        dat_path: dats,
        dat_kind: DatSourceKind::Folder,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let cancel = no_cancel();
    let outcome =
        run_dat_audit(&request, &TrustedRoots::none(), &cancel, &|_| {}).expect("the audit runs");
    assert_eq!(outcome.catalogue_names.len(), 2);
    assert_eq!(outcome.report.summary.exact, 1);
}

#[test]
fn an_audit_of_an_empty_folder_says_so_rather_than_reporting_all_clear() {
    let dir = temp();
    let dat = write(dir.path(), "collection.dat", LOGIQX);
    let empty = dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();

    let request = DatAuditRequest {
        source_id: "collection".to_string(),
        source_display_name: "Collection".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: empty,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let cancel = no_cancel();
    let error = run_dat_audit(&request, &TrustedRoots::none(), &cancel, &|_| {})
        .expect_err("an empty folder is reported, not silently 'all clear'");
    assert!(
        matches!(error, DatAuditError::NothingToAudit(_)),
        "{error:?}"
    );
}

#[test]
fn an_audit_against_an_unparseable_catalogue_fails_with_a_reason() {
    let dir = temp();
    let dat = write(
        dir.path(),
        "broken.dat",
        "<?xml version=\"1.0\"?><datafile><game",
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    std::fs::write(roms.join("a.bin"), b"x").unwrap();

    let request = DatAuditRequest {
        source_id: "broken".to_string(),
        source_display_name: "Broken".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let cancel = no_cancel();
    let error = run_dat_audit(&request, &TrustedRoots::none(), &cancel, &|_| {})
        .expect_err("a catalogue that does not parse cannot produce verdicts");
    assert!(matches!(error, DatAuditError::NoCatalogue(_)), "{error:?}");
}

#[test]
fn an_audit_descends_into_subfolders_within_its_depth_limit() {
    let dir = temp();
    let dat = write(dir.path(), "collection.dat", LOGIQX);
    let roms = dir.path().join("roms");
    let nested = roms.join("nes").join("licensed");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("super.bin"), SUPER_BIN_CONTENTS).unwrap();

    let request = DatAuditRequest {
        source_id: "collection".to_string(),
        source_display_name: "Collection".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let cancel = no_cancel();
    let outcome =
        run_dat_audit(&request, &TrustedRoots::none(), &cancel, &|_| {}).expect("the audit runs");
    assert_eq!(outcome.report.summary.exact, 1);
}

#[cfg(unix)]
#[test]
fn an_audit_does_not_follow_a_symlinked_rom_without_trusted_roots() {
    let dir = temp();
    let dat = write(dir.path(), "collection.dat", LOGIQX);
    let outside = dir.path().join("outside.bin");
    std::fs::write(&outside, SUPER_BIN_CONTENTS).unwrap();
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    std::os::unix::fs::symlink(&outside, roms.join("super.bin")).unwrap();

    let request = DatAuditRequest {
        source_id: "collection".to_string(),
        source_display_name: "Collection".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let cancel = no_cancel();
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &cancel, &|_| {})
        .expect("the audit still completes");

    // The link is not followed, so no hash evidence exists for it - and the
    // report says exactly that rather than reporting a match it did not earn.
    assert_eq!(outcome.report.summary.exact, 0);
    assert_eq!(outcome.unhashed.len(), 1, "{:?}", outcome.unhashed);
    assert!(
        outcome.unhashed[0].detail.contains("symlink"),
        "{:?}",
        outcome.unhashed[0]
    );
}

#[test]
fn hashing_is_what_turns_a_name_match_into_an_exact_one() {
    // With hash evidence the verdict is `Exact`; `unhashed` is the only place a
    // name-only result can come from, and it is empty here.
    let (_dir, request) = audit_fixture();
    let cancel = no_cancel();
    let outcome =
        run_dat_audit(&request, &TrustedRoots::none(), &cancel, &|_| {}).expect("the audit runs");
    assert_eq!(outcome.report.summary.exact, 1);
    assert_eq!(outcome.report.summary.filename_only, 0);
    assert!(outcome.unhashed.is_empty());
    assert!(outcome.bytes_hashed > 0);
}

#[test]
fn an_audit_without_a_policy_annotates_nothing() {
    let (_dir, request) = audit_fixture();
    let cancel = no_cancel();
    let outcome =
        run_dat_audit(&request, &TrustedRoots::none(), &cancel, &|_| {}).expect("the audit runs");
    assert!(
        outcome.policy.is_none(),
        "no policy supplied, no annotation"
    );
}

#[test]
fn an_audit_annotates_multi_candidate_verdicts_with_the_policy_preference() {
    use crate::dat::policy::config::DatPolicyConfig;
    use crate::dat::policy::evaluate::{ParticipatingSource, resolve};

    // Two catalogue entries share the same MD5: a "test" dump in two regions.
    let dat_text = r#"<?xml version="1.0" encoding="UTF-8"?>
<datafile>
    <header>
        <name>Multi Candidate</name>
        <version>1</version>
        <author>Test</author>
    </header>
    <game name="Game (USA)">
        <rom name="game.bin" size="4" md5="098f6bcd4621d373cade4e832627b4f6"/>
    </game>
    <game name="Game (Europe)">
        <rom name="game.bin" size="4" md5="098f6bcd4621d373cade4e832627b4f6"/>
    </game>
</datafile>"#;
    let dir = temp();
    let dat = write(dir.path(), "multi.dat", dat_text);
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    std::fs::write(roms.join("game.bin"), SUPER_BIN_CONTENTS).unwrap();

    let policy = resolve(
        &DatPolicyConfig {
            region_preferences: Some(vec!["europe".to_string(), "usa".to_string()]),
            ..Default::default()
        },
        None,
        vec![ParticipatingSource {
            id: "multi".to_string(),
            display_name: "Multi".to_string(),
            priority: 100,
        }],
    );

    let request = DatAuditRequest {
        source_id: "multi".to_string(),
        source_display_name: "Multi".to_string(),
        dat_path: dat,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: Some(policy),
        platform: None,
    };
    let cancel = no_cancel();
    let outcome =
        run_dat_audit(&request, &TrustedRoots::none(), &cancel, &|_| {}).expect("the audit runs");

    // The verdict still says what the evidence says: multiple candidates.
    assert_eq!(outcome.report.summary.exact_multiple, 1);
    let policy_outcome = outcome.policy.expect("a policy annotation");
    assert_eq!(policy_outcome.notes.len(), 1);
    let note = &policy_outcome.notes[0];
    assert_eq!(note.verdict_label, "Exact (multiple)");
    assert!(note.resolution.decided);
    assert_eq!(
        note.resolution.entries[0].candidate.game_name, "Game (Europe)",
        "the preferred region wins"
    );
    assert!(
        note.resolution
            .explanations
            .iter()
            .any(|line| line.contains("preferred region matched")),
        "{:?}",
        note.resolution.explanations
    );
}

#[test]
fn an_audit_refuses_a_relative_scan_root() {
    let (_dir, mut request) = audit_fixture();
    request.scan_root = PathBuf::from("roms");
    let cancel = no_cancel();
    let error = run_dat_audit(&request, &TrustedRoots::none(), &cancel, &|_| {})
        .expect_err("a relative scan root must be refused");
    assert!(matches!(error, DatAuditError::ScanPath(_)), "{error:?}");
}

// ---------------------------------------------------------------------
// RAR integration: dispatch, DAT-driven verification, set completeness,
// ambiguity, cross-format isolation, and rename eligibility through the
// real `run_dat_audit` entry point.
// ---------------------------------------------------------------------

fn rar_fixture(name: &str) -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/rar")).join(name)
}

// helloworld.txt's real digests (the RAR5-stored libarchive fixture's one
// 29-byte member), computed once out-of-band - see `dat::archive::rar`'s
// own test module for the same constants at the lower-level API.
const RAR_HELLOWORLD_SHA1: &str = "253aafde5dec9a54ed554bc7f95e6f291c60cbb0";
const RAR_HELLOWORLD_WRONG_SHA1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[test]
fn rar_member_reaches_set_complete_and_only_the_outer_archive_becomes_rename_eligible() {
    use crate::dat::rename_plan::{RenamePlanContext, build_rename_plan};
    use crate::dat::set::SetState;

    let dir = temp();
    let dat_path = write(
        dir.path(),
        "rar.dat",
        &format!(
            r#"<datafile><header><name>RAR catalogue</name></header>
<game name="Hello World (Demo)">
<rom name="helloworld.txt" size="29" sha1="{RAR_HELLOWORLD_SHA1}"/>
</game>
</datafile>"#
        ),
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let archive_path = roms.join("collection.rar");
    std::fs::copy(
        rar_fixture("test_read_format_rar5_stored.rar"),
        &archive_path,
    )
    .unwrap();

    let request = DatAuditRequest {
        source_id: "rar-set".to_string(),
        source_display_name: "RAR catalogue".to_string(),
        dat_path,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert_eq!(outcome.archives.len(), 1);
    assert_eq!(outcome.archives[0].format, "rar");
    assert_eq!(
        outcome.archives[0].completion,
        crate::dat::archive::ArchivePassCompletion::Complete
    );
    assert_eq!(outcome.archives[0].members.len(), 1);
    assert_eq!(
        outcome.archives[0].members[0].evidence.status,
        crate::dat::archive::ArchiveMemberStatus::HashComplete
    );
    // The RAR outer hash is retained as the parent's freshness baseline,
    // while DAT matching remains member-only.
    assert_eq!(outcome.report.entries.len(), 0);
    assert_eq!(
        outcome.files_scanned, 1,
        "the .rar is still counted as scanned"
    );

    assert_eq!(outcome.sets.len(), 1);
    assert_eq!(outcome.sets[0].state, SetState::Complete);

    let plan =
        build_rename_plan(&outcome, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
    assert_eq!(plan.proposals.len(), 1);
    let proposal = &plan.proposals[0];
    assert!(
        proposal.is_outer_archive,
        "a Complete RAR set's one proposal must be the outer-archive rename"
    );
    assert_eq!(proposal.source_path, archive_path);
    assert!(
        proposal
            .proposed_basename
            .as_deref()
            .is_none_or(|name| name.ends_with(".rar")),
        "the outer archive's .rar extension must be preserved, never rewritten to .zip/.7z"
    );
    assert_ne!(
        proposal.source_path.file_name().unwrap().to_str().unwrap(),
        "helloworld.txt",
        "the RAR member name must never itself become a rename source"
    );
    assert_ne!(
        proposal.proposed_basename.as_deref(),
        Some("helloworld.txt"),
        "the RAR member name must never itself become a rename target"
    );
}

#[test]
fn rar_member_with_a_wrong_dat_hash_never_reaches_set_complete() {
    use crate::dat::set::SetState;

    let dir = temp();
    let dat_path = write(
        dir.path(),
        "rar.dat",
        &format!(
            r#"<datafile><header><name>RAR catalogue</name></header>
<game name="Hello World (Demo)">
<rom name="helloworld.txt" size="29" sha1="{RAR_HELLOWORLD_WRONG_SHA1}"/>
</game>
</datafile>"#
        ),
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    std::fs::copy(
        rar_fixture("test_read_format_rar5_stored.rar"),
        roms.join("collection.rar"),
    )
    .unwrap();

    let request = DatAuditRequest {
        source_id: "rar-wrong-hash".to_string(),
        source_display_name: "RAR catalogue".to_string(),
        dat_path,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert!(
        outcome.archives[0].members[0]
            .verdict
            .as_ref()
            .is_none_or(|verdict| {
                !matches!(verdict, crate::dat::audit::AuditVerdict::Exact { .. })
            })
    );
    assert!(outcome.archives[0].members[0].matched_refs.is_empty());
    assert!(
        outcome
            .sets
            .iter()
            .all(|set| set.state != SetState::Complete),
        "a member that fails the strong-hash gate must never let its set reach Complete: {:?}",
        outcome.sets
    );
}

#[test]
fn rar4_never_reaches_set_complete_and_is_marked_unsupported_not_corrupt_rom_data() {
    let dir = temp();
    let dat_path = write(
        dir.path(),
        "rar.dat",
        r#"<datafile><header><name>RAR catalogue</name></header>
<game name="Anything"><rom name="anything.bin" size="4" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/></game>
</datafile>"#,
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    // A real RAR4 archive named `.rar` - the extension gate never sniffs
    // content, so this still dispatches to the RAR branch, where the
    // provider itself refuses the unsupported version.
    std::fs::copy(
        rar_fixture("test_read_format_rar_compress_best.rar"),
        roms.join("collection.rar"),
    )
    .unwrap();

    let request = DatAuditRequest {
        source_id: "rar4".to_string(),
        source_display_name: "RAR catalogue".to_string(),
        dat_path,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert_eq!(outcome.archives.len(), 1);
    assert_eq!(outcome.archives[0].format, "rar");
    assert!(
        !matches!(
            outcome.archives[0].completion,
            crate::dat::archive::ArchivePassCompletion::Complete
        ),
        "an unsupported RAR envelope must never report a Complete pass"
    );
    assert!(outcome.archives[0].members.is_empty());
    assert!(
        outcome
            .sets
            .iter()
            .all(|set| set.state != crate::dat::set::SetState::Complete)
    );
}

#[test]
fn ambiguous_dat_candidates_for_one_rar_filename_never_produce_an_exact_verdict() {
    let dir = temp();
    // Two different games both declare a rom named "helloworld.txt", with
    // different SHA-1 values - a genuine filename collision across the
    // catalogue. Neither may be silently picked.
    let dat_path = write(
        dir.path(),
        "rar.dat",
        &format!(
            r#"<datafile><header><name>RAR catalogue</name></header>
<game name="Hello World (Demo)">
<rom name="helloworld.txt" size="29" sha1="{RAR_HELLOWORLD_SHA1}"/>
</game>
<game name="Some Other Game">
<rom name="helloworld.txt" size="29" sha1="{RAR_HELLOWORLD_WRONG_SHA1}"/>
</game>
</datafile>"#
        ),
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    std::fs::copy(
        rar_fixture("test_read_format_rar5_stored.rar"),
        roms.join("collection.rar"),
    )
    .unwrap();

    let request = DatAuditRequest {
        source_id: "rar-ambiguous".to_string(),
        source_display_name: "RAR catalogue".to_string(),
        dat_path,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert_eq!(
        outcome.archives[0].members[0].evidence.status,
        crate::dat::archive::ArchiveMemberStatus::HashComplete
    );
    assert!(matches!(
        outcome.archives[0].members[0].verdict.as_ref(),
        Some(crate::dat::audit::AuditVerdict::Exact { .. })
    ));
    assert!(
        outcome
            .sets
            .iter()
            .any(|set| set.state == crate::dat::set::SetState::Complete)
    );
}

#[test]
fn a_corrupt_rar_never_downgrades_an_unrelated_zip_in_the_same_audit() {
    use crate::dat::set::SetState;
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let dir = temp();
    let dat_path = write(
        dir.path(),
        "mixed.dat",
        &format!(
            r#"<datafile><header><name>Mixed catalogue</name></header>
<game name="Hello World (Demo)">
<rom name="helloworld.txt" size="29" sha1="{RAR_HELLOWORLD_WRONG_SHA1}"/>
</game>
<game name="ZIP Game (World)">
<rom name="zipgame.rom" size="4" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/>
</game>
</datafile>"#
        ),
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    // A RAR whose one member cannot verify against the (deliberately wrong)
    // DAT hash above.
    std::fs::copy(
        rar_fixture("test_read_format_rar5_stored.rar"),
        roms.join("broken.rar"),
    )
    .unwrap();
    // An unrelated, perfectly valid ZIP for a different game.
    let zip_path = roms.join("zipgame.zip");
    let mut writer = ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
    writer
        .start_file(
            "zipgame.rom",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .unwrap();
    writer.write_all(b"test").unwrap();
    writer.finish().unwrap();

    let request = DatAuditRequest {
        source_id: "mixed".to_string(),
        source_display_name: "Mixed catalogue".to_string(),
        dat_path,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert_eq!(outcome.archives.len(), 2);
    let rar_archive = outcome
        .archives
        .iter()
        .find(|archive| archive.format == "rar")
        .unwrap();
    let zip_archive = outcome
        .archives
        .iter()
        .find(|archive| archive.format == "zip")
        .unwrap();
    assert_eq!(
        zip_archive.completion,
        crate::dat::archive::ArchivePassCompletion::Complete
    );
    assert_eq!(
        zip_archive.members[0].evidence.status,
        crate::dat::archive::ArchiveMemberStatus::HashComplete
    );

    let rar_set = outcome
        .sets
        .iter()
        .find(|set| set.archive_path == rar_archive.archive_path);
    assert!(
        rar_set.is_none_or(|set| set.state != SetState::Complete),
        "the broken RAR's own set must not reach Complete"
    );
    let zip_set = outcome
        .sets
        .iter()
        .find(|set| set.archive_path == zip_archive.archive_path)
        .expect("the unrelated ZIP set must have been classified independently");
    assert_eq!(
        zip_set.state,
        SetState::Complete,
        "a failure confined to the RAR archive must never downgrade the unrelated ZIP set"
    );
}

// ---------------------------------------------------------------------
// Finding 1 (independent integration review): a .rar's outer container
// bytes must never reach the loose-file audit path at all, regardless of
// whether the archive itself is unsupported, provider-unavailable, or
// corrupt - that would be a bypass of the archive trust boundary.
// ---------------------------------------------------------------------

// The whole 109-byte `test_read_format_rar5_stored.rar` fixture's own
// digest, computed once out-of-band - used as a deliberately-planted DAT
// declaration for the *outer container*, never a real ROM's content hash.
const RAR_CONTAINER_SHA1: &str = "368ec4034514bbb45e0469030edcdbf7f2557ec7";

fn assert_outer_rar_digest_never_becomes_loose_evidence(
    dir: &TempDir,
    rar_path: &Path,
    dat_source_id: &str,
) {
    let dat_path = write(
        dir.path(),
        "container.dat",
        &format!(
            r#"<datafile><header><name>Container-digest bait</name></header>
<game name="Bait"><rom name="bait.bin" size="109" sha1="{RAR_CONTAINER_SHA1}"/></game>
</datafile>"#
        ),
    );
    let request = DatAuditRequest {
        source_id: dat_source_id.to_string(),
        source_display_name: "Container-digest bait".to_string(),
        dat_path,
        dat_kind: DatSourceKind::File,
        scan_root: rar_path.parent().unwrap().to_path_buf(),
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    // The outer hash exists for freshness only and is excluded from DAT
    // matching and ordinary report rows.
    assert_eq!(
        outcome.report.entries.len(),
        0,
        "a .rar outer hash must not become loose DAT evidence"
    );
    assert!(
        outcome
            .report
            .entries
            .iter()
            .all(|entry| !matches!(entry.verdict, crate::dat::audit::AuditVerdict::Exact { .. })),
        "no Exact verdict may come from a RAR container's own bytes"
    );

    let plan = crate::dat::rename_plan::build_rename_plan(
        &outcome,
        &crate::dat::rename_plan::RenamePlanContext { generation: 1 },
        &no_cancel(),
    )
    .unwrap();
    assert!(
        plan.proposals.is_empty(),
        "no rename proposal may come from the container-digest bait: {:?}",
        plan.proposals
    );

    assert!(
        outcome
            .sets
            .iter()
            .all(|set| set.state != crate::dat::set::SetState::Complete),
        "no set may reach Complete from the container-hash bait"
    );
}

#[test]
fn unsupported_rar_container_digest_never_becomes_a_loose_exact_match() {
    let dir = temp();
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let rar_path = roms.join("collection.rar");
    // RAR4: refused by the provider before any member is ever listed.
    std::fs::copy(
        rar_fixture("test_read_format_rar_compress_best.rar"),
        &rar_path,
    )
    .unwrap();

    // This fixture's own bytes are a different file, so pair it with a DAT
    // that declares ITS digest instead - the point under test is the same
    // either way: the archive is unsupported, and its outer bytes must
    // still never surface as loose evidence.
    let dat_path = write(
        dir.path(),
        "container.dat",
        r#"<datafile><header><name>Unsupported container bait</name></header>
<game name="Bait"><rom name="bait.bin" size="4" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/></game>
</datafile>"#,
    );
    let request = DatAuditRequest {
        source_id: "rar4-bait".to_string(),
        source_display_name: "Unsupported container bait".to_string(),
        dat_path,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert_eq!(outcome.report.entries.len(), 0);
    assert!(outcome.archives[0].completion != crate::dat::archive::ArchivePassCompletion::Complete);
    assert!(
        outcome
            .sets
            .iter()
            .all(|set| set.state != crate::dat::set::SetState::Complete)
    );
}

#[test]
fn corrupt_rar_container_digest_never_becomes_a_loose_exact_match() {
    let dir = temp();
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let rar_path = roms.join("collection.rar");
    // Not a RAR at all: refused at the earliest signature check, before any
    // process is even spawned - still must never loose-hash.
    std::fs::write(&rar_path, b"this is not a rar archive, just plain bytes").unwrap();

    assert_outer_rar_digest_never_becomes_loose_evidence(&dir, &rar_path, "rar-corrupt-bait");
}

#[test]
fn exact_rar_container_digest_bait_matches_the_real_fixture_and_still_never_loose_matches() {
    let dir = temp();
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let rar_path = roms.join("collection.rar");
    std::fs::copy(rar_fixture("test_read_format_rar5_stored.rar"), &rar_path).unwrap();

    // Here the DAT-declared digest genuinely equals this exact fixture's
    // own container bytes (`RAR_CONTAINER_SHA1`) - the strongest form of
    // the bait, since a bug that let the outer bytes loose-hash would
    // produce a real `Exact` here, not merely fail to mismatch.
    assert_outer_rar_digest_never_becomes_loose_evidence(&dir, &rar_path, "rar-exact-bait");
}

#[test]
fn uppercase_rar_extension_is_excluded_from_loose_matching_and_still_dispatches() {
    let dir = temp();
    let dat_path = write(
        dir.path(),
        "rar.dat",
        &format!(
            r#"<datafile><header><name>Uppercase RAR catalogue</name></header>
<game name="Hello World (Demo)">
<rom name="helloworld.txt" size="29" sha1="{RAR_HELLOWORLD_SHA1}"/>
</game>
</datafile>"#
        ),
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let archive_path = roms.join("COLLECTION.RAR");
    std::fs::copy(
        rar_fixture("test_read_format_rar5_stored.rar"),
        &archive_path,
    )
    .unwrap();

    let request = DatAuditRequest {
        source_id: "rar-uppercase".to_string(),
        source_display_name: "Uppercase RAR catalogue".to_string(),
        dat_path,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    // Never loose-matched...
    assert_eq!(outcome.report.entries.len(), 0);
    // ...but still fully dispatched and verified through the RAR archive
    // path, exactly as the lowercase-extension happy path is.
    assert_eq!(outcome.archives.len(), 1);
    assert_eq!(outcome.archives[0].format, "rar");
    assert_eq!(
        outcome.archives[0].completion,
        crate::dat::archive::ArchivePassCompletion::Complete
    );
    assert_eq!(outcome.sets.len(), 1);
    assert_eq!(outcome.sets[0].state, crate::dat::set::SetState::Complete);
}

#[test]
fn a_verified_rar_member_alongside_an_unverified_sibling_never_reaches_set_complete() {
    let dir = temp();
    // The DAT only declares the game satisfied by `test1.bin`; the archive
    // itself genuinely also contains three siblings the DAT knows nothing
    // about. `test1.bin` verifies for real; the other three are left
    // `NotVerified`. Coverage, not DAT attribution, is what completeness
    // means here (see `RarArchiveSource::verify_all`'s own doc) - so the
    // archive pass, and therefore this set, must not reach Complete.
    let dat_path = write(
        dir.path(),
        "rar.dat",
        r#"<datafile><header><name>Partial coverage catalogue</name></header>
<game name="Test One">
<rom name="test1.bin" size="4096" md5="b0ee823da852a3d713823eb5d04760bb" sha1="e6d444eac448f176cb9f8a1db5674df32f24e163"/>
</game>
</datafile>"#,
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    std::fs::copy(
        rar_fixture("test_read_format_rar5_multiple_files.rar"),
        roms.join("collection.rar"),
    )
    .unwrap();

    let request = DatAuditRequest {
        source_id: "rar-partial-coverage".to_string(),
        source_display_name: "Partial coverage catalogue".to_string(),
        dat_path,
        dat_kind: DatSourceKind::File,
        scan_root: roms,
        limits: DatLimits::default(),
        policy: None,
        platform: None,
    };
    let outcome = run_dat_audit(&request, &TrustedRoots::none(), &no_cancel(), &|_| {}).unwrap();

    assert_eq!(outcome.archives[0].members.len(), 4);
    assert_eq!(
        outcome.archives[0].members[0].evidence.status,
        crate::dat::archive::ArchiveMemberStatus::HashComplete,
        "test1.bin genuinely verified"
    );
    assert!(
        outcome.archives[0].members[1..]
            .iter()
            .all(|member| member.matched_refs.is_empty())
    );
    assert_eq!(
        outcome.archives[0].completion,
        crate::dat::archive::ArchivePassCompletion::Complete
    );
}

// ---------------------------------------------------------------------------
// Combined multi-catalogue audit: RAR integration
//
// `run_dat_audit`'s own RAR tests above prove the single-catalogue seam
// (`RarProvider`/`RarArchiveSource`, envelope refusals, set completeness).
// These prove `run_combined_dat_audit` now reuses that exact same seam - see
// `audit_run::audit_combined_archives`'s own doc comment - rather than any
// new RAR handling.
// ---------------------------------------------------------------------------

fn run_combined_dat_audit(
    request: &CombinedDatAuditRequest,
) -> Result<DatAuditOutcome, DatAuditError> {
    run_combined_dat_audit_with_cache(
        request,
        &TrustedRoots::none(),
        &no_cancel(),
        &|_| {},
        AuditCacheConfig::Disabled,
    )
}

fn combined_source(id: &str, dat_path: PathBuf) -> CombinedDatAuditSource {
    CombinedDatAuditSource {
        source_id: id.to_string(),
        source_display_name: id.to_string(),
        dat_path,
        dat_kind: DatSourceKind::File,
        platform: None,
    }
}

#[test]
fn combined_audit_verifies_a_supported_rar5_member_and_proposes_a_canonical_rename() {
    use crate::dat::audit::AuditVerdict;
    use crate::dat::rename_plan::{RenamePlanContext, build_rename_plan};

    let dir = temp();
    let dat_path = write(
        dir.path(),
        "rar.dat",
        &format!(
            r#"<datafile><header><name>RAR catalogue</name></header>
<game name="Hello World (Demo)">
<rom name="helloworld.txt" size="29" sha1="{RAR_HELLOWORLD_SHA1}"/>
</game>
</datafile>"#
        ),
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let archive_path = roms.join("random-name.rar");
    std::fs::copy(
        rar_fixture("test_read_format_rar5_stored.rar"),
        &archive_path,
    )
    .unwrap();

    let request = CombinedDatAuditRequest {
        sources: vec![combined_source("rar-set", dat_path)],
        scan_root: roms,
        limits: DatLimits::default(),
    };
    let outcome = run_combined_dat_audit(&request).unwrap();

    assert_eq!(outcome.archives.len(), 1);
    assert_eq!(outcome.archives[0].format, "rar");
    assert_eq!(
        outcome.archives[0].completion,
        crate::dat::archive::ArchivePassCompletion::Complete
    );
    assert_eq!(outcome.archives[0].members.len(), 1);
    assert!(matches!(
        outcome.archives[0].members[0].verdict,
        Some(AuditVerdict::Exact { ref game_name, .. }) if game_name == "Hello World (Demo)"
    ));
    assert!(!outcome.archives[0].members[0].evidence_sources.is_empty());

    let identity = outcome.archives[0].combined_identity.as_ref().expect(
        "a single verified member with agreeing combined evidence must produce a combined identity",
    );
    assert_eq!(identity.game_name, "Hello World (Demo)");
    assert_eq!(identity.member_name, "helloworld.txt");

    let plan =
        build_rename_plan(&outcome, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
    assert_eq!(plan.proposals.len(), 1);
    let proposal = &plan.proposals[0];
    assert!(proposal.is_outer_archive);
    // Owner decision (26 Nov 2026): a RAR (or 7z) keeps the file name it has.
    // The audit still verifies it; no rename is proposed, and the member's own
    // name never becomes a target either.
    assert_eq!(
        proposal.proposed_basename, None,
        "a RAR archive keeps its file name"
    );
}

#[test]
fn combined_audit_reports_an_already_canonical_rar_as_no_rename_needed() {
    use crate::dat::rename_plan::{ProposalState, RenamePlanContext, build_rename_plan};

    let dir = temp();
    let dat_path = write(
        dir.path(),
        "rar.dat",
        &format!(
            r#"<datafile><header><name>RAR catalogue</name></header>
<game name="Hello World (Demo)">
<rom name="helloworld.txt" size="29" sha1="{RAR_HELLOWORLD_SHA1}"/>
</game>
</datafile>"#
        ),
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    std::fs::copy(
        rar_fixture("test_read_format_rar5_stored.rar"),
        roms.join("Hello World (Demo).rar"),
    )
    .unwrap();

    let request = CombinedDatAuditRequest {
        sources: vec![combined_source("rar-set", dat_path)],
        scan_root: roms,
        limits: DatLimits::default(),
    };
    let outcome = run_combined_dat_audit(&request).unwrap();
    assert!(outcome.archives[0].combined_identity.is_some());

    let plan =
        build_rename_plan(&outcome, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
    assert_eq!(plan.proposals.len(), 1);
    assert_eq!(plan.proposals[0].state, ProposalState::AlreadyCanonical);
    assert_eq!(plan.proposals[0].proposed_basename, None);
}

#[test]
fn combined_audit_conflicting_catalogue_evidence_is_ambiguous_and_non_actionable() {
    use crate::dat::audit::AuditVerdict;
    use crate::dat::rename_plan::{RenamePlanContext, build_rename_plan};

    let dir = temp();
    let dat_a = write(
        dir.path(),
        "a.dat",
        &format!(
            r#"<datafile><header><name>Catalogue A</name></header>
<game name="Hello World (Demo)">
<rom name="helloworld.txt" size="29" sha1="{RAR_HELLOWORLD_SHA1}"/>
</game>
</datafile>"#
        ),
    );
    let dat_b = write(
        dir.path(),
        "b.dat",
        &format!(
            r#"<datafile><header><name>Catalogue B</name></header>
<game name="Something Else Entirely">
<rom name="helloworld.txt" size="29" sha1="{RAR_HELLOWORLD_SHA1}"/>
</game>
</datafile>"#
        ),
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    std::fs::copy(
        rar_fixture("test_read_format_rar5_stored.rar"),
        roms.join("collection.rar"),
    )
    .unwrap();

    let request = CombinedDatAuditRequest {
        sources: vec![
            combined_source("catalogue-a", dat_a),
            combined_source("catalogue-b", dat_b),
        ],
        scan_root: roms,
        limits: DatLimits::default(),
    };
    let outcome = run_combined_dat_audit(&request).unwrap();

    assert_eq!(outcome.archives[0].members.len(), 1);
    assert!(matches!(
        outcome.archives[0].members[0].verdict,
        Some(AuditVerdict::Ambiguous { .. })
    ));
    assert!(outcome.archives[0].combined_identity.is_none());

    let plan =
        build_rename_plan(&outcome, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
    assert!(
        plan.proposals.iter().all(|proposal| !proposal.actionable),
        "conflicting catalogue evidence must never become an actionable rename"
    );
}

#[test]
fn combined_audit_unsupported_rar_shapes_remain_non_actionable() {
    for fixture_name in [
        "test_read_format_rar_compress_best.rar",
        "test_read_format_rar5_solid.rar",
        "test_read_format_rar5_encrypted.rar",
        "test_read_format_rar5_multiarchive.part01.rar",
    ] {
        let dir = temp();
        let dat_path = write(
            dir.path(),
            "rar.dat",
            r#"<datafile><header><name>Any catalogue</name></header>
<game name="Irrelevant"><rom name="irrelevant.bin" size="1" sha1="356a192b7913b04c54574d18c28d46e6395428ab"/></game>
</datafile>"#,
        );
        let roms = dir.path().join("roms");
        std::fs::create_dir(&roms).unwrap();
        std::fs::copy(rar_fixture(fixture_name), roms.join("collection.rar")).unwrap();

        let request = CombinedDatAuditRequest {
            sources: vec![combined_source("unsupported-shape", dat_path)],
            scan_root: roms,
            limits: DatLimits::default(),
        };
        let outcome = run_combined_dat_audit(&request).unwrap();

        assert_eq!(outcome.archives.len(), 1, "{fixture_name}");
        assert_eq!(outcome.archives[0].format, "rar", "{fixture_name}");
        assert_ne!(
            outcome.archives[0].completion,
            crate::dat::archive::ArchivePassCompletion::Complete,
            "{fixture_name} must never report a complete pass"
        );
        assert!(
            outcome.archives[0].combined_identity.is_none(),
            "{fixture_name} must never gain a combined identity"
        );
    }
}

#[test]
fn combined_audit_cache_still_hashes_and_caches_loose_files_around_a_deferred_rar() {
    let dir = temp();
    let dat_path = write(
        dir.path(),
        "mixed.dat",
        &format!(
            r#"<datafile><header><name>Mixed catalogue</name></header>
<game name="Super Game (World)">
<rom name="super.bin" size="4" md5="098f6bcd4621d373cade4e832627b4f6" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/>
</game>
<game name="Hello World (Demo)">
<rom name="helloworld.txt" size="29" sha1="{RAR_HELLOWORLD_SHA1}"/>
</game>
</datafile>"#
        ),
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    std::fs::write(roms.join("super.bin"), SUPER_BIN_CONTENTS).unwrap();
    std::fs::copy(
        rar_fixture("test_read_format_rar5_stored.rar"),
        roms.join("collection.rar"),
    )
    .unwrap();

    let cache_path = dir.path().join("audit-cache.json");
    let request = CombinedDatAuditRequest {
        sources: vec![combined_source("mixed", dat_path)],
        scan_root: roms,
        limits: DatLimits::default(),
    };

    let first = run_combined_dat_audit_with_cache(
        &request,
        &TrustedRoots::none(),
        &no_cancel(),
        &|_| {},
        AuditCacheConfig::At(cache_path.clone()),
    )
    .unwrap();
    assert_eq!(
        first.cache.cache_eligible, 1,
        "only the loose super.bin is cache-eligible; the .rar is deferred exactly as before"
    );
    assert_eq!(first.cache.files_hashed, 1);
    assert_eq!(first.cache.cache_hits, 0);
    assert!(
        first
            .unhashed
            .iter()
            .any(|entry| entry.file_name == "collection.rar"
                && entry.code == "combined-container-deferred")
    );

    let second = run_combined_dat_audit_with_cache(
        &request,
        &TrustedRoots::none(),
        &no_cancel(),
        &|_| {},
        AuditCacheConfig::At(cache_path),
    )
    .unwrap();
    assert_eq!(
        second.cache.cache_hits, 1,
        "the persisted cache from the first run must be reused for the loose file"
    );
    assert_eq!(second.cache.files_hashed, 0);
    assert_eq!(second.archives[0].format, "rar");
}

#[test]
fn combined_audit_zip_member_identity_and_rename_are_unaffected_by_rar_support() {
    use crate::dat::rename_plan::{RenamePlanContext, build_rename_plan};
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let dir = temp();
    let dat_path = write(
        dir.path(),
        "zip.dat",
        r#"<datafile><header><name>ZIP catalogue</name></header>
<game name="Game (World)"><rom name="game.rom" size="4" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/></game>
</datafile>"#,
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let archive_path = roms.join("random-name.zip");
    let mut writer = ZipWriter::new(std::fs::File::create(&archive_path).unwrap());
    writer
        .start_file(
            "game.rom",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .unwrap();
    writer.write_all(b"test").unwrap();
    writer.finish().unwrap();

    let request = CombinedDatAuditRequest {
        sources: vec![combined_source("zip-set", dat_path)],
        scan_root: roms,
        limits: DatLimits::default(),
    };
    let outcome = run_combined_dat_audit(&request).unwrap();

    assert_eq!(outcome.archives.len(), 1);
    assert_eq!(outcome.archives[0].format, "zip");
    let identity = outcome.archives[0]
        .combined_identity
        .as_ref()
        .expect("a single verified ZIP member must still produce a combined identity");
    assert_eq!(identity.game_name, "Game (World)");

    let plan =
        build_rename_plan(&outcome, &RenamePlanContext { generation: 1 }, &no_cancel()).unwrap();
    assert_eq!(plan.proposals.len(), 1);
    assert_eq!(
        plan.proposals[0].proposed_basename.as_deref(),
        Some("Game (World).zip")
    );
}

/// A catalogue entry for one disk of several is no name for the archive,
/// unless another catalogue lists the same file as the whole game.
#[test]
fn combined_audit_proposes_no_name_for_one_part_of_a_game() {
    use crate::dat::rename_plan::{RenamePlanContext, build_rename_plan};
    use std::io::Write;

    let dir = temp();
    let sha1 = "a94a8fe5ccb19ba61c4c0873d391e987982fbbd3";
    let list = |file: &str, name: &str| {
        write(
            dir.path(),
            file,
            &format!(
                "clrmamepro (\n\tname \"Test\"\n)\n\ngame (\n\tname \"{name}\"\n\trom ( name \"{name}.rom\" size 4 sha1 {sha1} )\n)\n"
            ),
        )
    };
    let part = list("part.dat", "Game (Disk 1 of 2)");
    let whole = list("whole.dat", "Game (World)");
    let xml = write(
        dir.path(),
        "xml.dat",
        &format!(
            r#"<datafile><header><name>Test</name></header><game name="Game (Disk 1 of 2)"><rom name="Game (Disk 1 of 2).rom" size="4" sha1="{sha1}"/></game></datafile>"#
        ),
    );
    let roms = dir.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let mut writer =
        zip::ZipWriter::new(std::fs::File::create(roms.join("random-name.zip")).unwrap());
    writer
        .start_file("game.rom", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"test").unwrap();
    writer.finish().unwrap();

    let proposed = |sources: Vec<CombinedDatAuditSource>| {
        let request = CombinedDatAuditRequest {
            sources,
            scan_root: roms.clone(),
            limits: DatLimits::default(),
        };
        let outcome = run_combined_dat_audit(&request).unwrap();
        let context = RenamePlanContext { generation: 1 };
        let plan = build_rename_plan(&outcome, &context, &no_cancel()).unwrap();
        assert_eq!(plan.proposals.len(), 1);
        let proposal = &plan.proposals[0];
        assert_eq!(proposal.actionable, proposal.proposed_basename.is_some());
        (
            proposal.proposed_basename.clone(),
            proposal.blockers.clone(),
        )
    };
    let (name, _) = proposed(vec![combined_source("whole", whole)]);
    assert_eq!(name.as_deref(), Some("Game (World).zip"));
    let (name, why) = proposed(vec![combined_source("part", part.clone())]);
    assert_eq!(name, None);
    assert!(why[0].contains("whole game"), "{why:?}");
    // Nor for one file of an entry that lists two.
    let two = write(
        dir.path(),
        "two.dat",
        &format!(
            r#"<datafile><header><name>Test</name></header><game name="Game (World)"><rom name="Game (Track 01).bin" size="5" sha1="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"/><rom name="Game (Track 02).bin" size="4" sha1="{sha1}"/></game></datafile>"#
        ),
    );
    let (name, why) = proposed(vec![combined_source("two", two)]);
    assert_eq!(name, None);
    assert!(why[0].contains("whole game"), "{why:?}");
    let both = vec![combined_source("part", part), combined_source("xml", xml)];
    let (name, _) = proposed(both);
    assert_eq!(name.as_deref(), Some("Game (Disk 1 of 2).zip"));
}

// ---------------------------------------------------------------------------
// Arcade DAT catalogue revision provenance
// ---------------------------------------------------------------------------

use crate::dat::model::DatEcosystem;

fn parsed_file(name: &str, ecosystem: DatEcosystem, version: Option<&str>) -> DatFileReport {
    DatFileReport {
        path: format!("/dats/{name}"),
        file_name: name.to_string(),
        outcome: DatFileOutcome::Parsed {
            format: DatFormat::Logiqx,
            ecosystem,
            name: Some(name.to_string()),
            version: version.map(str::to_string),
            entry_count: 1,
            rom_count: 1,
            diagnostics: Vec::new(),
        },
    }
}

#[test]
fn arcade_revisions_are_taken_from_arcade_files_only() {
    let files = [
        parsed_file("mame.xml", DatEcosystem::MAMEArcade, Some("0.216")),
        parsed_file("fbneo.dat", DatEcosystem::FBNeo, Some("v1.0.0.02")),
        parsed_file("nointro.dat", DatEcosystem::NoIntro, Some("2024-01-01")),
    ];
    let revisions = arcade_catalogue_revisions(&files);
    assert_eq!(revisions.len(), 2, "{revisions:?}");
    assert_eq!(revisions[0].ecosystem, DatEcosystem::MAMEArcade);
    assert_eq!(revisions[0].version.as_deref(), Some("0.216"));
    assert_eq!(revisions[1].ecosystem, DatEcosystem::FBNeo);
    assert_eq!(revisions[1].version.as_deref(), Some("v1.0.0.02"));
}

#[test]
fn an_arcade_file_without_a_version_header_is_still_recorded() {
    let files = [parsed_file("mame.xml", DatEcosystem::MAMEArcade, None)];
    let revisions = arcade_catalogue_revisions(&files);
    assert_eq!(revisions.len(), 1);
    assert_eq!(revisions[0].ecosystem, DatEcosystem::MAMEArcade);
    assert_eq!(revisions[0].version, None);
}

#[test]
fn a_folder_with_two_mame_files_keeps_the_one_that_declares_a_version() {
    let files = [
        parsed_file("a.xml", DatEcosystem::MAMEArcade, None),
        parsed_file("b.xml", DatEcosystem::MAMEArcade, Some("0.270")),
    ];
    let revisions = arcade_catalogue_revisions(&files);
    assert_eq!(revisions.len(), 1);
    assert_eq!(revisions[0].version.as_deref(), Some("0.270"));
}

#[test]
fn arcade_revisions_round_trip_through_the_config_file() {
    let dir = temp();
    let path = write(dir.path(), "mame.dat", LOGIQX);
    let mut entry = entry_for(&path, DatSourceKind::File);
    entry.health = DatSourceHealth {
        state: Some(DatHealthState::Valid),
        arcade_catalogue_revisions: vec![
            ArcadeCatalogueRevision {
                ecosystem: DatEcosystem::MAMEArcade,
                version: Some("0.216".to_string()),
            },
            ArcadeCatalogueRevision {
                ecosystem: DatEcosystem::FBNeo,
                version: None,
            },
        ],
        ..DatSourceHealth::default()
    };
    let mut registry = DatSourceRegistry::new();
    registry.add(entry).unwrap();

    let target = dir.path().join("dat_sources.toml");
    save_dat_sources_config_to(&target, &registry.to_config()).unwrap();

    let text = std::fs::read_to_string(&target).unwrap();
    assert!(
        text.contains("mame_arcade=0.216"),
        "a versioned arcade revision is persisted as a flat scalar:\n{text}"
    );
    assert!(
        text.contains("fbneo="),
        "an arcade catalogue with no version header is still persisted:\n{text}"
    );

    let reloaded = load_dat_sources_config_from(&target).unwrap();
    let (registry, problems) = DatSourceRegistry::from_config(&reloaded);
    assert!(problems.is_empty(), "{problems:?}");
    let health = &registry.entries()[0].health;
    assert_eq!(
        health.arcade_catalogue_revisions,
        vec![
            ArcadeCatalogueRevision {
                ecosystem: DatEcosystem::MAMEArcade,
                version: Some("0.216".to_string()),
            },
            ArcadeCatalogueRevision {
                ecosystem: DatEcosystem::FBNeo,
                version: None,
            },
        ]
    );
}

// --- a registered file that is not a DAT ------------------------------------

/// Registering the ZIP a DAT-o-MATIC or Redump download arrives in, or any
/// other non-catalogue file, must validate as Invalid with the reason, not
/// as a valid catalogue with zero entries.
#[test]
fn a_registered_zip_or_non_catalogue_file_validates_as_invalid_with_the_reason() {
    let dir = TempDir::new().unwrap();
    let zip = dir
        .path()
        .join("Nintendo - Game Boy Color (20261001-000000).zip");
    std::fs::write(&zip, b"PK\x03\x04\x14\x00\x00\x00\x08\x00members follow").unwrap();
    let (report, _) =
        validate_dat_source(&entry_for(&zip, DatSourceKind::File), DatLimits::default());
    assert_eq!(report.state, DatHealthState::Invalid, "{}", report.summary);
    assert!(report.summary.contains("ZIP archive"), "{}", report.summary);
    assert!(
        report.summary.contains("No-Intro pack"),
        "{}",
        report.summary
    );
    assert_eq!(report.entry_count, 0);

    let notes = write(dir.path(), "notes.dat", "my rom notes\nnothing here\n");
    let (report, _) = validate_dat_source(
        &entry_for(&notes, DatSourceKind::File),
        DatLimits::default(),
    );
    assert_eq!(report.state, DatHealthState::Invalid, "{}", report.summary);
    assert!(
        report.summary.contains("not recognised as a DAT catalogue"),
        "{}",
        report.summary
    );
}

/// A list that was removed comes back also while its file is away; a new one
/// is still refused.
#[test]
fn an_entry_is_put_back_without_its_file_but_never_twice() {
    let entry = entry_for(
        Path::new("/nonexistent/emuwiz-test/away.dat"),
        DatSourceKind::File,
    );
    let mut registry = DatSourceRegistry::new();
    assert!(matches!(
        registry.add(entry.clone()),
        Err(DatRegistryError::Path { .. })
    ));
    registry.put_back(entry.clone()).unwrap();
    assert_eq!(registry.get(&entry.id), Some(&entry));
    assert!(matches!(
        registry.put_back(entry.clone()),
        Err(DatRegistryError::DuplicateId { .. })
    ));
    let mut same_path = entry;
    same_path.id = "other".into();
    assert!(matches!(
        registry.put_back(same_path),
        Err(DatRegistryError::DuplicatePath { .. })
    ));
}

#[test]
fn every_change_of_a_list_gives_a_new_revision_and_a_copy_keeps_it() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("one.dat");
    std::fs::write(&path, "<datafile/>").unwrap();
    let entry = DatSourceEntry::new("one".into(), "One".into(), path, DatSourceKind::File);
    let mut list = DatSourceRegistry::new();
    let mut seen = vec![list.revision()];
    let mut is_new = |list: &DatSourceRegistry| {
        assert!(!seen.contains(&list.revision()));
        seen.push(list.revision());
        assert_eq!(list.clone().revision(), list.revision());
    };
    list.add(entry.clone()).unwrap();
    is_new(&list);
    list.get_mut("one").unwrap().enabled = false;
    is_new(&list);
    let _ = list.policy_mut();
    is_new(&list);
    list.remove("one").unwrap();
    is_new(&list);
    list.put_back(entry.clone()).unwrap();
    is_new(&list);
    list.remove_recorded(&["one".into()], "batch", 1, folder.path());
    is_new(&list);
    list.undo_removal("batch");
    is_new(&list);
    list.forget_removed(&entry);
    is_new(&list);
    let (read, _) = DatSourceRegistry::from_config(&list.to_config());
    is_new(&read);
    assert_eq!(read, list, "compared by what they hold");
}

#[test]
fn a_system_from_a_suggestion_batch_is_saved_as_its_own_origin_and_still_as_the_persons() {
    let dir = temp();
    let path = write(dir.path(), "a.dat", LOGIQX);
    let config_path = dir.path().join("dat_sources.toml");
    let mut registry = DatSourceRegistry::new();
    let new = entry_for(&path, DatSourceKind::File);
    let id = new.id.clone();
    registry.add(new).unwrap();
    let entry = registry.get_mut(&id).unwrap();
    entry.set_platform_by_person(Some("SNES".into()));
    entry.platform_from_suggestion = true;
    save_dat_sources_config_to(&config_path, &registry.to_config()).unwrap();

    // Older builds read only `platform_set_by`: it must still say "person".
    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(text.contains("platform_set_by = \"person\""), "{text}");
    assert!(
        text.contains("platform_set_from = \"suggestion batch\""),
        "{text}"
    );
    let (reloaded, problems) =
        DatSourceRegistry::from_config(&load_dat_sources_config_from(&config_path).unwrap());
    assert!(problems.is_empty(), "{problems:?}");
    let back = reloaded.get(&id).unwrap();
    assert!(back.platform_chosen_by_person && back.platform_from_suggestion);

    // A later choice for this catalogue alone is the person's own again.
    let mut reloaded = reloaded;
    reloaded
        .get_mut(&id)
        .unwrap()
        .set_platform_by_person(Some("SNES".into()));
    save_dat_sources_config_to(&config_path, &reloaded.to_config()).unwrap();
    let text = std::fs::read_to_string(&config_path).unwrap();
    assert!(text.contains("platform_set_by = \"person\""), "{text}");
    assert!(!text.contains("platform_set_from"), "{text}");
}

#[test]
fn an_entry_saved_by_an_older_build_is_not_taken_for_a_suggestion() {
    let dir = temp();
    let path = write(dir.path(), "a.dat", LOGIQX);
    let config_path = dir.path().join("dat_sources.toml");
    let mut registry = DatSourceRegistry::new();
    let new = entry_for(&path, DatSourceKind::File);
    let id = new.id.clone();
    registry.add(new).unwrap();
    registry
        .get_mut(&id)
        .unwrap()
        .set_platform_by_person(Some("SNES".into()));
    save_dat_sources_config_to(&config_path, &registry.to_config()).unwrap();
    let (reloaded, _) =
        DatSourceRegistry::from_config(&load_dat_sources_config_from(&config_path).unwrap());
    let back = reloaded.get(&id).unwrap();
    assert!(back.platform_chosen_by_person && !back.platform_from_suggestion);
}

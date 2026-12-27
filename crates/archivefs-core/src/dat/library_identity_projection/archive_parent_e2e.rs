//! Production-path proof that a safe, exact archive-member match reaches the
//! parent library archive's `library_dat_identities` row: real temp
//! ZIP/7z files -> `scan_and_persist` (library rows) -> `run_dat_audit` ->
//! `persist_library_dat_identities_from_audit` -> temp DB query. Nothing here
//! touches a real database or real games.

#[path = "negative_archive_e2e.rs"]
mod negative_archive_e2e;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use sha1::{Digest, Sha1};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::dat::library_identity_summary::{
    DatProvenanceFreshness, DatVerificationState, LibraryItemHashes, PersistedLibraryDatIdentity,
    SourceFreshnessContext,
};
use crate::dat::limits::DatLimits;
use crate::dat::sources::DatSourceKind;
use crate::dat::sources::audit_cache::AuditCacheConfig;
use crate::dat::sources::audit_run::{DatAuditOutcome, DatAuditRequest, run_dat_audit_with_cache};
use crate::safe_read::TrustedRoots;
use crate::{Config, Database, scan_and_persist};

const SOURCE_ID: &str = "no-intro-test";

fn sha1_hex(bytes: &[u8]) -> String {
    Sha1::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `(game, rom, bytes)` -> full-hash DAT entry; `crc_only` entries carry no
/// sha1/md5 so the best possible verdict is Probable.
enum Dat<'a> {
    Full(&'a str, &'a str, &'a [u8]),
    CrcOnly(&'a str, &'a str, &'a [u8]),
    FilenameOnly(&'a str, &'a str, usize),
    /// One game with several ROMs, as an arcade machine has.
    Set(&'a str, Vec<(&'a str, &'a [u8])>),
    /// A MAME-style `<machine>` row as the real MAME DATs write it: crc and
    /// sha1 on every ROM, and a clone whose shared chips carry `merge=`.
    /// `(machine, cloneof, [(rom, bytes, merge)])`.
    Machine(
        &'a str,
        Option<&'a str>,
        Vec<&'a str>,
        Vec<(&'a str, &'a [u8], Option<&'a str>)>,
    ),
    /// A MAME device node as MAME 0.174 writes it: `isdevice="yes"` and a
    /// stray `sampleof` copied from an unrelated machine, with no samples.
    Device(&'a str),
}

fn crc32_hex(bytes: &[u8]) -> String {
    crate::identity_source::hashing::Crc32::of(bytes).to_string()
}

fn dat_xml(entries: &[Dat<'_>]) -> String {
    let games: String = entries
        .iter()
        .map(|entry| match entry {
            Dat::Full(game, rom, bytes) => format!(
                r#"<game name="{game}"><rom name="{rom}" size="{}" sha1="{}"/></game>"#,
                bytes.len(),
                sha1_hex(bytes)
            ),
            Dat::CrcOnly(game, rom, bytes) => format!(
                r#"<game name="{game}"><rom name="{rom}" size="{}" crc="{}"/></game>"#,
                bytes.len(),
                crc32_hex(bytes)
            ),
            Dat::Set(game, roms) => {
                let roms: String = roms
                    .iter()
                    .map(|(rom, bytes)| {
                        format!(
                            r#"<rom name="{rom}" size="{}" sha1="{}"/>"#,
                            bytes.len(),
                            sha1_hex(bytes)
                        )
                    })
                    .collect();
                format!(r#"<game name="{game}">{roms}</game>"#)
            }
            Dat::Machine(machine, cloneof, devices, roms) => {
                let devices: String = devices
                    .iter()
                    .map(|device| format!(r#"<device_ref name="{device}"/>"#))
                    .collect();
                let roms: String = roms
                    .iter()
                    .map(|(rom, bytes, merge)| {
                        let merge = merge.map_or(String::new(), |m| format!(r#" merge="{m}""#));
                        format!(
                            r#"<rom name="{rom}"{merge} size="{}" crc="{}" sha1="{}"/>"#,
                            bytes.len(),
                            crc32_hex(bytes),
                            sha1_hex(bytes)
                        )
                    })
                    .collect();
                let clone = cloneof.map_or(String::new(), |c| format!(r#" cloneof="{c}" romof="{c}""#));
                format!(r#"<machine name="{machine}"{clone}><description>{machine}</description>{roms}{devices}</machine>"#)
            }
            Dat::Device(name) => {
                format!(
                    r#"<machine name="{name}" isdevice="yes" sampleof="005" runnable="no"><description>{name}</description></machine>"#
                )
            }
            Dat::FilenameOnly(game, rom, size) => {
                format!(r#"<game name="{game}"><rom name="{rom}" size="{size}"/></game>"#)
            }
        })
        .collect();
    format!(
        r#"<?xml version="1.0"?><datafile><header><name>Fixture</name><version>20240501</version><author>No-Intro</author></header>{games}</datafile>"#
    )
}

fn write_zip(path: &Path, members: &[(&str, &[u8])]) {
    let mut writer = ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, bytes) in members {
        writer
            .start_file(
                *name,
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
            )
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
}

fn write_7z(path: &Path, members: &[(&str, &[u8])]) {
    let mut writer =
        sevenz_rust2::ArchiveWriter::new(std::fs::File::create(path).unwrap()).unwrap();
    for (name, bytes) in members {
        let mut entry = sevenz_rust2::ArchiveEntry::new();
        entry.name = name.to_string();
        entry.has_stream = true;
        entry.size = bytes.len() as u64;
        writer
            .push_archive_entry(entry, Some(std::io::Cursor::new(*bytes)))
            .unwrap();
    }
    writer.finish().unwrap();
}

#[derive(Clone, Copy)]
enum Format {
    Zip,
    /// A zip named for an arcade machine's shortname, as MAME sets are.
    NamedZip,
    SevenZ,
    Lha,
    Rar,
    RarEncrypted,
}

impl Format {
    fn file_name(self) -> &'static str {
        match self {
            Self::Zip => "Game.zip",
            Self::NamedZip => "pacman.zip",
            Self::SevenZ => "Game.7z",
            Self::Lha => "Game.lha",
            Self::Rar => "Game.rar",
            Self::RarEncrypted => "Encrypted.rar",
        }
    }
    fn write(self, path: &Path, members: &[(&str, &[u8])]) {
        match self {
            Self::Zip | Self::NamedZip => write_zip(path, members),
            Self::SevenZ => write_7z(path, members),
            Self::Lha => write_lha(path, members),
            Self::Rar | Self::RarEncrypted => {
                let fixture = if matches!(self, Self::RarEncrypted) {
                    "test_read_format_rar5_encrypted.rar"
                } else {
                    "test_read_format_rar5_stored.rar"
                };
                std::fs::copy(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("tests/fixtures/rar")
                        .join(fixture),
                    path,
                )
                .unwrap();
            }
        }
    }
}

/// The system the fixture catalogue is configured for, and its games' system:
/// a result is saved only where the catalogue speaks for the game's system
/// (owner policy 2026-11-26). The header ("Fixture") names none itself.
/// SNES, because the scanner itself puts the loose `.sfc` controls there.
const SYSTEM: &str = "SNES";

/// Gives every scanned game without a system the fixture's system, as a
/// folder would: a test may still assign another system over it.
fn classify(database: &mut Database) {
    for archive in database.load_archives().unwrap() {
        if archive.platform.is_none() {
            database
                .assign_platform(archive.id, Some(SYSTEM), "folder_alias")
                .unwrap();
        }
    }
}

struct Fixture {
    root: PathBuf,
    source: PathBuf,
    archive: PathBuf,
    database: Database,
    dat_path: PathBuf,
    /// The system the fixture catalogue is configured for.
    catalogue_system: String,
}

impl Fixture {
    fn new(format: Format, members: &[(&str, &[u8])], dat: &[Dat<'_>]) -> Self {
        Self::build(format, members, dat, true)
    }

    fn build(format: Format, members: &[(&str, &[u8])], dat: &[Dat<'_>], classified: bool) -> Self {
        let root = tempfile::tempdir().unwrap().keep();
        let source = root.join("source");
        std::fs::create_dir_all(&source).unwrap();
        let archive = source.join(format.file_name());
        format.write(&archive, members);
        let dat_path = root.join("fixture.dat");
        std::fs::write(&dat_path, dat_xml(dat)).unwrap();
        let mut database = Database::open_or_create(root.join("library.sqlite3")).unwrap();
        Self::scan_only(&mut database, &source, &root);
        if classified {
            classify(&mut database);
        }
        Self {
            root,
            source,
            archive,
            database,
            dat_path,
            catalogue_system: SYSTEM.to_string(),
        }
    }

    fn scan(database: &mut Database, source: &Path, root: &Path) {
        Self::scan_only(database, source, root);
        classify(database);
    }

    fn scan_only(database: &mut Database, source: &Path, root: &Path) {
        let config = Config {
            configured_source_roots: None,
            source_folders: vec![source.to_path_buf()],
            mount_root: root.join("mount"),
            ratarmount_bin: "ratarmount".to_string(),
            master_rom_root: None,
        };
        scan_and_persist(database, &config, "test").unwrap();
    }

    fn audit(&self) -> DatAuditOutcome {
        run_dat_audit_with_cache(
            &DatAuditRequest {
                source_id: SOURCE_ID.to_string(),
                source_display_name: "No-Intro Test".to_string(),
                dat_path: self.dat_path.clone(),
                dat_kind: DatSourceKind::File,
                scan_root: self.source.clone(),
                limits: DatLimits::default(),
                policy: None,
                platform: Some(self.catalogue_system.clone()),
            },
            &TrustedRoots::none(),
            &AtomicBool::new(false),
            &|_| {},
            AuditCacheConfig::Disabled,
        )
        .unwrap()
    }

    fn archive_id(&self) -> i64 {
        self.database
            .find_archive_id_by_absolute_path(&self.archive)
            .unwrap()
            .expect("library row for the outer archive")
    }

    /// Audit + persist, then the parent archive's stored row (if any).
    fn run(&mut self) -> (DatAuditOutcome, Option<PersistedLibraryDatIdentity>) {
        let outcome = self.audit();
        self.database
            .persist_library_dat_identities_from_audit(&outcome)
            .unwrap();
        let row = self
            .database
            .find_archive_id_by_absolute_path(&self.archive)
            .unwrap()
            .and_then(|id| {
                self.database
                    .library_dat_identity_for_item(id, SOURCE_ID)
                    .unwrap()
            });
        (outcome, row)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// An LHA row may now exist and hold a negative whole-file record, but a member
/// match must never become identity or member provenance.
fn assert_no_member_identity(row: &Option<PersistedLibraryDatIdentity>) {
    if let Some(row) = row {
        assert!(!row.carries_identity(), "{:?}", row.verification_state);
        assert!(row.archive_member.is_none());
    }
}

fn is_verified(row: &Option<PersistedLibraryDatIdentity>) -> bool {
    matches!(
        row.as_ref().map(|row| &row.verification_state),
        Some(DatVerificationState::VerifiedSingleMatch { .. })
    )
}

const GAME: &[u8] = b"game-a rom bytes";
const OTHER: &[u8] = b"game-b rom bytes";

fn assert_verified_parent(row: &PersistedLibraryDatIdentity, game: &str, rom: &str) {
    assert_eq!(
        row.verification_state,
        DatVerificationState::VerifiedSingleMatch {
            algorithm: "SHA-1".to_string()
        }
    );
    assert_eq!(row.source.source_id, SOURCE_ID);
    assert_eq!(row.source.source_revision.as_deref(), Some("20240501"));
    assert_eq!(row.canonical.canonical_dat_name.as_deref(), Some(game));
    assert_eq!(row.canonical.canonical_rom_name.as_deref(), Some(rom));
    assert_eq!(row.hash_evidence.matched_value, Some(sha1_hex(GAME)));
    let member = row.archive_member.as_ref().expect("member provenance");
    assert_eq!(member.member_name, rom);
    assert_eq!(member.algorithm, "SHA-1");
}

fn assert_verified_rar_parent(row: &PersistedLibraryDatIdentity, game: &str, rom: &str) {
    assert_eq!(
        row.verification_state,
        DatVerificationState::VerifiedSingleMatch {
            algorithm: "SHA-1".to_string()
        }
    );
    assert_eq!(row.source.source_id, SOURCE_ID);
    assert_eq!(row.source.source_revision.as_deref(), Some("20240501"));
    assert_eq!(row.canonical.canonical_dat_name.as_deref(), Some(game));
    assert_eq!(row.canonical.canonical_rom_name.as_deref(), Some(rom));
    assert_eq!(row.hash_evidence.matched_value, Some(sha1_hex(RAR_BYTES)));
    let member = row.archive_member.as_ref().expect("RAR member provenance");
    assert_eq!(member.member_name, "helloworld.txt");
    assert_eq!(member.archive_format, "rar");
    assert_eq!(member.algorithm, "SHA-1");
}

// ---- one exact member --------------------------------------------------

fn one_exact(format: Format) {
    let mut fx = Fixture::new(
        format,
        &[("Game A.sfc", GAME)],
        &[Dat::Full("Game A (USA)", "Game A.sfc", GAME)],
    );
    let before = std::fs::read(&fx.archive).unwrap();
    let (outcome, row) = fx.run();
    assert_eq!(outcome.archives.len(), 1);
    assert_verified_parent(&row.expect("parent row"), "Game A (USA)", "Game A.sfc");
    // Safety: archive untouched, nothing extracted beside it.
    assert_eq!(std::fs::read(&fx.archive).unwrap(), before);
    assert_eq!(std::fs::read_dir(&fx.source).unwrap().count(), 1);
}

#[test]
fn zip_one_exact_member_verifies_the_parent() {
    one_exact(Format::Zip);
}

#[test]
fn sevenz_one_exact_member_verifies_the_parent() {
    one_exact(Format::SevenZ);
}

const RAR_BYTES: &[u8] = b"hello libarchive test suite!\n";

#[test]
fn rar_exact_checksum_with_matching_name_verifies_parent() {
    let mut fx = Fixture::new(
        Format::Rar,
        &[],
        &[Dat::Full("RAR Game", "helloworld.txt", RAR_BYTES)],
    );
    let before = std::fs::read(&fx.archive).unwrap();
    let (outcome, row) = fx.run();
    let row = row.expect("RAR parent identity");
    assert_verified_rar_parent(&row, "RAR Game", "helloworld.txt");
    assert_eq!(
        row.audited_hashes.sha1.as_deref(),
        Some(sha1_hex(&before).as_str())
    );
    assert_eq!(std::fs::read(&fx.archive).unwrap(), before);
    assert!(outcome.archives[0].outer_identity.is_some());
}

#[test]
fn rar_exact_checksum_outranks_different_member_name() {
    let mut fx = Fixture::new(
        Format::Rar,
        &[],
        &[Dat::Full("RAR Game", "Different DAT Name.rom", RAR_BYTES)],
    );
    let (_, row) = fx.run();
    assert_verified_rar_parent(
        &row.expect("checksum is authoritative"),
        "RAR Game",
        "Different DAT Name.rom",
    );
}

#[test]
fn rar_filename_match_with_wrong_checksum_does_not_verify() {
    let mut fx = Fixture::new(
        Format::Rar,
        &[],
        &[Dat::Full("RAR Game", "helloworld.txt", b"different bytes")],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

#[test]
fn rar_filename_only_dat_entry_does_not_verify() {
    let mut fx = Fixture::new(
        Format::Rar,
        &[],
        &[Dat::FilenameOnly(
            "RAR Game",
            "helloworld.txt",
            RAR_BYTES.len(),
        )],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

#[test]
fn rar_probable_and_no_match_evidence_do_not_verify() {
    for dat in [
        Dat::CrcOnly("RAR Game", "helloworld.txt", RAR_BYTES),
        Dat::Full("Other Game", "other.rom", b"unrelated"),
    ] {
        let mut fx = Fixture::new(Format::Rar, &[], &[dat]);
        let (_, row) = fx.run();
        assert!(!is_verified(&row));
    }
}

#[test]
fn rar_conflicting_exact_identities_do_not_verify() {
    let mut fx = Fixture::new(
        Format::Rar,
        &[],
        &[
            Dat::Full("RAR Game A", "helloworld.txt", RAR_BYTES),
            Dat::Full("RAR Game B", "helloworld.txt", RAR_BYTES),
        ],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

#[test]
fn rar_encrypted_member_never_verifies_parent() {
    let mut fx = Fixture::new(
        Format::RarEncrypted,
        &[],
        &[Dat::Full("RAR Game", "helloworld.txt", RAR_BYTES)],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

#[test]
fn rar_corrupt_backend_read_never_verifies_parent() {
    let mut fx = Fixture::new(
        Format::Rar,
        &[],
        &[Dat::Full("RAR Game", "helloworld.txt", RAR_BYTES)],
    );
    std::fs::write(&fx.archive, b"not a RAR archive").unwrap();
    Fixture::scan(&mut fx.database, &fx.source.clone(), &fx.root.clone());
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

// ---- ancillary members -------------------------------------------------

fn ancillary(format: Format) {
    let mut fx = Fixture::new(
        format,
        &[("Game A.sfc", GAME), ("readme.txt", b"hello")],
        &[Dat::Full("Game A (USA)", "Game A.sfc", GAME)],
    );
    let (_, row) = fx.run();
    assert_verified_parent(&row.unwrap(), "Game A (USA)", "Game A.sfc");
}

#[test]
fn zip_ancillary_text_member_is_tolerated() {
    ancillary(Format::Zip);
}

#[test]
fn sevenz_ancillary_text_member_is_tolerated() {
    ancillary(Format::SevenZ);
}

// ---- must NOT verify ---------------------------------------------------

fn two_different_games(format: Format) {
    let mut fx = Fixture::new(
        format,
        &[("Game A.sfc", GAME), ("Game B.sfc", OTHER)],
        &[
            Dat::Full("Game A (USA)", "Game A.sfc", GAME),
            Dat::Full("Game B (USA)", "Game B.sfc", OTHER),
        ],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row), "collection must not verify as one game");
}

#[test]
fn zip_two_different_exact_games_are_not_verified() {
    two_different_games(Format::Zip);
}

#[test]
fn sevenz_two_different_exact_games_are_not_verified() {
    two_different_games(Format::SevenZ);
}

#[test]
fn unknown_second_rom_member_is_not_treated_as_ancillary() {
    let mut fx = Fixture::new(
        Format::Zip,
        &[("Game A.sfc", GAME), ("Mystery.sfc", OTHER)],
        &[Dat::Full("Game A (USA)", "Game A.sfc", GAME)],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

fn weak(format: Format) {
    let mut fx = Fixture::new(
        format,
        &[("Game A.sfc", GAME)],
        &[Dat::CrcOnly("Game A (USA)", "Game A.sfc", GAME)],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row), "CRC-only member match is probable");
}

#[test]
fn zip_probable_member_is_not_verified() {
    weak(Format::Zip);
}

#[test]
fn sevenz_probable_member_is_not_verified() {
    weak(Format::SevenZ);
}

#[test]
fn zip_ambiguous_member_is_not_verified() {
    let mut fx = Fixture::new(
        Format::Zip,
        &[("Game A.sfc", GAME)],
        &[
            Dat::Full("Game A (USA)", "Game A.sfc", GAME),
            Dat::Full("Game A (Europe)", "Game A.sfc", GAME),
        ],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

#[test]
fn zip_no_dat_match_is_not_verified() {
    let mut fx = Fixture::new(
        Format::Zip,
        &[("Game A.sfc", GAME)],
        &[Dat::Full("Other (USA)", "Other.sfc", OTHER)],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

#[test]
fn corrupt_zip_fails_safely() {
    let mut fx = Fixture::new(
        Format::Zip,
        &[("Game A.sfc", GAME)],
        &[Dat::Full("Game A (USA)", "Game A.sfc", GAME)],
    );
    std::fs::write(&fx.archive, b"PK\x03\x04 definitely not a zip").unwrap();
    Fixture::scan(&mut fx.database, &fx.source.clone(), &fx.root.clone());
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

#[test]
fn zip_with_traversal_member_name_is_not_verified() {
    let mut fx = Fixture::new(
        Format::Zip,
        &[("../Game A.sfc", GAME)],
        &[Dat::Full("Game A (USA)", "Game A.sfc", GAME)],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

#[test]
fn nested_archive_member_is_not_verified() {
    let mut fx = Fixture::new(
        Format::Zip,
        &[("Game A.sfc", GAME), ("inner.zip", b"PK nested")],
        &[Dat::Full("Game A (USA)", "Game A.sfc", GAME)],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

// ---- freshness ----------------------------------------------------------

fn changed_archive_is_stale(format: Format) {
    let (members, dat) = if matches!(format, Format::Rar) {
        (
            &[][..],
            vec![Dat::Full("RAR Game", "helloworld.txt", RAR_BYTES)],
        )
    } else {
        (
            &[(&"Game A.sfc"[..], GAME)][..],
            vec![Dat::Full("Game A (USA)", "Game A.sfc", GAME)],
        )
    };
    let mut fx = Fixture::new(format, members, &dat);
    let (first, row) = fx.run();
    let row = row.expect("verified");
    assert!(is_verified(&Some(row.clone())));
    let id = fx.archive_id();

    // Replace the container's contents; the library now knows new hashes.
    if matches!(format, Format::Rar) {
        let mut bytes = std::fs::read(&fx.archive).unwrap();
        let offset = bytes
            .windows(RAR_BYTES.len())
            .position(|window| window == RAR_BYTES)
            .unwrap();
        bytes[offset] ^= 1;
        std::fs::write(&fx.archive, bytes).unwrap();
    } else {
        format.write(&fx.archive, &[("Game A.sfc", b"tampered bytes")]);
    }
    let after = fx.audit();
    let current = |outcome: &DatAuditOutcome| {
        let hashes = &outcome.known_hashes[&fx.archive.display().to_string()];
        LibraryItemHashes {
            size_bytes: hashes.size_bytes,
            crc32: hashes.crc32.clone(),
            md5: hashes.md5.clone(),
            sha1: hashes.sha1.clone(),
            sha256: hashes.sha256.clone(),
        }
    };
    // Unchanged container: current. Changed container: the stored identity
    // must not be accepted as current.
    let context = SourceFreshnessContext {
        current_source_revision: Some("20240501"),
        source_available: true,
        revision_marked_stale: false,
    };
    assert_eq!(
        row.reconstruct_summary(Some(&current(&first)), context)
            .provenance_freshness,
        DatProvenanceFreshness::Current
    );
    assert_eq!(
        row.reconstruct_summary(Some(&current(&after)), context)
            .provenance_freshness,
        DatProvenanceFreshness::Stale
    );

    // A DAT revision bump marks the compressed identity stale like any other.
    fx.database
        .mark_library_dat_identity_stale_for_source_revision(SOURCE_ID, Some("20250101"))
        .unwrap();
    let summary = fx
        .database
        .library_dat_identity_summary_for_item(id, SOURCE_ID, Some(&current(&first)), None, true)
        .unwrap()
        .unwrap();
    assert_eq!(summary.provenance_freshness, DatProvenanceFreshness::Stale);

    // A failed member re-read need not erase historical evidence, but the
    // changed outer hash makes that stored verification stale at query time.
    let refreshed = fx
        .database
        .library_dat_identity_summary_for_item(id, SOURCE_ID, Some(&current(&after)), None, true)
        .unwrap()
        .unwrap();
    assert_eq!(
        refreshed.provenance_freshness,
        DatProvenanceFreshness::Stale
    );
}

#[test]
fn zip_changed_archive_does_not_stay_current() {
    changed_archive_is_stale(Format::Zip);
}

#[test]
fn sevenz_changed_archive_does_not_stay_current() {
    changed_archive_is_stale(Format::SevenZ);
}

#[test]
fn rar_changed_archive_does_not_stay_current() {
    changed_archive_is_stale(Format::Rar);
}

#[test]
fn sevenz_conflicting_and_weak_members_are_not_verified() {
    let mut fx = Fixture::new(
        Format::SevenZ,
        &[("Game A.sfc", GAME), ("Game B.sfc", OTHER)],
        &[
            Dat::Full("Game A (USA)", "Game A.sfc", GAME),
            Dat::CrcOnly("Game B (USA)", "Game B.sfc", OTHER),
        ],
    );
    let (_, row) = fx.run();
    assert!(
        !is_verified(&row),
        "exact + probable members stay unverified"
    );
}

// Stored level-0 fixture writer; no new production parser or extraction path.
fn write_lha(path: &Path, members: &[(&str, &[u8])]) {
    let mut archive = Vec::new();
    for (name, payload) in members {
        assert!(name.len() + 23 <= 255);
        let mut crc = 0_u16;
        for byte in *payload {
            crc ^= u16::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xa001
                } else {
                    crc >> 1
                };
            }
        }
        let mut header = vec![(name.len() + 23) as u8, 0];
        header.extend_from_slice(b"-lh0-");
        header.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        header.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        header.extend_from_slice(&0_u32.to_le_bytes());
        header.extend_from_slice(&[0x20, 0, name.len() as u8]);
        header.extend_from_slice(name.as_bytes());
        header.extend_from_slice(&crc.to_le_bytes());
        header.push(0);
        header[1] = header[2..]
            .iter()
            .fold(0_u8, |sum, byte| sum.wrapping_add(*byte));
        archive.extend_from_slice(&header);
        archive.extend_from_slice(payload);
    }
    archive.push(0);
    std::fs::write(path, archive).unwrap();
}

#[test]
fn rar_parent_projection_and_lha_disabled_production_baseline() {
    if !external_readers_available() {
        return;
    }
    // The checked-in stored RAR fixture contains these exact deterministic bytes.
    let rar_bytes = b"hello libarchive test suite!\n";
    for (format, name, bytes) in [
        (Format::Rar, "helloworld.txt", rar_bytes.as_slice()),
        (Format::Lha, "Game.rom", GAME),
    ] {
        let mut fx = Fixture::new(
            format,
            &[(name, bytes)],
            &[Dat::Full("Game A", name, bytes)],
        );
        let before = std::fs::read(&fx.archive).unwrap();
        let (outcome, row) = fx.run();
        eprintln!(
            "BASELINE {} outer={:?} member={:?} completion={:?} parent_id={:?} identity={:?}",
            fx.archive.display(),
            outcome.report.entries.first().map(|entry| &entry.verdict),
            outcome.archives[0].members,
            outcome.archives[0].completion,
            fx.database
                .find_archive_id_by_absolute_path(&fx.archive)
                .unwrap(),
            row
        );
        assert!(matches!(
            outcome.archives[0].members[0].verdict,
            Some(crate::dat::audit::AuditVerdict::Exact { .. })
        ));
        if matches!(format, Format::Rar) {
            assert_verified_rar_parent(row.as_ref().unwrap(), "Game A", name);
            assert!(outcome.archives[0].outer_identity.is_some());
        } else {
            assert!(!is_verified(&row), "LHA projection remains disabled");
        }
        assert_eq!(std::fs::read(&fx.archive).unwrap(), before);
        assert_eq!(std::fs::read_dir(&fx.source).unwrap().count(), 1);
    }
}

#[test]
fn rar_checksum_match_with_different_name_reaches_parent_projection() {
    if !external_readers_available() {
        return;
    }
    let bytes = b"hello libarchive test suite!\n";
    let mut fx = Fixture::new(
        Format::Rar,
        &[],
        &[Dat::Full("Game A", "renamed.rom", bytes)],
    );
    let (outcome, row) = fx.run();
    let member = &outcome.archives[0].members[0];
    assert_eq!(member.evidence.member_name_display, "helloworld.txt");
    assert_eq!(
        member.evidence.status,
        crate::dat::archive::ArchiveMemberStatus::HashComplete
    );
    assert!(member.evidence.hashes.is_some());
    assert!(matches!(
        member.verdict,
        Some(crate::dat::audit::AuditVerdict::Exact { .. })
    ));
    assert_verified_rar_parent(row.as_ref().unwrap(), "Game A", "renamed.rom");
}

#[test]
fn lha_unix_symlink_is_refused_as_authoritative_member_evidence() {
    if !external_readers_available() {
        return;
    }
    // Level-0 Unix extended header: host U, minor version, mtime, mode,
    // uid, gid. LHA symlink names use "name|target". Independent read-only
    // libarchive inspection of this fixture reports S_IFLNK, target "target";
    // 7-Zip 23.01 instead reports Folder=-, Host OS=MS-DOS, no link/type facts
    // and streams the link text. The raw-header classifier now proves the
    // type, so the member must never become authoritative ROM evidence.
    let name = "Game.rom|target";
    let mut fx = Fixture::new(
        Format::Lha,
        &[(name, GAME)],
        &[Dat::Full("Game A", name, GAME)],
    );
    let bytes = std::fs::read(&fx.archive).unwrap();
    let header_end = 2 + usize::from(bytes[0]);
    let mut header = bytes[..header_end].to_vec();
    *header.last_mut().unwrap() = b'U';
    header.push(0); // Unix minor version
    header.extend_from_slice(&0_u32.to_le_bytes());
    header.extend_from_slice(&0o120777_u16.to_le_bytes());
    header.extend_from_slice(&0_u16.to_le_bytes());
    header.extend_from_slice(&0_u16.to_le_bytes());
    header[0] = (header.len() - 2) as u8;
    header[1] = header[2..]
        .iter()
        .fold(0_u8, |sum, byte| sum.wrapping_add(*byte));
    header.extend_from_slice(&bytes[header_end..]);
    std::fs::write(&fx.archive, &header).unwrap();
    let (outcome, row) = fx.run();
    eprintln!(
        "LHA SPECIAL ENTRY member={:?} completion={:?} parent_id={:?} identity={:?}",
        outcome.archives[0].members,
        outcome.archives[0].completion,
        fx.database
            .find_archive_id_by_absolute_path(&fx.archive)
            .unwrap(),
        row
    );
    let member = &outcome.archives[0].members[0];
    assert!(matches!(
        member.evidence.status,
        crate::dat::archive::ArchiveMemberStatus::NotVerified {
            reason: "LHA symbolic-link member"
        }
    ));
    assert!(member.evidence.hashes.is_none());
    assert!(member.verdict.is_none());
    assert!(member.matched_refs.is_empty());
    assert!(!is_verified(&row));
    assert_no_member_identity(&row);
    assert_eq!(std::fs::read(&fx.archive).unwrap(), header);
    assert_eq!(std::fs::read_dir(&fx.source).unwrap().count(), 1);
}

/// Amiga Lha 40.x writes links as `-lhd-` + extended header 0x60/0x61 (see
/// `dat::archive::lha_header`).  Even a link whose stored bytes equal the DAT
/// ROM must never become verified identity.
#[test]
fn lha_amiga_links_are_never_authoritative_rom_evidence() {
    use crate::dat::archive::lha_header::fixtures::{Entry, archive};
    if !external_readers_available() {
        return;
    }
    for marker in [0x60_u8, 0x61] {
        for disguised in [false, true] {
            let mut fx = Fixture::new(
                Format::Lha,
                &[("Game.rom", GAME)],
                &[Dat::Full("Game A", "Game.rom", GAME)],
            );
            let mut link = Entry::amiga_link("Game.rom", marker, "Other.rom").level(1);
            if disguised {
                // Ordinary method carrying exactly the DAT's ROM bytes.
                link.method = *b"-lh0-";
                link.payload = GAME.to_vec();
            }
            let bytes = archive(&[link]);
            std::fs::write(&fx.archive, &bytes).unwrap();
            let (outcome, row) = fx.run();
            let member = &outcome.archives[0].members[0];
            assert!(
                matches!(
                    member.evidence.status,
                    crate::dat::archive::ArchiveMemberStatus::NotVerified { .. }
                ),
                "marker {marker:#x} disguised={disguised}: {:?}",
                member.evidence.status
            );
            assert!(member.evidence.hashes.is_none());
            assert!(member.verdict.is_none());
            assert!(!is_verified(&row));
            assert_no_member_identity(&row);
            assert_eq!(std::fs::read(&fx.archive).unwrap(), bytes);
            assert_eq!(std::fs::read_dir(&fx.source).unwrap().count(), 1);
        }
    }
}

fn external_readers_available() -> bool {
    let timeout = std::time::Duration::from_secs(10);
    let available = crate::dat::archive::rar::RarProvider::discover(timeout).is_ok()
        && crate::dat::archive::lha::LhaProvider::discover(timeout).is_ok();
    if !available {
        eprintln!("RAR/LHA production audit proof skipped: capable optional 7-Zip unavailable");
    }
    available
}

// ---------------------------------------------------------------------------
// LHA/LZH are catalogued library rows (one `ArchiveKind::Lha` each), but parent
// identity projection stays DISABLED. Enabling it is a separate, deliberate step.
// ---------------------------------------------------------------------------

/// The projection of an otherwise perfect LHA audit: member exact, pass complete.
fn parent_member_for(outcome: &DatAuditOutcome) -> Option<String> {
    super::parent_representative_member(outcome, &outcome.archives[0])
        .map(|member| member.evidence.member_name_display.clone())
}

#[test]
fn lha_is_catalogued_but_parent_projection_stays_disabled() {
    if !external_readers_available() {
        return;
    }
    assert_eq!(
        crate::archive_kind(Path::new("Game.lha")),
        Some(crate::ArchiveKind::Lha)
    );
    assert_eq!(
        crate::archive_kind(Path::new("Game.lzh")),
        Some(crate::ArchiveKind::Lha)
    );
    let mut fx = Fixture::new(
        Format::Lha,
        &[("Game.rom", GAME)],
        &[Dat::Full("Game A", "Game.rom", GAME)],
    );
    // The scan in `Fixture::new` now gives the LHA a library row.
    assert!(
        fx.database
            .find_archive_id_by_absolute_path(&fx.archive)
            .unwrap()
            .is_some()
    );
    let (outcome, row) = fx.run();
    // Member evidence is exact and the pass complete ...
    assert!(matches!(
        outcome.archives[0].members[0].verdict,
        Some(crate::dat::audit::AuditVerdict::Exact { .. })
    ));
    assert!(outcome.archives[0].outer_identity.is_some());
    // ... yet the gate (zip | 7z | rar) excludes it: no parent member, no identity.
    assert_eq!(parent_member_for(&outcome), None);
    assert!(!is_verified(&row));
    assert_no_member_identity(&row);
    // The same shape for ZIP is still projected (existing behaviour unchanged).
    let mut zip = Fixture::new(
        Format::Zip,
        &[("Game A.sfc", GAME)],
        &[Dat::Full("Game A (USA)", "Game A.sfc", GAME)],
    );
    let (zip_outcome, zip_row) = zip.run();
    assert!(parent_member_for(&zip_outcome).is_some());
    assert!(is_verified(&zip_row));
}

/// Temporary-library production probe: scan one `.lha` and one `.lzh`, reload
/// the database, audit, persist. Each file has exactly one catalogue row that
/// survives reload, and no verified identity is projected for either.
#[test]
fn lha_and_lzh_are_catalogued_reloaded_and_audited_without_projected_identity() {
    if !external_readers_available() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    std::fs::create_dir_all(&source).unwrap();
    let lha = source.join("Game.lha");
    let lzh = source.join("Other.lzh");
    write_lha(&lha, &[("Game.rom", GAME)]);
    write_lha(&lzh, &[("Other.rom", OTHER)]);
    let dat_path = root.path().join("fixture.dat");
    std::fs::write(
        &dat_path,
        dat_xml(&[
            Dat::Full("Game A", "Game.rom", GAME),
            Dat::Full("Game B", "Other.rom", OTHER),
        ]),
    )
    .unwrap();
    let db_path = root.path().join("library.sqlite3");
    {
        let mut database = Database::open_or_create(&db_path).unwrap();
        Fixture::scan(&mut database, &source, root.path());
    }
    // Reload from disk.
    let mut database = Database::open_or_create(&db_path).unwrap();
    let rows = database.load_archives().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.archive_kind == "lha"));
    let ids: Vec<i64> = [&lha, &lzh]
        .iter()
        .map(|path| {
            database
                .find_archive_id_by_absolute_path(path)
                .unwrap()
                .expect("one row")
        })
        .collect();

    let outcome = run_dat_audit_with_cache(
        &DatAuditRequest {
            source_id: SOURCE_ID.to_string(),
            source_display_name: "No-Intro Test".to_string(),
            dat_path,
            dat_kind: DatSourceKind::File,
            scan_root: source.clone(),
            limits: DatLimits::default(),
            policy: None,
            platform: Some(SYSTEM.to_string()),
        },
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        &|_| {},
        AuditCacheConfig::Disabled,
    )
    .unwrap();
    assert_eq!(outcome.archives.len(), 2);
    for archive in &outcome.archives {
        assert_eq!(archive.format, "lha");
        assert!(archive.outer_identity.is_some());
        assert!(super::parent_representative_member(&outcome, archive).is_none());
    }
    database
        .persist_library_dat_identities_from_audit(&outcome)
        .unwrap();
    for id in ids {
        // A negative whole-file record may exist; no identity, no member provenance.
        assert_no_member_identity(
            &database
                .library_dat_identity_for_item(id, SOURCE_ID)
                .unwrap(),
        );
    }
    assert_eq!(
        database.load_archives().unwrap().len(),
        2,
        "no duplicate rows after audit"
    );
}

/// Pins what a catalogued LHA row stores today, so any change is deliberate:
/// a member-only DAT stores no identity and no member provenance (and, for an
/// item with no platform, no negative row at all), while a DAT
/// that lists the `.lha` FILE itself is ordinary whole-file evidence (the existing
/// loose-file path), recorded without any archive-member projection.
#[test]
fn lha_row_stores_whole_file_evidence_only_never_member_projection() {
    if !external_readers_available() {
        return;
    }
    let mut fx = Fixture::new(
        Format::Lha,
        &[("Game.rom", GAME)],
        &[Dat::Full("Game A", "Game.rom", GAME)],
    );
    let (_, member_row) = fx.run();
    // The fixture catalogue's header ("Fixture") names no system, so its
    // "not in this catalogue" is not evidence about the game and no negative
    // row is saved
    // (`negative_dat_result_applies`); nothing else may be stored either.
    assert!(member_row.is_none(), "{member_row:?}");
    assert_no_member_identity(&member_row);

    let bytes = std::fs::read(&fx.archive).unwrap();
    std::fs::write(
        &fx.dat_path,
        dat_xml(&[Dat::Full("Whole Pkg", "Game.lha", &bytes)]),
    )
    .unwrap();
    let (_, whole_row) = fx.run();
    let whole_row = whole_row.expect("whole-file record");
    assert!(
        whole_row.archive_member.is_none(),
        "whole-file, never a member projection"
    );
    assert_eq!(
        whole_row.canonical.canonical_dat_name.as_deref(),
        Some("Whole Pkg")
    );
}

// ---------------------------------------------------------------------------
// Whole-file LHA authority. "Exact archive bytes" and "safe, complete archive
// understanding" are separate facts: a DAT that lists the `.lha` file itself
// gives an authoritative whole-file result only when the bounded LHA pass
// accounts for the package (`audit_run::lha_package_is_accounted_for`).
// ---------------------------------------------------------------------------

use crate::dat::archive::lha_header::fixtures::{Entry, archive as lha_archive};
use crate::dat::archive::{ArchiveMemberStatus, ArchivePassCompletion};
use crate::dat::audit::AuditVerdict;

struct WholeFile {
    root: PathBuf,
    source: PathBuf,
    path: PathBuf,
    db_path: PathBuf,
    dat_path: PathBuf,
    database: Database,
}

impl Drop for WholeFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl WholeFile {
    /// `name` holds `bytes`; the DAT lists exactly those bytes as one ROM.
    fn new(name: &str, bytes: &[u8]) -> Self {
        let root = tempfile::tempdir().unwrap().keep();
        let source = root.join("source");
        std::fs::create_dir_all(&source).unwrap();
        let path = source.join(name);
        std::fs::write(&path, bytes).unwrap();
        let dat_path = root.join("fixture.dat");
        std::fs::write(&dat_path, dat_xml(&[Dat::Full("Whole Pkg", name, bytes)])).unwrap();
        let db_path = root.join("library.sqlite3");
        let mut database = Database::open_or_create(&db_path).unwrap();
        Fixture::scan(&mut database, &source, &root);
        Self {
            root,
            source,
            path,
            db_path,
            dat_path,
            database,
        }
    }

    fn audit(&self) -> DatAuditOutcome {
        run_dat_audit_with_cache(
            &DatAuditRequest {
                source_id: SOURCE_ID.to_string(),
                source_display_name: "No-Intro Test".to_string(),
                dat_path: self.dat_path.clone(),
                dat_kind: DatSourceKind::File,
                scan_root: self.source.clone(),
                limits: DatLimits::default(),
                policy: None,
                platform: Some(SYSTEM.to_string()),
            },
            &TrustedRoots::none(),
            &AtomicBool::new(false),
            &|_| {},
            AuditCacheConfig::Disabled,
        )
        .unwrap()
    }

    fn id(&self) -> i64 {
        self.database
            .find_archive_id_by_absolute_path(&self.path)
            .unwrap()
            .expect("catalogue row")
    }

    /// Audit + persist; the report verdict for the file and its stored row.
    fn run(
        &mut self,
    ) -> (
        DatAuditOutcome,
        AuditVerdict,
        Option<PersistedLibraryDatIdentity>,
    ) {
        let outcome = self.audit();
        self.database
            .persist_library_dat_identities_from_audit(&outcome)
            .unwrap();
        let verdict = outcome.report.entries[0].verdict.clone();
        let row = self.row();
        (outcome, verdict, row)
    }

    fn row(&self) -> Option<PersistedLibraryDatIdentity> {
        self.database
            .library_dat_identity_for_item(self.id(), SOURCE_ID)
            .unwrap()
    }

    fn reload_row(&self) -> Option<PersistedLibraryDatIdentity> {
        let database = Database::open_or_create(&self.db_path).unwrap();
        let id = database
            .find_archive_id_by_absolute_path(&self.path)
            .unwrap()
            .unwrap();
        database
            .library_dat_identity_for_item(id, SOURCE_ID)
            .unwrap()
    }
}

fn is_exact(verdict: &AuditVerdict) -> bool {
    matches!(verdict, AuditVerdict::Exact { .. })
}

fn safe_lha() -> Vec<u8> {
    lha_archive(&[Entry::unix("Game.rom", GAME, 0o100644).level(1)])
}

#[test]
fn whole_file_exact_lha_and_lzh_stay_authoritative_when_the_package_is_accounted_for() {
    if !external_readers_available() {
        return;
    }
    for name in ["Pkg.lha", "Pkg.lzh", "PKG.LHA"] {
        let mut wf = WholeFile::new(name, &safe_lha());
        let (outcome, verdict, row) = wf.run();
        assert!(is_exact(&verdict), "{name}: {verdict:?}");
        assert!(matches!(
            outcome.archives[0].completion,
            ArchivePassCompletion::Complete
        ));
        let row = row.expect("whole-file record");
        assert_eq!(
            row.verification_state,
            DatVerificationState::VerifiedSingleMatch {
                algorithm: "SHA-1".to_string()
            },
            "{name}"
        );
        // Whole-file, never a member projection.
        assert!(row.archive_member.is_none(), "{name}");
        // Persist + reload: still authoritative.
        let reloaded = wf.reload_row().expect("reloaded");
        assert!(matches!(
            reloaded.verification_state,
            DatVerificationState::VerifiedSingleMatch { .. }
        ));
        assert!(reloaded.archive_member.is_none());
    }
}

#[test]
fn whole_file_exact_lha_is_not_authoritative_when_the_package_is_not_accounted_for() {
    if !external_readers_available() {
        return;
    }
    let good = safe_lha();
    let mut link = Entry::amiga_link("Game.rom", 0x61, "Other.rom").level(1);
    link.method = *b"-lh0-";
    link.payload = GAME.to_vec();
    let mut unknown_header = Entry::amiga("Game.rom", GAME).level(1);
    unknown_header
        .extra_extended
        .push((0x62, b"future link kind".to_vec()));
    let mut declared_crc = Entry::unix("Game.rom", GAME, 0o100644).level(1);
    declared_crc.declared_crc = Some(0x1234);
    let mut method = Entry::unix("Game.rom", GAME, 0o100644).level(1);
    method.method = *b"-lz9-";
    let mut tampered = good.clone();
    let last = tampered.len() - 2;
    tampered[last] ^= 0x55;

    let cases: Vec<(&str, Vec<u8>)> = vec![
        // Pass cannot start: malformed, truncated, unsupported, refused layouts.
        ("truncated", good[..good.len() - 3].to_vec()),
        ("truncated header", good[..12].to_vec()),
        (
            "level 3 (7-Zip cannot open)",
            lha_archive(&[Entry::unix("Game.rom", GAME, 0o100644).level(3)]),
        ),
        (
            "directory entry",
            lha_archive(&[
                Entry::directory("Game").level(1),
                Entry::unix("Game/Game.rom", GAME, 0o100644).level(1),
            ]),
        ),
        (
            "duplicate path",
            lha_archive(&[
                Entry::file("Game.rom", GAME),
                Entry::file("Game.rom", OTHER),
            ]),
        ),
        ("unsupported method", lha_archive(&[method])),
        // Pass completes but a member is one the LHA policy refuses.
        ("amiga soft link disguised as a file", lha_archive(&[link])),
        (
            "unix symlink",
            lha_archive(&[Entry::unix("Game.rom", GAME, 0o120777).level(1)]),
        ),
        (
            "fifo",
            lha_archive(&[Entry::unix("Game.rom", GAME, 0o010644).level(1)]),
        ),
        ("unknown extended header", lha_archive(&[unknown_header])),
        (
            "unsafe path",
            lha_archive(&[Entry::unix("../Game.rom", GAME, 0o100644)]),
        ),
        ("payload CRC mismatch", tampered),
        ("declared CRC mismatch", lha_archive(&[declared_crc])),
    ];
    for (label, bytes) in cases {
        let mut wf = WholeFile::new("Pkg.lha", &bytes);
        let (outcome, verdict, row) = wf.run();
        // Evidence is not thrown away: the outer hashes stay as the baseline ...
        let hashes = &outcome.known_hashes[&wf.path.display().to_string()];
        assert_eq!(
            hashes.sha1.as_deref(),
            Some(sha1_hex(&bytes).as_str()),
            "{label}"
        );
        // ... but the whole-file match is no longer authoritative.
        assert!(!is_exact(&verdict), "{label}: {verdict:?}");
        assert_eq!(verdict, AuditVerdict::NoUsableEvidence, "{label}");
        assert!(!is_verified(&row), "{label}");
        assert_no_member_identity(&row);
        // The reason stays visible and the contents are not claimed member-verified.
        let archive = &outcome.archives[0];
        assert!(
            !matches!(archive.completion, ArchivePassCompletion::Complete)
                || archive.members.iter().any(|m| matches!(
                    m.evidence.status,
                    ArchiveMemberStatus::NotVerified { .. }
                        | ArchiveMemberStatus::Corrupt { .. }
                        | ArchiveMemberStatus::UnsupportedCodec { .. }
                        | ArchiveMemberStatus::RefusedLimits { .. }
                )),
            "{label}: no visible reason"
        );
        // Reload does not turn it authoritative either.
        assert!(!is_verified(&wf.reload_row()), "{label}");
        // Archive bytes untouched, nothing extracted.
        assert_eq!(std::fs::read(&wf.path).unwrap(), bytes, "{label}");
        assert_eq!(std::fs::read_dir(&wf.source).unwrap().count(), 1, "{label}");
        assert_eq!(outcome.report.summary.exact, 0, "{label}");
    }
}

#[test]
fn whole_file_lha_authority_follows_the_dat_revision_freshness_rules() {
    if !external_readers_available() {
        return;
    }
    let mut wf = WholeFile::new("Pkg.lha", &safe_lha());
    let (outcome, _verdict, row) = wf.run();
    assert!(is_verified(&row));
    let id = wf.id();
    let current = |outcome: &DatAuditOutcome| {
        let hashes = &outcome.known_hashes[&wf.path.display().to_string()];
        LibraryItemHashes {
            size_bytes: hashes.size_bytes,
            crc32: hashes.crc32.clone(),
            md5: hashes.md5.clone(),
            sha1: hashes.sha1.clone(),
            sha256: hashes.sha256.clone(),
        }
    };
    let summary = wf
        .database
        .library_dat_identity_summary_for_item(id, SOURCE_ID, Some(&current(&outcome)), None, true)
        .unwrap()
        .unwrap();
    assert_eq!(
        summary.provenance_freshness,
        DatProvenanceFreshness::Current
    );
    // A DAT revision bump makes it stale like any other identity.
    wf.database
        .mark_library_dat_identity_stale_for_source_revision(SOURCE_ID, Some("20250101"))
        .unwrap();
    let summary = wf
        .database
        .library_dat_identity_summary_for_item(id, SOURCE_ID, Some(&current(&outcome)), None, true)
        .unwrap()
        .unwrap();
    assert_eq!(summary.provenance_freshness, DatProvenanceFreshness::Stale);
    // Replacing the archive at the same path changes the baseline hash: stale.
    std::fs::write(
        &wf.path,
        lha_archive(&[Entry::unix("Game.rom", b"different", 0o100644).level(1)]),
    )
    .unwrap();
    let after = wf.audit();
    assert_ne!(current(&after).sha1, current(&outcome).sha1);
    let stale = wf
        .database
        .library_dat_identity_summary_for_item(id, SOURCE_ID, Some(&current(&after)), None, true)
        .unwrap()
        .unwrap();
    assert_eq!(stale.provenance_freshness, DatProvenanceFreshness::Stale);
}

#[test]
fn whole_file_controls_for_zip_7z_and_loose_files_are_unchanged() {
    // Loose file: exact whole-file stays authoritative.
    let mut loose = WholeFile::new("Game.sfc", b"loose rom bytes");
    let (_, verdict, row) = loose.run();
    assert!(is_exact(&verdict));
    assert!(is_verified(&row));
    // ZIP and 7z outer files keep their existing whole-file behaviour.
    for (name, writer) in [
        ("Game.zip", Format::Zip as u8),
        ("Game.7z", Format::SevenZ as u8),
    ] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(name);
        let format = if writer == Format::Zip as u8 {
            Format::Zip
        } else {
            Format::SevenZ
        };
        format.write(&path, &[("Game A.sfc", GAME)]);
        let bytes = std::fs::read(&path).unwrap();
        let mut wf = WholeFile::new(name, &bytes);
        let (_, verdict, _) = wf.run();
        assert!(is_exact(&verdict), "{name}: {verdict:?}");
    }
}

/// Tripwire: LHA/LZH parent/member projection must not enter the production
/// allow-list by accident. Enabling it is a separate, deliberate change.
#[test]
fn lha_must_not_enter_the_production_parent_projection_allow_list() {
    let source = include_str!("../library_identity_projection.rs");
    assert!(
        source.contains(r#"matches!(archive.format.as_str(), "zip" | "7z" | "rar")"#),
        "the parent-projection allow-list changed; LHA/LZH must stay excluded until the readiness matrix passes"
    );
    assert!(!source.contains(r#""zip" | "7z" | "rar" | "lha""#));
    assert!(!source.contains(r#""lzh""#));
}

#[test]
fn archive_parent_hash_time_fingerprint_rejects_same_size_replacement_without_a_rescan() {
    let mut fx = Fixture::new(
        Format::Zip,
        &[("Game A.sfc", GAME)],
        &[Dat::Full("Game A (USA)", "Game A.sfc", GAME)],
    );
    let (outcome, saved) = fx.run();
    let saved = saved.expect("verified archive parent");
    assert!(saved.archive_member.is_some());
    assert!(saved.disc_members.is_empty());
    assert_eq!(
        saved.audit_file.as_ref(),
        outcome.known_hashes[&fx.archive.display().to_string()]
            .fingerprint
            .as_ref()
    );
    let metadata = std::fs::metadata(&fx.archive).unwrap();
    let cached_size = LibraryItemHashes {
        size_bytes: Some(metadata.len()),
        ..Default::default()
    };
    let fresh = fx
        .database
        .library_dat_identity_summary_for_item(
            fx.archive_id(),
            SOURCE_ID,
            Some(&cached_size),
            None,
            true,
        )
        .unwrap()
        .unwrap();
    assert_eq!(fresh.provenance_freshness, DatProvenanceFreshness::Current);
    let unavailable = fx
        .database
        .library_dat_identity_summary_for_item(
            fx.archive_id(),
            SOURCE_ID,
            Some(&cached_size),
            None,
            false,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        unavailable.provenance_freshness,
        DatProvenanceFreshness::Unknown
    );
    let supplied = LibraryItemHashes {
        sha1: Some("0".repeat(40)),
        ..Default::default()
    };
    let disagrees = fx
        .database
        .library_dat_identity_summary_for_item(
            fx.archive_id(),
            SOURCE_ID,
            Some(&supplied),
            None,
            true,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        disagrees.provenance_freshness,
        DatProvenanceFreshness::Stale
    );
    let mut bytes = std::fs::read(&fx.archive).unwrap();
    bytes[0] ^= 1;
    let replacement = fx.archive.with_extension("replacement");
    std::fs::write(&replacement, bytes).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(metadata.modified().unwrap()))
        .unwrap();
    std::fs::rename(replacement, &fx.archive).unwrap();
    let cached_size = LibraryItemHashes {
        size_bytes: Some(metadata.len()),
        ..Default::default()
    };
    let summary = fx
        .database
        .library_dat_identity_summary_for_item(
            fx.archive_id(),
            SOURCE_ID,
            Some(&cached_size),
            None,
            true,
        )
        .unwrap()
        .unwrap();
    assert_ne!(
        summary.provenance_freshness,
        DatProvenanceFreshness::Current
    );
    assert_ne!(
        saved.file_state_for_path(&fx.archive),
        crate::dat::library_identity_summary::DiscFileState::Unchanged
    );
}

// ---- F1 (independent review 2026-11-26): zipped games and their system ----

impl Fixture {
    /// A fixture whose scanned archive has no system, or only `guess` from
    /// its folder.
    fn unclassified(
        format: Format,
        members: &[(&str, &[u8])],
        dat: &[Dat<'_>],
        guess: Option<&str>,
    ) -> Self {
        let mut fx = Self::build(format, members, dat, false);
        let id = fx.archive_id();
        assert_eq!(fx.database.current_platform_for_archive(id).unwrap(), None);
        if let Some(guess) = guess {
            fx.database
                .assign_platform(id, Some(guess), "folder_alias")
                .unwrap();
        }
        fx
    }

    /// Audit + the identity-and-platform save; then the row and the system.
    fn run_identifying(&mut self) -> (Option<PersistedLibraryDatIdentity>, Option<String>) {
        self.run_identifying_with(crate::database::PlatformCorrections::Propose)
    }

    fn run_identifying_with(
        &mut self,
        corrections: crate::database::PlatformCorrections,
    ) -> (Option<PersistedLibraryDatIdentity>, Option<String>) {
        let outcome = self.audit();
        self.database
            .persist_library_dat_identities_and_platforms_from_audit_with(&outcome, 1, corrections)
            .unwrap();
        let id = self.archive_id();
        (
            self.database
                .library_dat_identity_for_item(id, SOURCE_ID)
                .unwrap(),
            self.database.current_platform_for_archive(id).unwrap(),
        )
    }
}

fn is_system(platform: &Option<String>, expected: &str) -> bool {
    platform
        .as_deref()
        .and_then(crate::canonical_platform_for_alias)
        == crate::canonical_platform_for_alias(expected)
}

fn identifies_unclassified(format: Format) {
    let mut fx = Fixture::unclassified(
        format,
        &[("Game A.sfc", GAME)],
        &[Dat::Full("Game A (USA)", "Game A.sfc", GAME)],
        None,
    );
    let before = std::fs::read(&fx.archive).unwrap();
    let (row, platform) = fx.run_identifying();
    assert_verified_parent(&row.expect("parent row"), "Game A (USA)", "Game A.sfc");
    assert!(is_system(&platform, SYSTEM), "{platform:?}");
    assert_eq!(std::fs::read(&fx.archive).unwrap(), before);
}

#[test]
fn an_unclassified_zip_whose_one_member_matches_gets_its_system_and_result() {
    identifies_unclassified(Format::Zip);
}

#[test]
fn an_unclassified_7z_whose_one_member_matches_gets_its_system_and_result() {
    identifies_unclassified(Format::SevenZ);
}

/// A zipped game whose folder put it on the wrong system is corrected by its
/// member's exact match when corrections are applied, and nothing inside or
/// about the file changes. By default (owner 2026-11-26) it is only proposed.
#[test]
fn a_zipped_game_guessed_from_its_folder_is_corrected_by_its_member_match() {
    let fixture = || {
        Fixture::unclassified(
            Format::Zip,
            &[("Game A.sfc", GAME)],
            &[Dat::Full("Game A (USA)", "Game A.sfc", GAME)],
            Some("Game Boy"),
        )
    };
    let mut proposed = fixture();
    let (row, platform) = proposed.run_identifying();
    assert!(row.is_none(), "{row:?}");
    assert!(is_system(&platform, "Game Boy"), "{platform:?}");

    let mut fx = fixture();
    let before = std::fs::read(&fx.archive).unwrap();
    let (row, platform) = fx.run_identifying_with(crate::database::PlatformCorrections::Apply);
    assert_verified_parent(&row.expect("parent row"), "Game A (USA)", "Game A.sfc");
    assert!(is_system(&platform, SYSTEM), "{platform:?}");
    assert_eq!(std::fs::read(&fx.archive).unwrap(), before);
    assert_eq!(std::fs::read_dir(&fx.source).unwrap().count(), 1);
}

/// An archive holding two different games, or matching only by CRC,
/// identifies no system and keeps no result.
#[test]
fn an_unclassified_zip_of_two_games_or_a_crc_match_gets_nothing() {
    let mut two = Fixture::unclassified(
        Format::Zip,
        &[("Game A.sfc", GAME), ("Game B.sfc", OTHER)],
        &[
            Dat::Full("Game A (USA)", "Game A.sfc", GAME),
            Dat::Full("Game B (USA)", "Game B.sfc", OTHER),
        ],
        None,
    );
    let (row, platform) = two.run_identifying();
    assert!(!is_verified(&row));
    assert_eq!(platform, None);

    let mut crc = Fixture::unclassified(
        Format::Zip,
        &[("Game A.sfc", GAME)],
        &[Dat::CrcOnly("Game A (USA)", "Game A.sfc", GAME)],
        Some("Game Boy"),
    );
    let (row, platform) = crc.run_identifying();
    assert!(!is_verified(&row));
    assert_eq!(
        platform.as_deref(),
        Some("Game Boy"),
        "a CRC match corrects nothing"
    );
}

// ---- arcade sets: shared chips, chosen by the archive's machine name ----------

const CHIP_A: &[u8] = b"pacman rom 6e";
const CHIP_B: &[u8] = b"pacman rom 6f";
const CHIP_C: &[u8] = b"mspacman rom 6g";

fn machines() -> Vec<Dat<'static>> {
    vec![
        Dat::Set("pacman", vec![("a.6e", CHIP_A), ("b.6f", CHIP_B)]),
        Dat::Set(
            "puckman",
            vec![("a.6e", CHIP_A), ("b.6f", CHIP_B), ("c.6g", CHIP_C)],
        ),
        Dat::Set("mspacman", vec![("a.6e", CHIP_A), ("c.6g", CHIP_C)]),
    ]
}

#[test]
fn a_complete_arcade_set_named_for_its_machine_verifies_that_machine() {
    let mut fx = Fixture::new(
        Format::NamedZip,
        &[("a.6e", CHIP_A), ("b.6f", CHIP_B)],
        &machines(),
    );
    let (outcome, row) = fx.run();
    let seen = format!(
        "sets={:?} members={:?}",
        outcome
            .sets
            .iter()
            .map(|set| (&set.identity.game_name, &set.state))
            .collect::<Vec<_>>(),
        outcome.archives[0]
            .members
            .iter()
            .map(|m| (&m.verdict, m.matched_refs.len()))
            .collect::<Vec<_>>()
    );
    let row = row.unwrap_or_else(|| panic!("the arcade set has no identity: {seen}"));
    assert_eq!(row.canonical.canonical_dat_name.as_deref(), Some("pacman"));
    assert!(is_verified(&Some(row)));
    assert!(
        outcome
            .sets
            .iter()
            .any(|set| set.identity.game_name == "pacman"
                && set.state == crate::dat::set::SetState::Complete),
        "{:?}",
        outcome.sets
    );
}

#[test]
fn an_incomplete_arcade_set_never_verifies_even_when_named_for_a_machine() {
    let mut fx = Fixture::new(Format::NamedZip, &[("a.6e", CHIP_A)], &machines());
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

#[test]
fn an_archive_not_named_for_a_machine_is_verified_by_the_one_whole_manifest_it_holds() {
    // Only one machine's whole manifest is in the file, so the file is that
    // machine's set. The file name is not what decided it.
    let mut fx = Fixture::new(
        Format::Zip,
        &[("a.6e", CHIP_A), ("b.6f", CHIP_B)],
        &machines(),
    );
    let (_, row) = fx.run();
    assert!(is_verified(&row), "{row:?}");
}

#[test]
fn a_whole_machine_plus_a_stray_chip_of_another_still_verifies_the_whole_machine() {
    // pacman's whole manifest, and one of two chips of galaga: the stray chip
    // is an extra of the file, not a second game and not a reason to refuse.
    const GALAGA_1: &[u8] = b"galaga rom 1";
    const GALAGA_2: &[u8] = b"galaga rom 2";
    let dats = vec![
        Dat::Set("pacman", vec![("a.6e", CHIP_A), ("b.6f", CHIP_B)]),
        Dat::Set("galaga", vec![("g1.bin", GALAGA_1), ("g2.bin", GALAGA_2)]),
    ];
    let mut fx = Fixture::new(
        Format::Zip,
        &[("a.6e", CHIP_A), ("b.6f", CHIP_B), ("g1.bin", GALAGA_1)],
        &dats,
    );
    fx.catalogue_system = "Daphne".to_string();
    let id = fx.archive_id();
    fx.database
        .assign_platform(id, Some("Daphne"), "folder_alias")
        .unwrap();
    let (_, row) = fx.run();
    assert!(is_verified(&row), "{row:?}");
    // Not an arcade-machine system: the same file stays unverified (a second
    // game's ROM in an ordinary game list is a second game).
    let mut other = Fixture::new(
        Format::Zip,
        &[("a.6e", CHIP_A), ("b.6f", CHIP_B), ("g1.bin", GALAGA_1)],
        &dats,
    );
    let (_, row) = other.run();
    assert!(!is_verified(&row), "{row:?}");
}

#[test]
fn two_machines_with_identical_manifests_are_never_told_apart_by_the_file_name() {
    let twins = vec![
        Dat::Set("pacman", vec![("a.6e", CHIP_A), ("b.6f", CHIP_B)]),
        Dat::Set("puckman", vec![("a.6e", CHIP_A), ("b.6f", CHIP_B)]),
    ];
    let mut fx = Fixture::new(
        Format::NamedZip,
        &[("a.6e", CHIP_A), ("b.6f", CHIP_B)],
        &twins,
    );
    let (outcome, row) = fx.run();
    assert!(
        !is_verified(&row),
        "a file name alone chose between identical machines: {row:?}"
    );
    assert!(
        outcome
            .sets
            .iter()
            .all(|set| set.state != crate::dat::set::SetState::Complete),
        "{:?}",
        outcome.sets
    );
}

// ---- a real-shaped MAME clone: <machine>, cloneof, merge= on shared chips ----

const PUCK_5E: &[u8] = b"puckman program 5e";
const PAC_5E: &[u8] = b"pacman program 5e";
const PROM_7F: &[u8] = b"shared colour prom 7f";
const PROM_4A: &[u8] = b"shared timing prom 4a";

fn puckman_and_pacman_clone() -> Vec<Dat<'static>> {
    vec![
        Dat::Machine(
            "puckman",
            None,
            vec![],
            vec![
                ("puckman.5e", PUCK_5E, None),
                ("pm1-1.7f", PROM_7F, None),
                ("pm1-4.4a", PROM_4A, None),
            ],
        ),
        Dat::Machine(
            "pacman",
            Some("puckman"),
            vec!["z80"],
            vec![
                ("pacman.5e", PAC_5E, None),
                ("82s123.7f", PROM_7F, Some("pm1-1.7f")),
                ("82s126.4a", PROM_4A, Some("pm1-4.4a")),
            ],
        ),
        Dat::Device("z80"),
    ]
}

/// The shape of a real pacman.zip against a real MAME DAT: every ROM of the
/// clone, shared chips included, is in the archive, and the archive is named
/// for the clone. Before the fix this stayed "not recognised".
#[test]
fn a_complete_mame_clone_set_with_merge_rows_verifies_the_clone() {
    let mut fx = Fixture::new(
        Format::NamedZip,
        &[
            ("pacman.5e", PAC_5E),
            ("82s123.7f", PROM_7F),
            ("82s126.4a", PROM_4A),
        ],
        &puckman_and_pacman_clone(),
    );
    let (outcome, row) = fx.run();
    let seen = format!(
        "sets={:?} members={:?}",
        outcome
            .sets
            .iter()
            .map(|set| (&set.identity.game_name, &set.state))
            .collect::<Vec<_>>(),
        outcome.archives[0]
            .members
            .iter()
            .map(|m| (&m.verdict, m.matched_refs.len()))
            .collect::<Vec<_>>()
    );
    let row = row.unwrap_or_else(|| panic!("the clone set has no identity: {seen}"));
    assert_eq!(
        row.canonical.canonical_dat_name.as_deref(),
        Some("pacman"),
        "{seen}"
    );
    assert!(is_verified(&Some(row)), "{seen}");
}

// ---- a disc whose tracks match and whose cue sheet differs ---------------

const DISC_ISO: &[u8] = b"disc track one: the same bytes as the catalogue's";
const DISC_WAV: &[u8] = b"disc track two: audio";
const CUE_CATALOGUE: &[u8] =
    b"FILE \"Disc.iso\" BINARY\r\n  TRACK 01 MODE1/2048\r\n    INDEX 01 00:00:00\r\n";
const CUE_OWN: &[u8] = b"FILE \"Disc.iso\" BINARY\n TRACK 01 MODE1/2048\n INDEX 01 00:00:00\n";

fn disc_game(roms: Vec<(&'static str, &'static [u8])>) -> Dat<'static> {
    Dat::Set("Disc (1994)(Maker)[!]", roms)
}

fn disc_members(own_cue: &'static [u8], iso: &'static [u8]) -> Vec<(&'static str, &'static [u8])> {
    vec![("Disc.cue", own_cue), ("Disc.iso", iso)]
}

#[test]
fn a_disc_with_exact_tracks_and_another_cue_sheet_is_verified_and_says_so() {
    let mut fx = Fixture::new(
        Format::Zip,
        &disc_members(CUE_OWN, DISC_ISO),
        &[disc_game(vec![
            ("Disc.cue", CUE_CATALOGUE),
            ("Disc.iso", DISC_ISO),
        ])],
    );
    let (_, row) = fx.run();
    let row = row.expect("parent row");
    assert!(row.carries_identity(), "{:?}", row.verification_state);
    assert!(
        row.archive_member
            .as_ref()
            .is_some_and(|m| m.cue_sheet_differs),
        "{:?}",
        row.archive_member
    );
}

#[test]
fn a_disc_whose_cue_sheet_is_the_catalogues_is_a_whole_match_without_the_note() {
    let mut fx = Fixture::new(
        Format::Zip,
        &disc_members(CUE_CATALOGUE, DISC_ISO),
        &[disc_game(vec![
            ("Disc.cue", CUE_CATALOGUE),
            ("Disc.iso", DISC_ISO),
        ])],
    );
    let (_, row) = fx.run();
    let row = row.expect("parent row");
    assert!(row.carries_identity());
    assert!(
        row.archive_member
            .as_ref()
            .is_none_or(|m| !m.cue_sheet_differs)
    );
}

#[test]
fn one_track_that_differs_is_still_only_in_part() {
    let mut fx = Fixture::new(
        Format::Zip,
        &disc_members(CUE_OWN, b"another disc image"),
        &[disc_game(vec![
            ("Disc.cue", CUE_CATALOGUE),
            ("Disc.iso", DISC_ISO),
        ])],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

#[test]
fn an_extra_data_file_beside_the_tracks_is_still_only_in_part() {
    let mut fx = Fixture::new(
        Format::Zip,
        &[
            ("Disc.cue", CUE_OWN),
            ("Disc.iso", DISC_ISO),
            ("Extra.bin", DISC_WAV),
        ],
        &[disc_game(vec![
            ("Disc.cue", CUE_CATALOGUE),
            ("Disc.iso", DISC_ISO),
        ])],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

#[test]
fn a_track_the_catalogue_lists_but_the_archive_lacks_is_still_only_in_part() {
    let mut fx = Fixture::new(
        Format::Zip,
        &disc_members(CUE_OWN, DISC_ISO),
        &[disc_game(vec![
            ("Disc.cue", CUE_CATALOGUE),
            ("Disc.iso", DISC_ISO),
            ("Disc (Track 2).wav", DISC_WAV),
        ])],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

#[test]
fn two_games_with_the_same_tracks_are_never_chosen_automatically() {
    let mut fx = Fixture::new(
        Format::Zip,
        &disc_members(CUE_OWN, DISC_ISO),
        &[
            disc_game(vec![("Disc.cue", CUE_CATALOGUE), ("Disc.iso", DISC_ISO)]),
            Dat::Set(
                "Disc (1994)(Maker)[a]",
                vec![("Disc.cue", CUE_CATALOGUE), ("Disc.iso", DISC_ISO)],
            ),
        ],
    );
    let (_, row) = fx.run();
    assert!(!is_verified(&row));
}

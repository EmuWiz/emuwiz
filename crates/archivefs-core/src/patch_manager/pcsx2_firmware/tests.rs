//! No network anywhere in this suite, and no real Redump hash is embedded -
//! every hash below is computed at test time from synthetic byte content
//! this test itself invented, never a value copied from a real BIOS dump or
//! a real Redump DAT.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::flatpak_access::{access_from_entries, access_from_entries_resolving};
use super::*;
use crate::dat::firmware_evidence::FirmwareSystem;
use crate::dat::model::DatEcosystem;
use crate::identity_source::hashing::Crc32;
use crate::patch_manager::pcsx2_local::Pcsx2Settings;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fixture_root(label: &str) -> PathBuf {
    let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "archivefs-pcsx2-firmware-{label}-{}-{sequence}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

const BIOS_BYTES: &[u8] = b"synthetic test BIOS bytes, not a real dump, repeated to pad size...";

fn write_bios(bios_root: &std::path::Path, name: &str, bytes: &[u8]) -> PathBuf {
    fs::create_dir_all(bios_root).unwrap();
    let path = bios_root.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

/// Hashes `bytes` with the exact same algorithms `hash_bios_file` uses, so
/// a fixture's evidence record is guaranteed self-consistent without this
/// test ever hand-typing a digest.
fn digests_of(bytes: &[u8]) -> (String, String, String) {
    use md5::Md5;
    use sha1::Sha1;
    use sha1::digest::Digest;
    let crc32 = Crc32::of(bytes);
    let md5 = hex(&Md5::digest(bytes));
    let sha1 = hex(&Sha1::digest(bytes));
    (crc32, md5, sha1)
}

fn record_for(name: &str, bytes: &[u8]) -> FirmwareIdentityRecord {
    let (crc32, md5, sha1) = digests_of(bytes);
    FirmwareIdentityRecord {
        system: FirmwareSystem::PlayStation2,
        provider: DatEcosystem::Redump,
        name: name.to_string(),
        description: Some(format!("{name} description")),
        size_bytes: bytes.len() as u64,
        crc32,
        md5,
        sha1,
        dat_version: Some("20240101".to_string()),
    }
}

fn empty_global_config() -> Pcsx2Config {
    Pcsx2Config {
        path: PathBuf::from("/nonexistent/PCSX2.ini"),
        exists: false,
        readable: false,
        settings: Pcsx2Settings::default(),
        warnings: Vec::new(),
    }
}

fn configured_global_config(bios_filename: &str) -> Pcsx2Config {
    let mut unknown = BTreeMap::new();
    unknown.insert("Filenames/BIOS".to_string(), bios_filename.to_string());
    // `Pcsx2Settings::controller_sections` is private to `pcsx2_local`, so
    // this fills it via `Default` through a mutation rather than naming it
    // in a struct-update literal (which the compiler checks privacy on just
    // as strictly as a named field).
    let mut settings = Pcsx2Settings::default();
    settings.unknown = unknown;
    Pcsx2Config {
        path: PathBuf::from("/nonexistent/PCSX2.ini"),
        exists: true,
        readable: true,
        settings,
        warnings: Vec::new(),
    }
}

// --- 1: known valid hash -> Verified -----------------------------------------------------------

#[test]
fn matching_bios_becomes_verified() {
    let root = fixture_root("verified");
    let bios_root = root.join("bios");
    let path = write_bios(&bios_root, "scph-70012.bin", BIOS_BYTES);
    let evidence = vec![record_for("Sony PlayStation 2 BIOS v02.20", BIOS_BYTES)];

    let outcome = resolve_pcsx2_bios(&bios_root, &empty_global_config(), &evidence);
    let Pcsx2BiosVerificationOutcome::Verified(verified) = outcome else {
        panic!("expected Verified, got {outcome:?}");
    };
    assert_eq!(verified.path, path);
    assert_eq!(verified.size_bytes, BIOS_BYTES.len() as u64);
    assert_eq!(verified.record.name, "Sony PlayStation 2 BIOS v02.20");
    assert_eq!(verified.record.provider, DatEcosystem::Redump);
    fs::remove_dir_all(root).unwrap();
}

// --- 2/3/4/5: mismatches never verify -----------------------------------------------------------

#[test]
fn sha1_mismatch_is_not_verified() {
    let root = fixture_root("sha1-mismatch");
    let bios_root = root.join("bios");
    write_bios(&bios_root, "scph-70012.bin", BIOS_BYTES);
    let mut record = record_for("fixture", BIOS_BYTES);
    record.sha1 = "0".repeat(40);
    let outcome = resolve_pcsx2_bios(&bios_root, &empty_global_config(), &[record]);
    assert!(!matches!(
        outcome,
        Pcsx2BiosVerificationOutcome::Verified(_)
    ));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn md5_mismatch_is_not_verified() {
    let root = fixture_root("md5-mismatch");
    let bios_root = root.join("bios");
    write_bios(&bios_root, "scph-70012.bin", BIOS_BYTES);
    let mut record = record_for("fixture", BIOS_BYTES);
    record.md5 = "0".repeat(32);
    let outcome = resolve_pcsx2_bios(&bios_root, &empty_global_config(), &[record]);
    assert!(!matches!(
        outcome,
        Pcsx2BiosVerificationOutcome::Verified(_)
    ));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn crc32_mismatch_is_not_verified() {
    let root = fixture_root("crc32-mismatch");
    let bios_root = root.join("bios");
    write_bios(&bios_root, "scph-70012.bin", BIOS_BYTES);
    let mut record = record_for("fixture", BIOS_BYTES);
    record.crc32 = "00000000".to_string();
    let outcome = resolve_pcsx2_bios(&bios_root, &empty_global_config(), &[record]);
    assert!(!matches!(
        outcome,
        Pcsx2BiosVerificationOutcome::Verified(_)
    ));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn size_mismatch_is_not_verified() {
    let root = fixture_root("size-mismatch");
    let bios_root = root.join("bios");
    write_bios(&bios_root, "scph-70012.bin", BIOS_BYTES);
    let mut record = record_for("fixture", BIOS_BYTES);
    record.size_bytes += 1;
    let outcome = resolve_pcsx2_bios(&bios_root, &empty_global_config(), &[record]);
    assert!(!matches!(
        outcome,
        Pcsx2BiosVerificationOutcome::Verified(_)
    ));
    fs::remove_dir_all(root).unwrap();
}

// --- 6: correct-looking filename with wrong hashes -> Unknown -----------------------------------

#[test]
fn plausible_filename_with_wrong_hash_is_unknown_not_verified() {
    let root = fixture_root("plausible-filename");
    let bios_root = root.join("bios");
    write_bios(&bios_root, "SCPH-70012_verified.bin", BIOS_BYTES);
    // Evidence for a completely different BIOS - the filename alone must
    // never bridge the gap.
    let record = record_for("unrelated", b"totally different bytes");
    let outcome = resolve_pcsx2_bios(&bios_root, &empty_global_config(), &[record]);
    assert_eq!(
        outcome,
        Pcsx2BiosVerificationOutcome::Unknown {
            path: bios_root.join("SCPH-70012_verified.bin")
        }
    );
    fs::remove_dir_all(root).unwrap();
}

// --- 7: symlink BIOS -> blocked -----------------------------------------------------------------

#[test]
fn a_link_to_a_verified_plain_file_in_the_parent_folder_is_verified() {
    // The owner's real layout: the BIOS folder holds relative links to files
    // kept one folder up.
    let root = fixture_root("symlink-parent");
    let bios_root = root.join("bios/ps2");
    fs::create_dir_all(&bios_root).unwrap();
    let real = write_bios(&root.join("bios"), "real.bin", BIOS_BYTES);
    assert!(real.exists());
    symlink("../real.bin", bios_root.join("scph-70012.bin")).unwrap();
    let evidence = vec![record_for("fixture", BIOS_BYTES)];
    let outcome = resolve_pcsx2_bios(
        &bios_root,
        &configured_global_config("scph-70012.bin"),
        &evidence,
    );
    let Pcsx2BiosVerificationOutcome::Verified(v) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(v.path, bios_root.join("scph-70012.bin"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_link_to_unknown_content_is_not_in_the_catalogue() {
    let root = fixture_root("symlink-unknown");
    let bios_root = root.join("bios/ps2");
    fs::create_dir_all(&bios_root).unwrap();
    write_bios(&root.join("bios"), "real.bin", BIOS_BYTES);
    symlink("../real.bin", bios_root.join("a.bin")).unwrap();
    let outcome = resolve_pcsx2_bios(&bios_root, &configured_global_config("a.bin"), &[]);
    assert!(
        matches!(outcome, Pcsx2BiosVerificationOutcome::Unknown { .. }),
        "{outcome:?}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn dangling_looping_folder_and_pipe_links_are_refused_without_blocking() {
    use std::os::unix::ffi::OsStrExt;
    let root = fixture_root("symlink-refused");
    let bios_root = root.join("bios");
    fs::create_dir_all(&bios_root).unwrap();
    symlink("../nowhere.bin", bios_root.join("dangling.bin")).unwrap();
    symlink("loop-b.bin", bios_root.join("loop-a.bin")).unwrap();
    symlink("loop-a.bin", bios_root.join("loop-b.bin")).unwrap();
    fs::create_dir_all(root.join("a-folder")).unwrap();
    symlink("../a-folder", bios_root.join("folder.bin")).unwrap();
    let fifo = root.join("a-pipe");
    let c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    symlink("../a-pipe", bios_root.join("pipe.bin")).unwrap();
    let started = std::time::Instant::now();
    for name in ["dangling.bin", "loop-a.bin", "folder.bin", "pipe.bin"] {
        let outcome = resolve_pcsx2_bios(&bios_root, &configured_global_config(name), &[]);
        assert!(
            matches!(outcome, Pcsx2BiosVerificationOutcome::Unsafe { .. }),
            "{name}: {outcome:?}"
        );
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    fs::remove_dir_all(root).unwrap();
}

// --- 8: directory/non-regular BIOS -> blocked ----------------------------------------------------

#[test]
fn directory_bios_is_unsafe() {
    let root = fixture_root("directory");
    let bios_root = root.join("bios");
    fs::create_dir_all(bios_root.join("scph-70012.bin")).unwrap();
    let outcome = resolve_pcsx2_bios(&bios_root, &configured_global_config("scph-70012.bin"), &[]);
    assert!(matches!(
        outcome,
        Pcsx2BiosVerificationOutcome::Unsafe { .. }
    ));
    fs::remove_dir_all(root).unwrap();
}

// --- 9: missing BIOS -> Missing -------------------------------------------------------------------

#[test]
fn missing_bios_is_missing() {
    let root = fixture_root("missing");
    let bios_root = root.join("bios");
    fs::create_dir_all(&bios_root).unwrap();
    let outcome = resolve_pcsx2_bios(&bios_root, &configured_global_config("scph-70012.bin"), &[]);
    assert_eq!(outcome, Pcsx2BiosVerificationOutcome::Missing);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn missing_bios_directory_is_missing() {
    let root = fixture_root("missing-dir");
    let bios_root = root.join("bios");
    let outcome = resolve_pcsx2_bios(&bios_root, &empty_global_config(), &[]);
    assert_eq!(outcome, Pcsx2BiosVerificationOutcome::Missing);
    fs::remove_dir_all(root).unwrap();
}

// --- 10: unreadable BIOS -----------------------------------------------------------------------

#[test]
fn unreadable_bios_permission_denied() {
    let root = fixture_root("unreadable");
    let bios_root = root.join("bios");
    let path = write_bios(&bios_root, "scph-70012.bin", BIOS_BYTES);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    let outcome = resolve_pcsx2_bios(&bios_root, &configured_global_config("scph-70012.bin"), &[]);
    // Running as root can bypass the permission bit entirely, in which case
    // this legitimately succeeds in reading the file - only assert the
    // refusal when it actually happened.
    if !nix_running_as_root() {
        assert!(matches!(
            outcome,
            Pcsx2BiosVerificationOutcome::Unreadable { .. }
        ));
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    fs::remove_dir_all(root).unwrap();
}

fn nix_running_as_root() -> bool {
    // SAFETY: `geteuid` takes no arguments and has no failure mode.
    unsafe { libc::geteuid() == 0 }
}

// --- 11: correct Redump record metadata retained ------------------------------------------------

#[test]
fn matched_record_metadata_is_retained() {
    let root = fixture_root("metadata");
    let bios_root = root.join("bios");
    write_bios(&bios_root, "scph-70012.bin", BIOS_BYTES);
    let mut record = record_for(
        "Sony PlayStation 2 BIOS v02.20(10/02/2005) Console",
        BIOS_BYTES,
    );
    record.description = Some("Sony PlayStation 2 BIOS v02.20(10/02/2005) Console".to_string());
    record.dat_version = Some("20240315".to_string());
    let outcome = resolve_pcsx2_bios(
        &bios_root,
        &configured_global_config("scph-70012.bin"),
        &[record.clone()],
    );
    let Pcsx2BiosVerificationOutcome::Verified(verified) = outcome else {
        panic!("expected Verified");
    };
    assert_eq!(verified.record, record);
    fs::remove_dir_all(root).unwrap();
}

// --- 8/9 from the task list: multiple candidates -------------------------------------------------

#[test]
fn one_verified_among_several_candidates_is_selected() {
    let root = fixture_root("multi-one-verified");
    let bios_root = root.join("bios");
    write_bios(&bios_root, "a.bin", b"junk file, never matches anything");
    let path = write_bios(&bios_root, "b.bin", BIOS_BYTES);
    let evidence = vec![record_for("fixture", BIOS_BYTES)];
    let outcome = resolve_pcsx2_bios(&bios_root, &empty_global_config(), &evidence);
    let Pcsx2BiosVerificationOutcome::Verified(verified) = outcome else {
        panic!("expected Verified, got {outcome:?}");
    };
    assert_eq!(verified.path, path);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn multiple_conflicting_verified_candidates_are_ambiguous() {
    let root = fixture_root("multi-ambiguous");
    let bios_root = root.join("bios");
    write_bios(&bios_root, "a.bin", BIOS_BYTES);
    write_bios(
        &bios_root,
        "b.bin",
        b"a different, also-catalogued BIOS dump entirely",
    );
    let evidence = vec![
        record_for("fixture-a", BIOS_BYTES),
        record_for(
            "fixture-b",
            b"a different, also-catalogued BIOS dump entirely",
        ),
    ];
    let outcome = resolve_pcsx2_bios(&bios_root, &empty_global_config(), &evidence);
    assert!(matches!(
        outcome,
        Pcsx2BiosVerificationOutcome::Ambiguous { .. }
    ));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn no_candidate_verifies_among_several_stays_unknown() {
    let root = fixture_root("multi-none-verified");
    let bios_root = root.join("bios");
    write_bios(&bios_root, "a.bin", b"unrelated bytes one");
    write_bios(&bios_root, "b.bin", b"unrelated bytes two, longer content");
    let outcome = resolve_pcsx2_bios(&bios_root, &empty_global_config(), &[]);
    assert!(matches!(
        outcome,
        Pcsx2BiosVerificationOutcome::Unknown { .. }
    ));
    fs::remove_dir_all(root).unwrap();
}

// --- configuration-selected BIOS bypasses candidate ambiguity entirely --------------------------

#[test]
fn configured_selection_resolves_even_with_other_candidates_present() {
    let root = fixture_root("configured-selection");
    let bios_root = root.join("bios");
    let selected = write_bios(&bios_root, "selected.bin", BIOS_BYTES);
    write_bios(&bios_root, "other.bin", b"a different unrelated dump");
    let evidence = vec![record_for("fixture", BIOS_BYTES)];
    let outcome = resolve_pcsx2_bios(
        &bios_root,
        &configured_global_config("selected.bin"),
        &evidence,
    );
    let Pcsx2BiosVerificationOutcome::Verified(verified) = outcome else {
        panic!("expected Verified, got {outcome:?}");
    };
    assert_eq!(verified.path, selected);
    fs::remove_dir_all(root).unwrap();
}

// --- 17: multiple identical matching records handled deterministically --------------------------

#[test]
fn identical_duplicate_records_pick_the_same_one_deterministically() {
    let root = fixture_root("duplicate-records");
    let bios_root = root.join("bios");
    write_bios(&bios_root, "scph-70012.bin", BIOS_BYTES);
    let first = record_for("aaa-first-alphabetically", BIOS_BYTES);
    let second = record_for("zzz-second-alphabetically", BIOS_BYTES);
    let evidence_forward = vec![first.clone(), second.clone()];
    let evidence_reversed = vec![second, first];
    let a = resolve_pcsx2_bios(&bios_root, &empty_global_config(), &evidence_forward);
    let b = resolve_pcsx2_bios(&bios_root, &empty_global_config(), &evidence_reversed);
    assert_eq!(
        a, b,
        "record order in the evidence slice must not change the outcome"
    );
    let Pcsx2BiosVerificationOutcome::Verified(verified) = a else {
        panic!("expected Verified");
    };
    assert_eq!(verified.record.name, "aaa-first-alphabetically");
    fs::remove_dir_all(root).unwrap();
}

// --- no network / no embedded records -------------------------------------------------------------

#[test]
fn empty_evidence_never_verifies_anything() {
    let root = fixture_root("empty-evidence");
    let bios_root = root.join("bios");
    write_bios(&bios_root, "scph-70012.bin", BIOS_BYTES);
    let outcome = resolve_pcsx2_bios(&bios_root, &empty_global_config(), &[]);
    assert!(!matches!(
        outcome,
        Pcsx2BiosVerificationOutcome::Verified(_)
    ));
    fs::remove_dir_all(root).unwrap();
}

// --- readiness projection ------------------------------------------------------------------------

#[test]
fn verified_outcome_projects_to_the_verified_legacy_state() {
    let record = record_for("fixture", BIOS_BYTES);
    let outcome = Pcsx2BiosVerificationOutcome::Verified(Pcsx2VerifiedBios {
        path: PathBuf::from("/bios/scph-70012.bin"),
        size_bytes: BIOS_BYTES.len() as u64,
        crc32: record.crc32.clone(),
        md5: record.md5.clone(),
        sha1: record.sha1.clone(),
        record,
    });
    assert_eq!(outcome.as_legacy_state(), Pcsx2BiosVerification::Verified);
}

#[test]
fn unknown_ambiguous_and_unsafe_never_project_to_verified() {
    assert_ne!(
        Pcsx2BiosVerificationOutcome::Unknown {
            path: PathBuf::from("/bios/x.bin")
        }
        .as_legacy_state(),
        Pcsx2BiosVerification::Verified
    );
    assert_ne!(
        Pcsx2BiosVerificationOutcome::Ambiguous {
            detail: "x".to_string()
        }
        .as_legacy_state(),
        Pcsx2BiosVerification::Verified
    );
    assert_ne!(
        Pcsx2BiosVerificationOutcome::Unsafe {
            path: PathBuf::from("/bios/x.bin"),
            detail: "x".to_string()
        }
        .as_legacy_state(),
        Pcsx2BiosVerification::Verified
    );
    assert_ne!(
        Pcsx2BiosVerificationOutcome::Missing.as_legacy_state(),
        Pcsx2BiosVerification::Verified
    );
}

/// Proves the managed Redump provider bridge end to end: a synthetic
/// "downloaded" Redump PS2 BIOS DAT is parsed with the real DAT parser and
/// turned into [`FirmwareIdentityRecord`]s via
/// `crate::dat::firmware_evidence::redump_bios_evidence_from_dat` - the
/// exact function `update_redump_bios` (in `crate::dat::updates`) calls
/// before promoting a managed snapshot - and that evidence genuinely
/// verifies a real on-disk BIOS file through the unchanged
/// [`resolve_pcsx2_bios`] entry point. No network, no embedded real Redump
/// hash, no PCSX2-specific code touched to make this work: the existing
/// generic `&[FirmwareIdentityRecord]` parameter is all that was ever
/// needed.
#[test]
fn managed_redump_ps2_evidence_satisfies_the_existing_pcsx2_bios_matcher() {
    use crate::dat::firmware_evidence::redump_bios_evidence_from_dat;
    use crate::dat::parsers::parse_dat_file;

    let bios_bytes = b"synthetic managed-provider BIOS bytes for this test only";
    let (crc32, md5, sha1) = digests_of(bios_bytes);
    let dat_dir = tempfile::tempdir().unwrap();
    let dat_path = dat_dir.path().join("ps2-bios.dat");
    fs::write(
        &dat_path,
        format!(
            r#"<?xml version="1.0"?>
<datafile>
    <header>
        <name>Sony - PlayStation 2 - BIOS Images</name>
        <description>Sony - PlayStation 2 - BIOS Images</description>
        <version>20240101</version>
        <author>Redump.org</author>
    </header>
    <game name="Sony PlayStation 2 BIOS v02.20 Console">
        <description>Sony PlayStation 2 BIOS v02.20 Console</description>
        <rom name="scph-70012.bin" size="{}" crc="{crc32}" md5="{md5}" sha1="{sha1}"/>
    </game>
</datafile>"#,
            bios_bytes.len()
        ),
    )
    .unwrap();
    let parsed = parse_dat_file(&dat_path, crate::dat::limits::DatLimits::default())
        .unwrap()
        .dat;
    let evidence = redump_bios_evidence_from_dat(&parsed, FirmwareSystem::PlayStation2).unwrap();
    assert_eq!(evidence.len(), 1);

    let root = fixture_root("managed-bridge");
    write_bios(&root, "scph-70012.bin", bios_bytes);
    let outcome = resolve_pcsx2_bios(&root, &empty_global_config(), &evidence);
    assert!(matches!(outcome, Pcsx2BiosVerificationOutcome::Verified(_)));
}

fn profile_at(root: &std::path::Path) -> Pcsx2Profile {
    use super::super::pcsx2_local::{Pcsx2InstallationType, Pcsx2ProfileScope};
    Pcsx2Profile {
        profile_id: "pcsx2-bios-only-test".to_string(),
        installation_type: Pcsx2InstallationType::Native,
        scope: Pcsx2ProfileScope::User,
        configuration_path: root.to_path_buf(),
        provenance: "test fixture",
        eligible: true,
        blockers: Vec::new(),
        patch_directories: Vec::new(),
        configuration_identity: None,
        executable_candidates: Vec::new(),
    }
}

/// What a caller is told to watch is what the BIOS-only answer is read from:
/// the candidates are direct entries of the folder, and the configuration
/// file chooses between them.
#[test]
fn bios_inputs_are_the_files_the_bios_only_answer_is_read_from() {
    let root = fixture_root("bios-inputs");
    let profile = profile_at(&root);
    let inputs = pcsx2_profile_bios_inputs(&profile);
    assert_eq!(
        inputs,
        vec![
            root.join("inis/PCSX2.ini"),
            root.join("PCSX2.ini"),
            root.join("bios")
        ]
    );
    // Whichever configuration file is in use is one of them.
    assert!(inputs.contains(&pcsx2_global_config_path(&root)));
    assert_eq!(
        pcsx2_profile_bios_verification(&profile, &[]),
        Pcsx2BiosVerification::Missing
    );

    // A file directly inside the watched folder changes the answer.
    write_bios(&inputs[2], "a.bin", BIOS_BYTES);
    let evidence = vec![record_for("a.bin", BIOS_BYTES)];
    assert_eq!(
        pcsx2_profile_bios_verification(&profile, &evidence),
        Pcsx2BiosVerification::Verified
    );

    // So does the watched configuration file, by naming another entry.
    write_bios(&inputs[2], "b.bin", b"other synthetic bytes, not a BIOS");
    fs::write(&inputs[1], "[Filenames]\nBIOS = b.bin\n").unwrap();
    assert_ne!(
        pcsx2_profile_bios_verification(&profile, &evidence),
        Pcsx2BiosVerification::Verified
    );

    // And the newer location, once it exists, is the one that is read.
    fs::create_dir_all(inputs[0].parent().unwrap()).unwrap();
    fs::write(&inputs[0], "[Filenames]\nBIOS = a.bin\n").unwrap();
    assert!(inputs.contains(&pcsx2_global_config_path(&root)));
    assert_eq!(
        pcsx2_profile_bios_verification(&profile, &evidence),
        Pcsx2BiosVerification::Verified
    );
}

/// The BIOS-only answer the launch planner uses is the same answer the full
/// game inspection gives, for every BIOS state.
#[test]
fn bios_only_verification_matches_the_full_inspection() {
    let request = Pcsx2GameRequest {
        verified_ps2_serial: None,
        verified_executable_crc: None,
        emulator_serial: None,
    };
    let full = |profile: &Pcsx2Profile, evidence: &[FirmwareIdentityRecord]| {
        inspect_pcsx2_game_with_firmware_evidence(profile, &request, evidence)
            .inspection
            .bios
            .verification
    };

    // No bios directory at all.
    let missing = fixture_root("bios-only-missing");
    let profile = profile_at(&missing);
    assert_eq!(
        pcsx2_profile_bios_verification(&profile, &[]),
        full(&profile, &[])
    );
    assert_eq!(
        pcsx2_profile_bios_verification(&profile, &[]),
        Pcsx2BiosVerification::Missing
    );

    // A BIOS that matches the evidence.
    let verified = fixture_root("bios-only-verified");
    write_bios(&verified.join("bios"), "scph-test.bin", BIOS_BYTES);
    let evidence = vec![record_for("scph-test.bin", BIOS_BYTES)];
    let profile = profile_at(&verified);
    assert_eq!(
        pcsx2_profile_bios_verification(&profile, &evidence),
        full(&profile, &evidence)
    );
    assert_eq!(
        pcsx2_profile_bios_verification(&profile, &evidence),
        Pcsx2BiosVerification::Verified
    );
    // The same file without evidence is not verified, in both paths.
    assert_eq!(
        pcsx2_profile_bios_verification(&profile, &[]),
        full(&profile, &[])
    );
    assert_ne!(
        pcsx2_profile_bios_verification(&profile, &[]),
        Pcsx2BiosVerification::Verified
    );

    // A configured BIOS name in the global settings is honoured by both.
    let configured = fixture_root("bios-only-configured");
    write_bios(&configured.join("bios"), "a.bin", BIOS_BYTES);
    write_bios(
        &configured.join("bios"),
        "b.bin",
        b"other synthetic bytes, not a BIOS",
    );
    fs::create_dir_all(configured.join("inis")).unwrap();
    fs::write(
        configured.join("inis/PCSX2.ini"),
        "[Filenames]\nBIOS = a.bin\n",
    )
    .unwrap();
    let evidence = vec![record_for("a.bin", BIOS_BYTES)];
    let profile = profile_at(&configured);
    assert_eq!(
        pcsx2_profile_bios_verification(&profile, &evidence),
        full(&profile, &evidence)
    );

    for root in [missing, verified, configured] {
        let _ = fs::remove_dir_all(root);
    }
}

// --- the BIOS folder is where PCSX2 is told it is -----------------------------------------------

/// A synthetic "BIOS" of the size PCSX2's own search accepts (4 MiB), made of
/// bytes this test invents.
fn big_bios(tag: u8) -> Vec<u8> {
    let mut bytes: Vec<u8> = (0..4 * 1024 * 1024u32)
        .map(|i| (i as u8).wrapping_add(tag))
        .collect();
    // What a PS2 BIOS ROM has: its table of 16-byte entries RESET, ROMDIR, ROMVER,
    // then an empty one.
    for (n, name) in [b"RESET".as_slice(), b"ROMDIR", b"ROMVER"]
        .iter()
        .enumerate()
    {
        let at = 0x100 + n * 16;
        bytes[at..at + 16].fill(0);
        bytes[at..at + name.len()].copy_from_slice(name);
    }
    bytes[0x100 + 3 * 16..0x100 + 4 * 16].fill(0);
    bytes
}

fn write_ini(root: &std::path::Path, text: &str) {
    fs::create_dir_all(root.join("inis")).unwrap();
    fs::write(root.join("inis/PCSX2.ini"), text).unwrap();
}

fn answer(profile: &Pcsx2Profile, evidence: &[FirmwareIdentityRecord]) -> Pcsx2BiosSelection {
    let inspected = inspect_pcsx2_game_with_firmware_evidence(
        profile,
        &Pcsx2GameRequest {
            verified_ps2_serial: None,
            verified_executable_crc: None,
            emulator_serial: None,
        },
        evidence,
    );
    // The BIOS-only answer the planner uses must say the same.
    assert_eq!(
        pcsx2_profile_bios_verification(profile, evidence),
        inspected.bios_selection.legacy_state()
    );
    inspected.bios_selection
}

#[test]
fn a_relative_bios_folder_with_parent_steps_is_the_one_read() {
    // Exactly the owner's shape: the profile sits deep, the BIOS folder is
    // reached with `../` steps.
    let root = fixture_root("relative-folder");
    let profile_root = root.join("a/b/config/PCSX2");
    let real = root.join("shared/bios-ps2");
    let bytes = big_bios(1);
    write_bios(&real, "good.bin", &bytes);
    write_ini(
        &profile_root,
        "[Folders]\nBios = ../../../../shared/bios-ps2\n[Filenames]\nBIOS = good.bin\n",
    );
    let evidence = vec![record_for("good", &bytes)];
    let selection = answer(&profile_at(&profile_root), &evidence);
    assert!(
        matches!(selection.outcome, Pcsx2BiosVerificationOutcome::Verified(_)),
        "{selection:?}"
    );
    assert!(!selection.fallback);
    assert!(selection.explain().contains("good.bin"));
    assert!(selection.explain().contains("shared/bios-ps2"));
    assert!(
        pcsx2_profile_bios_inputs(&profile_at(&profile_root))
            .iter()
            .any(|p| p.ends_with("shared/bios-ps2"))
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_absolute_bios_folder_is_the_one_read() {
    let root = fixture_root("absolute-folder");
    let profile_root = root.join("cfg");
    let real = root.join("elsewhere");
    let bytes = big_bios(2);
    write_bios(&real, "x.bin", &bytes);
    write_ini(
        &profile_root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = x.bin\n",
            real.display()
        ),
    );
    let evidence = vec![record_for("x", &bytes)];
    let selection = answer(&profile_at(&profile_root), &evidence);
    assert!(matches!(
        selection.outcome,
        Pcsx2BiosVerificationOutcome::Verified(_)
    ));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_empty_bios_folder_value_means_the_stock_bios_folder() {
    let root = fixture_root("empty-folder");
    let bytes = big_bios(3);
    write_bios(&root.join("bios"), "s.bin", &bytes);
    write_ini(&root, "[Folders]\nBios =\n[Filenames]\nBIOS = s.bin\n");
    let evidence = vec![record_for("s", &bytes)];
    let selection = answer(&profile_at(&root), &evidence);
    assert_eq!(selection.folder, root.join("bios"));
    assert!(matches!(
        selection.outcome,
        Pcsx2BiosVerificationOutcome::Verified(_)
    ));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_missing_configured_file_with_one_verified_alternative_names_it() {
    let root = fixture_root("fallback-one");
    let bytes = big_bios(4);
    write_bios(&root.join("bios"), "other.bin", &bytes);
    // Not BIOS-sized, never a choice for PCSX2 either.
    write_bios(&root.join("bios"), "other.nvm", b"tiny");
    write_ini(&root, "[Filenames]\nBIOS = gone.bin\n");
    let evidence = vec![record_for("other", &bytes)];
    let selection = answer(&profile_at(&root), &evidence);
    let Pcsx2BiosVerificationOutcome::Verified(v) = &selection.outcome else {
        panic!("{selection:?}");
    };
    assert!(v.path.ends_with("other.bin"));
    assert!(selection.fallback);
    let words = selection.explain();
    assert!(
        words.contains("gone.bin") && words.contains("other.bin"),
        "{words}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_missing_configured_file_with_several_candidates_is_not_ready() {
    let root = fixture_root("fallback-many");
    let (a, b) = (big_bios(5), big_bios(6));
    write_bios(&root.join("bios"), "a.bin", &a);
    write_bios(&root.join("bios"), "b.bin", &b);
    write_ini(&root, "[Filenames]\nBIOS = gone.bin\n");
    let evidence = vec![record_for("a", &a), record_for("b", &b)];
    let selection = answer(&profile_at(&root), &evidence);
    assert!(
        matches!(
            selection.outcome,
            Pcsx2BiosVerificationOutcome::Ambiguous { .. }
        ),
        "{selection:?}"
    );
    assert_ne!(
        selection.outcome.as_legacy_state(),
        Pcsx2BiosVerification::Verified
    );
    // The owner's shape: PCSX2 will choose one itself. Never verified, and no
    // longer a refusal.
    assert!(selection.picks_itself, "{selection:?}");
    assert_eq!(
        selection.legacy_state(),
        Pcsx2BiosVerification::EmulatorChooses
    );
    let words = selection.explain();
    assert!(
        words.contains("gone.bin")
            && words.contains("pick another one itself")
            && words.contains("has not verified")
            && words.contains("another region")
            && !words.contains("predict"),
        "{words}"
    );
    // Said once: the card line, the note and the details never repeat.
    let (note, details) = selection.choice_words().unwrap();
    assert_eq!(note.matches("gone.bin").count(), 1, "{note}");
    assert!(!details.contains("is set to"), "{details}");
    assert_eq!(words.matches("another region").count(), 1, "{words}");
    assert_eq!(words.matches("has not verified").count(), 1, "{words}");
    assert_eq!(selection.summary(), "PCSX2 will choose a BIOS itself.");
    assert!(note.chars().count() < 260 && !note.contains("77"), "{note}");
    assert!(
        selection
            .summary()
            .starts_with("PCSX2 will choose a BIOS itself"),
        "{}",
        selection.summary()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn exactly_one_file_not_in_the_catalogue_with_the_set_file_absent_is_chosen_by_pcsx2() {
    let root = fixture_root("fallback-one-unknown");
    let a = big_bios(5);
    write_bios(&root.join("bios"), "a.bin", &a);
    write_ini(&root, "[Filenames]\nBIOS = gone.bin\n");
    // Not in the catalogue: PCSX2 starts with it; EmuWiz does not call it verified.
    let selection = answer(&profile_at(&root), &[]);
    assert!(
        selection.fallback && selection.picks_itself,
        "{selection:?}"
    );
    assert_eq!(
        selection.legacy_state(),
        Pcsx2BiosVerification::EmulatorChooses
    );
    let words = selection.explain();
    assert!(
        words.contains("gone.bin")
            && words.contains("not in the catalogue")
            && words.contains("a.bin"),
        "{words}"
    );
    // In the catalogue it stays the verified fallback, as before.
    let verified = answer(&profile_at(&root), &[record_for("a", &a)]);
    assert!(!verified.picks_itself);
    assert_eq!(verified.legacy_state(), Pcsx2BiosVerification::Verified);
    // A file that IS set and present but not in the catalogue is still not this case.
    write_ini(&root, "[Filenames]\nBIOS = a.bin\n");
    let present = answer(&profile_at(&root), &[]);
    assert!(!present.picks_itself);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn nothing_in_the_folder_is_not_pcsx2_choosing_for_itself() {
    let root = fixture_root("fallback-none");
    fs::create_dir_all(root.join("bios")).unwrap();
    write_ini(&root, "[Filenames]\nBIOS = gone.bin\n");
    let selection = answer(&profile_at(&root), &[]);
    assert!(!selection.picks_itself);
    assert_eq!(selection.legacy_state(), Pcsx2BiosVerification::Missing);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_folder_for_pcsx2_to_choose_from_is_opened_read_only_only_when_not_visible() {
    let root = fixture_root("fallback-grant");
    let (a, b) = (big_bios(5), big_bios(6));
    write_bios(&root.join("bios"), "a.bin", &a);
    write_bios(&root.join("bios"), "b.bin", &b);
    write_ini(&root, "[Filenames]\nBIOS = gone.bin\n");
    let evidence = vec![record_for("a", &a), record_for("b", &b)];
    let profile = profile_at(&root);
    let selection = answer(&profile, &evidence);
    assert!(selection.picks_itself);
    let none = |_: &std::path::Path| FlatpakAccess::None;
    let folder = fs::canonicalize(root.join("bios")).unwrap();
    assert_eq!(
        pcsx2_bios_read_grants_with(&profile, &selection, &none),
        Ok(vec![lexical_normal(&selection.folder)]),
        "folder {folder:?}"
    );
    // Already visible (the user-wide `host` override, for one): nothing added.
    let seen = |_: &std::path::Path| FlatpakAccess::ReadWrite;
    assert_eq!(
        pcsx2_bios_read_grants_with(&profile, &selection, &seen),
        Ok(Vec::new())
    );
    fs::remove_dir_all(root).unwrap();
}

fn start_arguments(game: &std::path::Path, grants: &[PathBuf]) -> Vec<std::ffi::OsString> {
    let mut visibility = crate::launch::installation::VisibilityPlan::new();
    visibility.content(game);
    for grant in grants {
        visibility.read_only(grant, "the selected PCSX2 BIOS (read-only)");
    }
    crate::launch::installation::LaunchInstallation::flatpak("net.pcsx2.PCSX2")
        .unwrap()
        .wrap_arguments(&visibility, vec![game.as_os_str().to_owned()])
        .unwrap()
}

#[test]
fn links_in_the_folder_are_opened_as_files_when_few_and_as_folders_when_many() {
    // The owner's layout: the folder holds links to files in its parent.
    let root = fixture_root("fallback-links");
    let (a, b) = (big_bios(5), big_bios(6));
    let real = root.join("bios");
    write_bios(&real, "a.bin", &a);
    write_bios(&real, "b.bin", &b);
    let folder = real.join("ps2");
    fs::create_dir_all(&folder).unwrap();
    symlink(real.join("a.bin"), folder.join("a.bin")).unwrap();
    symlink(real.join("b.bin"), folder.join("b.bin")).unwrap();
    write_ini(
        &root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = gone.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&root);
    let evidence = [record_for("a", &a), record_for("b", &b)];
    let mut selection = answer(&profile, &evidence);
    assert!(selection.picks_itself, "{selection:?}");
    let none = |_: &std::path::Path| FlatpakAccess::None;
    let grants = pcsx2_bios_read_grants_with(&profile, &selection, &none).unwrap();
    let canonical = fs::canonicalize(&real).unwrap();
    // The folder, then the two real FILES: not the folder behind the links.
    assert!(
        grants.contains(&lexical_normal(&selection.folder)),
        "{grants:?}"
    );
    assert!(grants.contains(&canonical.join("a.bin")), "{grants:?}");
    assert!(grants.contains(&canonical.join("b.bin")), "{grants:?}");
    assert!(!grants.contains(&canonical), "{grants:?}");
    let game = root.join("games/ps2/game.iso");
    let arguments = start_arguments(&game, &grants);
    for file in ["a.bin", "b.bin"] {
        let wanted: std::ffi::OsString =
            format!("--filesystem={}:ro", canonical.join(file).display()).into();
        assert!(arguments.contains(&wanted), "{arguments:?}");
    }
    // The details say how many links and which way it goes.
    selection.count_links();
    let (_, details) = selection.choice_words().unwrap();
    assert!(
        details.contains("2 of the BIOS files there are links to files in 1 other folder")
            && details.contains(
                "EmuWiz opens some of those files or their folders read-only for this start"
            ),
        "{details}"
    );
    // Many links: the folders holding most are opened (at most three), and the
    // BIOS still starts with those that are readable.
    for i in 0..4 {
        let other = root.join(format!("store{i}"));
        for n in 0..3u8 {
            write_bios(&other, &format!("x{n}.bin"), &big_bios(20 + i * 3 + n));
            symlink(
                other.join(format!("x{n}.bin")),
                folder.join(format!("l{i}{n}.bin")),
            )
            .unwrap();
        }
    }
    let selection = answer(&profile, &evidence);
    let grants = pcsx2_bios_read_grants_with(&profile, &selection, &none).unwrap();
    // 14 links in five places: three stores are opened as folders, the rest
    // (the fourth store's three and the two in `bios`) are given singly.
    let store_dir = |i: usize| fs::canonicalize(root.join(format!("store{i}"))).unwrap();
    let opened: Vec<usize> = (0..4).filter(|i| grants.contains(&store_dir(*i))).collect();
    assert_eq!(opened.len(), 3, "{grants:?}");
    let single_files: Vec<&PathBuf> = grants
        .iter()
        .filter(|g| g.extension().is_some_and(|e| e == "bin"))
        .collect();
    for i in &opened {
        assert!(
            !single_files.iter().any(|g| g.starts_with(store_dir(*i))),
            "an opened store has no single files: {grants:?}"
        );
    }
    let closed = (0..4).find(|i| !opened.contains(i)).unwrap();
    assert_eq!(
        single_files
            .iter()
            .filter(|g| g.starts_with(store_dir(closed)))
            .count(),
        3,
        "the store left as a folder gives its 3 files singly: {grants:?}"
    );
    assert!(single_files.len() <= LINK_FILE_GRANT_LIMIT, "{grants:?}");
    // One folder that can never be opened (too close to the top of the disk)
    // is left out and named; the others still are given.
    let loose = PathBuf::from(format!("/tmp/pcsx2-loose-{}.bin", std::process::id()));
    fs::write(&loose, big_bios(90)).unwrap();
    symlink(&loose, folder.join("loose.bin")).unwrap();
    let selection = answer(&profile, &evidence);
    let grants = pcsx2_bios_read_grants_with(&profile, &selection, &none).unwrap();
    fs::remove_file(&loose).unwrap();
    assert!(
        !grants
            .iter()
            .any(|g| g.as_path() == std::path::Path::new("/tmp")),
        "{grants:?}"
    );
    assert!(grants.len() >= 4, "{grants:?}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn links_are_followed_even_when_the_sandbox_already_sees_the_folder() {
    // R1: the folder is PCSX2's own (nothing granted for it, never read-only),
    // but a link in it leads to a drive the sandbox cannot see.
    let root = fixture_root("fallback-own-links");
    let (a, b) = (big_bios(5), big_bios(6));
    let own_root = root.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    write_bios(&own_root.join("bios"), "a.bin", &a);
    let store = root.join("elsewhere");
    write_bios(&store, "b.bin", &b);
    symlink(store.join("b.bin"), own_root.join("bios/b.bin")).unwrap();
    write_ini(&own_root, "[Filenames]\nBIOS = gone.bin\n");
    let profile = profile_at(&own_root);
    let selection = answer(&profile, &[record_for("a", &a), record_for("b", &b)]);
    assert!(selection.picks_itself, "{selection:?}");
    let none = |_: &std::path::Path| FlatpakAccess::None;
    let grants = pcsx2_bios_read_grants_with(&profile, &selection, &none).unwrap();
    assert_eq!(
        grants,
        vec![fs::canonicalize(store.join("b.bin")).unwrap()],
        "only the file the link leads to; never PCSX2's own folder"
    );
    // A sandbox that already sees the folder AND the target needs nothing.
    let seen = |_: &std::path::Path| FlatpakAccess::ReadOnly;
    assert_eq!(
        pcsx2_bios_read_grants_with(&profile, &selection, &seen),
        Ok(Vec::new())
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn too_many_entries_is_its_own_state_not_a_wording_check() {
    let root = fixture_root("fallback-too-many");
    let folder = root.join("bios");
    fs::create_dir_all(&folder).unwrap();
    for n in 0..(super::MAX_FALLBACK_ENTRIES + 5) {
        fs::write(folder.join(format!("f{n}.txt")), b"x").unwrap();
    }
    write_ini(&root, "[Filenames]\nBIOS = gone.bin\n");
    let selection = answer(&profile_at(&root), &[]);
    assert!(!selection.picks_itself, "{selection:?}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_start_arguments_for_a_folder_pcsx2_chooses_from_are_exactly_these() {
    // From the settings the code finds the grants, and from the grants the
    // arguments of the start (the same VisibilityPlan the command builder uses).
    let root = fixture_root("fallback-args");
    let (a, b) = (big_bios(5), big_bios(6));
    let folder = root.join("bios/ps2");
    write_bios(&folder, "a.bin", &a);
    write_bios(&folder, "b.bin", &b);
    write_ini(
        &root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = gone.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&root);
    let selection = answer(&profile, &[record_for("a", &a), record_for("b", &b)]);
    let none = |_: &std::path::Path| FlatpakAccess::None;
    let grants = pcsx2_bios_read_grants_with(&profile, &selection, &none).unwrap();
    let game = root.join("games/ps2/game.iso");
    let mut visibility = crate::launch::installation::VisibilityPlan::new();
    visibility.content(&game);
    for grant in &grants {
        visibility.read_only(grant, "the selected PCSX2 BIOS (read-only)");
    }
    let arguments = crate::launch::installation::LaunchInstallation::flatpak("net.pcsx2.PCSX2")
        .unwrap()
        .wrap_arguments(&visibility, vec![game.clone().into_os_string()])
        .unwrap();
    let canonical = fs::canonicalize(&folder).unwrap();
    let mut expected: Vec<std::ffi::OsString> = vec![
        "run".into(),
        format!("--filesystem={}:ro", game.parent().unwrap().display()).into(),
        format!(
            "--filesystem={}:ro",
            lexical_normal(&selection.folder).display()
        )
        .into(),
    ];
    if canonical != lexical_normal(&selection.folder) {
        expected.push(format!("--filesystem={}:ro", canonical.display()).into());
    }
    expected.push("net.pcsx2.PCSX2".into());
    expected.push(game.into_os_string());
    assert_eq!(arguments, expected);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_folder_grant_is_never_a_drive_root_the_home_folder_or_a_parent_of_it() {
    use super::bios_folder_grant_is_safe;
    assert!(bios_folder_grant_is_safe(std::path::Path::new("/")).is_err());
    assert!(bios_folder_grant_is_safe(std::path::Path::new("/mnt")).is_err());
    assert!(bios_folder_grant_is_safe(std::path::Path::new("relative/bios")).is_err());
    assert!(bios_folder_grant_is_safe(std::path::Path::new("/mnt/a/../b")).is_err());
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        assert!(bios_folder_grant_is_safe(&home).is_err());
        if let Some(parent) = home.parent() {
            assert!(bios_folder_grant_is_safe(parent).is_err());
        }
    }
    let root = fixture_root("grant-plain");
    fs::create_dir_all(root.join("bios/ps2")).unwrap();
    assert!(bios_folder_grant_is_safe(&root.join("bios/ps2")).is_ok());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_missing_configured_file_counts_links_the_way_pcsx2_lists_them() {
    // PCSX2 lists files with `stat`, so a link to a BIOS-sized file is a
    // candidate; a dangling link is not.
    let root = fixture_root("fallback-link");
    let bytes = big_bios(7);
    let real = write_bios(&root.join("store"), "real.bin", &bytes);
    fs::create_dir_all(root.join("bios")).unwrap();
    symlink(&real, root.join("bios/link.bin")).unwrap();
    symlink("../gone.bin", root.join("bios/dangling.bin")).unwrap();
    write_ini(&root, "[Filenames]\nBIOS = gone.bin\n");
    let evidence = vec![record_for("real", &bytes)];
    let selection = answer(&profile_at(&root), &evidence);
    assert!(
        matches!(selection.outcome, Pcsx2BiosVerificationOutcome::Verified(_)),
        "{selection:?}"
    );
    assert!(selection.fallback);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_game_settings_bios_entry_is_honoured_like_pcsx2_does() {
    let root = fixture_root("per-game");
    let (global, game) = (big_bios(8), big_bios(9));
    write_bios(&root.join("bios"), "global.bin", &global);
    write_bios(&root.join("bios"), "game.bin", &game);
    write_ini(&root, "[Filenames]\nBIOS = global.bin\n");
    fs::create_dir_all(root.join("gamesettings")).unwrap();
    fs::write(
        root.join("gamesettings/SLUS-00001.ini"),
        "[Filenames]\nBIOS = game.bin\n",
    )
    .unwrap();
    let evidence = vec![record_for("global", &global), record_for("game", &game)];
    let inspected = inspect_pcsx2_game_with_firmware_evidence(
        &profile_at(&root),
        &Pcsx2GameRequest {
            verified_ps2_serial: Some("SLUS-00001".into()),
            verified_executable_crc: None,
            emulator_serial: None,
        },
        &evidence,
    );
    let Pcsx2BiosVerificationOutcome::Verified(v) = &inspected.bios_selection.outcome else {
        panic!("{:?}", inspected.bios_selection);
    };
    assert!(v.path.ends_with("game.bin"), "{:?}", v.path);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_bios_folder_that_does_not_answer_gives_up_instead_of_waiting() {
    // A FIFO as the folder's file would block a plain open; the folder itself
    // is local here, so this checks the contract the gate gives: a look that
    // returns `None` becomes `Unreadable`, never a hang.
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};
    let gate = super::bounded::BoundedGate::with_limits(
        Duration::from_millis(300),
        Duration::from_secs(1),
    );
    let (_keep, held) = channel::<()>();
    let started = Instant::now();
    let answered = gate.ask(
        std::path::Path::new("/net-bios-hang-test/bios"),
        move || held.recv().is_ok(),
    );
    assert!(answered.is_none());
    assert!(started.elapsed() < Duration::from_secs(3));
    // And the resolver turns exactly that into a plain answer.
    let selection = select_in_folder_with(
        &gate,
        std::path::Path::new("/net-bios-hang-test/bios"),
        None,
        &[],
    );
    assert!(matches!(
        selection.outcome,
        Pcsx2BiosVerificationOutcome::Unreadable { .. }
    ));
}

fn selected(profile: &Pcsx2Profile, evidence: &[FirmwareIdentityRecord]) -> Pcsx2BiosSelection {
    pcsx2_profile_bios_selection(profile, evidence)
}

#[test]
fn a_sandbox_is_given_only_the_selected_bios_file_and_what_it_leads_to() {
    let root = fixture_root("grants");
    let profile_root = root.join("cfg");
    let folder = root.join("bios/ps2");
    fs::create_dir_all(&folder).unwrap();
    write_bios(&root.join("bios"), "real.bin", BIOS_BYTES);
    symlink("../real.bin", folder.join("a.bin")).unwrap();
    // Unrelated links: one into a private folder, one that goes nowhere.
    fs::create_dir_all(root.join("private")).unwrap();
    fs::write(root.join("private/secret"), b"x").unwrap();
    symlink(root.join("private/secret"), folder.join("b.bin")).unwrap();
    symlink("nowhere", folder.join("c.bin")).unwrap();
    write_ini(
        &profile_root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = a.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&profile_root);
    let evidence = vec![record_for("synthetic", BIOS_BYTES)];
    let selection = selected(&profile, &evidence);
    assert!(matches!(
        selection.outcome,
        Pcsx2BiosVerificationOutcome::Verified(_)
    ));
    let grants = pcsx2_bios_read_grants(&profile, &selection, None).expect("grants");
    let real = |p: &std::path::Path| fs::canonicalize(p).unwrap();
    assert_eq!(
        grants,
        vec![
            real(&folder).join("a.bin"),
            real(&root.join("bios/real.bin"))
        ],
        "the path PCSX2 opens, and the real file: nothing else"
    );
    assert!(
        grants.iter().all(|g| !g.starts_with(root.join("private"))),
        "an unrelated link grants nothing"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn nothing_is_granted_inside_the_apps_own_folder() {
    let root = fixture_root("grants-own");
    let profile_root = root.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    write_bios(&profile_root.join("bios"), "own.bin", BIOS_BYTES);
    write_ini(&profile_root, "[Filenames]\nBIOS = own.bin\n");
    let profile = profile_at(&profile_root);
    let evidence = vec![record_for("synthetic", BIOS_BYTES)];
    let selection = selected(&profile, &evidence);
    assert!(matches!(
        selection.outcome,
        Pcsx2BiosVerificationOutcome::Verified(_)
    ));
    let grants =
        pcsx2_bios_read_grants(&profile, &selection, Some("net.pcsx2.PCSX2")).expect("grants");
    assert!(grants.is_empty(), "{grants:?}");
    assert!(selection.read_only_note.is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_custom_folder_without_write_access_says_so_in_one_line() {
    let root = fixture_root("grants-note");
    let profile_root = root.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    let folder = root.join("shared-bios");
    write_bios(&folder, "x.bin", BIOS_BYTES);
    write_ini(
        &profile_root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = x.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&profile_root);
    let evidence = vec![record_for("synthetic", BIOS_BYTES)];
    let selection = selected(&profile, &evidence);
    let note = selection.read_only_note.clone().expect("a note");
    assert!(selection.explain().contains(&note), "the details carry it");
    assert_eq!(note, super::PCSX2_READ_ONLY_FOLDER_WORDS);
    assert!(note.contains("MEC or NVRAM") && note.contains("language and clock are not saved"));
    assert!(!note.contains('\n'));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_backslash_in_the_bios_path_refuses_the_grant_with_the_reason() {
    let root = fixture_root("grants-backslash");
    let profile_root = root.join("cfg");
    let folder = root.join("bios");
    write_bios(&folder, "a\\b.bin", BIOS_BYTES);
    write_ini(
        &profile_root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = a\\b.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&profile_root);
    let evidence = vec![record_for("synthetic", BIOS_BYTES)];
    let selection = selected(&profile, &evidence);
    let error = pcsx2_bios_read_grants(&profile, &selection, None).unwrap_err();
    assert!(error.contains("backslash"), "{error}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn what_the_sandbox_already_has_is_never_lowered() {
    let entries = |list: &[&str]| list.iter().map(|e| e.to_string()).collect::<Vec<_>>();
    let path = std::path::Path::new("/mnt/usbdrive/bios/ps2/a.bin");
    let home = std::path::Path::new("/home/someone");
    assert_eq!(
        access_from_entries(&entries(&["/mnt/local", "/mnt/games:rw"]), path, Some(home)),
        FlatpakAccess::None
    );
    assert_eq!(
        access_from_entries(&entries(&["/mnt/usbdrive"]), path, Some(home)),
        FlatpakAccess::ReadWrite
    );
    assert_eq!(
        access_from_entries(&entries(&["/mnt/usbdrive/bios:ro"]), path, Some(home)),
        FlatpakAccess::ReadOnly
    );
    assert_eq!(
        access_from_entries(&entries(&["host"]), path, Some(home)),
        FlatpakAccess::ReadWrite
    );
    assert_eq!(
        access_from_entries(
            &entries(&["/mnt/usbdrive", "!/mnt/usbdrive/bios"]),
            path,
            Some(home)
        ),
        FlatpakAccess::None
    );
    assert_eq!(
        access_from_entries(
            &entries(&["home"]),
            std::path::Path::new("/home/someone/x"),
            Some(home)
        ),
        FlatpakAccess::ReadWrite
    );
    assert_eq!(
        flatpak_app_id_of(std::path::Path::new(
            "/home/u/.var/app/net.pcsx2.PCSX2/config/PCSX2"
        ))
        .as_deref(),
        Some("net.pcsx2.PCSX2")
    );
}

#[test]
fn a_file_and_a_link_to_it_are_one_bios_not_two() {
    let root = fixture_root("one-bios");
    let profile_root = root.join("cfg");
    let folder = root.join("bios");
    let bytes = big_bios(7);
    write_bios(&folder, "real.bin", &bytes);
    symlink("real.bin", folder.join("alias.bin")).unwrap();
    write_ini(
        &profile_root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = gone.bin\n",
            folder.display()
        ),
    );
    let evidence = vec![record_for("synthetic", &bytes)];
    let selection = selected(&profile_at(&profile_root), &evidence);
    assert_eq!(
        selection.finding(),
        Pcsx2BiosFinding::VerifiedThroughFallback
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_bios_folder_is_found_in_a_settings_file_with_hundreds_of_other_keys() {
    let root = fixture_root("big-ini");
    let profile_root = root.join("cfg");
    let mut text = String::from("[Other]\n");
    for index in 0..400 {
        text.push_str(&format!("Key{index} = {index}\n"));
    }
    text.push_str("[Folders]\nBios = /somewhere/else/bios\n[Filenames]\nBIOS = x.bin\n");
    write_ini(&profile_root, &text);
    let profile = profile_at(&profile_root);
    let config = inspect_pcsx2_config(&pcsx2_global_config_path(&profile.configuration_path));
    assert_eq!(
        pcsx2_bios_folder(&profile.configuration_path, &config),
        PathBuf::from("/somewhere/else/bios")
    );
    assert_eq!(configured_bios_filename(&config), Some("x.bin"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_unready_bios_never_starts_play_in_a_sandbox_that_cannot_see_the_folder() {
    let root = fixture_root("grants-ambiguous");
    let profile_root = root.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    let folder = root.join("shared-bios");
    write_bios(&folder, "one.bin", &big_bios(1));
    write_bios(&folder, "two.bin", &big_bios(2));
    write_ini(
        &profile_root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = missing.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&profile_root);
    let evidence = vec![
        record_for("one", &big_bios(1)),
        record_for("two", &big_bios(2)),
    ];
    let selection = selected(&profile, &evidence);
    assert!(matches!(
        selection.outcome,
        Pcsx2BiosVerificationOutcome::Ambiguous { .. }
    ));
    // PCSX2 chooses a BIOS itself: the sandbox is given the folder, read-only.
    assert!(selection.picks_itself);
    let grants = pcsx2_bios_read_grants(&profile, &selection, Some("net.pcsx2.PCSX2")).unwrap();
    assert!(
        grants.contains(&lexical_normal(&selection.folder)),
        "{grants:?}"
    );
    // Nothing BIOS-sized in the folder and the set file absent: still refused.
    let empty = fixture_root("grants-nothing");
    let empty_profile_root = empty.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    write_bios(&empty.join("shared-bios"), "small.bin", BIOS_BYTES);
    write_ini(
        &empty_profile_root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = missing.bin\n",
            empty.join("shared-bios").display()
        ),
    );
    let empty_profile = profile_at(&empty_profile_root);
    let empty_selection = selected(&empty_profile, &[]);
    assert!(!empty_selection.picks_itself);
    let error = pcsx2_bios_read_grants(&empty_profile, &empty_selection, Some("net.pcsx2.PCSX2"))
        .unwrap_err();
    assert_eq!(error, empty_selection.summary());
    fs::remove_dir_all(empty).unwrap();
    // Through the launch binding, as Play asks.
    let binding = Ok(crate::patch_manager::Pcsx2NativeLaunchBinding {
        executable: PathBuf::from("/usr/bin/flatpak"),
        user_directory_mode: crate::patch_manager::Pcsx2UserDirectoryMode::FlatpakSandbox,
        installation: crate::launch::installation::LaunchInstallation::flatpak("net.pcsx2.PCSX2")
            .unwrap(),
    });
    assert!(
        crate::launch::pcsx2_command::pcsx2_bios_grants_for(&binding, &profile, &selection).is_ok()
    );
    // A folder that is the app's own needs no grant, whatever the answer.
    let own = fixture_root("grants-ambiguous-own");
    let own_profile_root = own.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    write_bios(&own_profile_root.join("bios"), "a.bin", &big_bios(1));
    write_bios(&own_profile_root.join("bios"), "b.bin", &big_bios(2));
    let own_profile = profile_at(&own_profile_root);
    let own_selection = selected(&own_profile, &evidence);
    assert_eq!(
        pcsx2_bios_read_grants(&own_profile, &own_selection, Some("net.pcsx2.PCSX2")),
        Ok(Vec::new())
    );
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(own).unwrap();
}

#[test]
fn a_bios_folder_reached_through_a_link_is_refused_with_the_reason() {
    let root = fixture_root("grants-linkfolder");
    let profile_root = root.join("cfg");
    let real = root.join("real-bios");
    write_bios(&real, "x.bin", BIOS_BYTES);
    symlink(&real, root.join("linked-bios")).unwrap();
    write_ini(
        &profile_root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = x.bin\n",
            root.join("linked-bios").display()
        ),
    );
    let profile = profile_at(&profile_root);
    let evidence = vec![record_for("synthetic", BIOS_BYTES)];
    let selection = selected(&profile, &evidence);
    let error = pcsx2_bios_read_grants(&profile, &selection, None).unwrap_err();
    assert!(error.contains("reached through a link"), "{error}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn existing_sandbox_access_is_judged_in_flatpaks_own_order() {
    let entries = |list: &[&str]| list.iter().map(|e| e.to_string()).collect::<Vec<_>>();
    let home = Some(std::path::Path::new("/home/u"));
    let path = std::path::Path::new("/mnt/usbdrive/bios/a.bin");
    // `host` and the reset stand in different files: the reset drops what the
    // earlier file gave.
    let no_dirs: std::collections::HashMap<String, PathBuf> = Default::default();
    let layered = |layers: &[&[&str]]| {
        let layers: Vec<Vec<String>> = layers.iter().map(|l| entries(l)).collect();
        access_from_entries_resolving(&layers, path, home, &no_dirs, &|_| None)
    };
    assert_eq!(layered(&[&["host"], &["!host:reset"]]), FlatpakAccess::None);
    assert_eq!(
        layered(&[&["host"], &["!host:reset", "/mnt/usbdrive:ro"]]),
        FlatpakAccess::ReadOnly
    );
    for reserved in [
        "/tmp/x/a.bin",
        "/var/x/a.bin",
        "/root/a.bin",
        "/run/user/1000/a.bin",
    ] {
        assert_eq!(
            access_from_entries(
                &entries(&["host", "/tmp", "/var"]),
                std::path::Path::new(reserved),
                home
            ),
            FlatpakAccess::None,
            "{reserved}"
        );
    }
    assert_eq!(
        access_from_entries(
            &entries(&["host"]),
            std::path::Path::new("/run/media/u/d/a.bin"),
            home
        ),
        FlatpakAccess::ReadWrite
    );
}

#[test]
fn a_backslash_matters_only_when_a_grant_is_needed() {
    let root = fixture_root("grants-backslash-own");
    let profile_root = root.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    write_bios(&profile_root.join("bios"), "a\\b.bin", BIOS_BYTES);
    write_ini(&profile_root, "[Filenames]\nBIOS = a\\b.bin\n");
    let profile = profile_at(&profile_root);
    let evidence = vec![record_for("synthetic", BIOS_BYTES)];
    let selection = selected(&profile, &evidence);
    assert_eq!(
        pcsx2_bios_read_grants(&profile, &selection, Some("net.pcsx2.PCSX2")),
        Ok(Vec::new())
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_link_in_the_apps_own_folder_that_points_outside_is_still_made_visible() {
    let root = fixture_root("grants-own-link");
    let profile_root = root.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    let outside = root.join("usb-drive");
    write_bios(&outside, "real.bin", BIOS_BYTES);
    let own_bios = profile_root.join("bios");
    fs::create_dir_all(&own_bios).unwrap();
    symlink(outside.join("real.bin"), own_bios.join("a.bin")).unwrap();
    write_ini(&profile_root, "[Filenames]\nBIOS = a.bin\n");
    let profile = profile_at(&profile_root);
    let evidence = vec![record_for("synthetic", BIOS_BYTES)];
    let selection = selected(&profile, &evidence);
    assert!(matches!(
        selection.outcome,
        Pcsx2BiosVerificationOutcome::Verified(_)
    ));
    let none = |_: &std::path::Path| FlatpakAccess::None;
    let grants = pcsx2_bios_read_grants_with(&profile, &selection, &none).unwrap();
    assert_eq!(
        grants,
        vec![fs::canonicalize(outside.join("real.bin")).unwrap()],
        "the file inside the app's folder needs nothing; the real file outside does"
    );
    // Read-write access to the drive already there: nothing is added.
    let writable = |_: &std::path::Path| FlatpakAccess::ReadWrite;
    assert!(
        pcsx2_bios_read_grants_with(&profile, &selection, &writable)
            .unwrap()
            .is_empty()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_uncertain_bios_is_not_refused_when_the_sandbox_already_sees_the_folder_read_only() {
    let root = fixture_root("grants-uncertain");
    let profile_root = root.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    let folder = root.join("shared-bios");
    write_bios(&folder, "one.bin", &big_bios(1));
    write_bios(&folder, "two.bin", &big_bios(2));
    write_ini(
        &profile_root,
        &format!("[Folders]\nBios = {}\n", folder.display()),
    );
    let profile = profile_at(&profile_root);
    let evidence = vec![
        record_for("one", &big_bios(1)),
        record_for("two", &big_bios(2)),
    ];
    let selection = selected(&profile, &evidence);
    assert!(matches!(
        selection.outcome,
        Pcsx2BiosVerificationOutcome::Ambiguous { .. }
    ));
    let read_only = |_: &std::path::Path| FlatpakAccess::ReadOnly;
    assert_eq!(
        pcsx2_bios_read_grants_with(&profile, &selection, &read_only),
        Ok(Vec::new())
    );
    let none = |_: &std::path::Path| FlatpakAccess::None;
    // Not visible: the folder is opened read-only for this start (PCSX2 lists it itself).
    let grants = pcsx2_bios_read_grants_with(&profile, &selection, &none).unwrap();
    assert!(
        grants.contains(&lexical_normal(&selection.folder)),
        "{grants:?}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn access_added_by_the_user_and_removed_by_the_user_follow_flatpaks_order() {
    let entries = |list: &[&str]| list.iter().map(|e| e.to_string()).collect::<Vec<_>>();
    let home = Some(std::path::Path::new("/home/u"));
    let path = std::path::Path::new("/mnt/usbdrive/bios/a.bin");
    // System manifest, system overrides, then the user's overrides.
    assert_eq!(
        access_from_entries(&entries(&["/mnt/usbdrive", "!/mnt/usbdrive"]), path, home),
        FlatpakAccess::None,
        "the user removed what the system gave"
    );
    assert_eq!(
        access_from_entries(&entries(&["/mnt/other", "/mnt/usbdrive:ro"]), path, home),
        FlatpakAccess::ReadOnly,
        "the user added it"
    );
}

fn linked_folder_fixture(name: &str) -> (PathBuf, PathBuf, Pcsx2Profile, Pcsx2BiosSelection) {
    let root = fixture_root(name);
    let profile_root = root.join("cfg");
    let real = root.join("real-bios");
    write_bios(&real, "x.bin", BIOS_BYTES);
    symlink(&real, root.join("linked-bios")).unwrap();
    write_ini(
        &profile_root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = x.bin\n",
            root.join("linked-bios").display()
        ),
    );
    let profile = profile_at(&profile_root);
    let evidence = vec![record_for("synthetic", BIOS_BYTES)];
    let selection = selected(&profile, &evidence);
    (root, fs::canonicalize(real).unwrap(), profile, selection)
}

#[test]
fn a_linked_folder_the_sandbox_already_sees_read_only_is_allowed() {
    let (root, _real, profile, selection) = linked_folder_fixture("grants-link-ro");
    let read_only = |_: &std::path::Path| FlatpakAccess::ReadOnly;
    assert_eq!(
        pcsx2_bios_read_grants_with(&profile, &selection, &read_only),
        Ok(Vec::new())
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_linked_folder_with_access_to_the_real_place_only_is_refused() {
    let (root, real, profile, selection) = linked_folder_fixture("grants-link-real-only");
    let real_only = move |path: &std::path::Path| {
        if path.starts_with(&real) {
            FlatpakAccess::ReadOnly
        } else {
            FlatpakAccess::None
        }
    };
    let error = pcsx2_bios_read_grants_with(&profile, &selection, &real_only).unwrap_err();
    assert!(error.contains("reached through a link"), "{error}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn dot_dot_cannot_hide_a_share_from_the_gate() {
    use std::path::Path;
    assert_eq!(
        lexical_normal(Path::new("/home/u/a/../../../mnt/nas/bios")),
        Path::new("/mnt/nas/bios"),
        "the folded path starts at the share, so the gate treats it as remote"
    );
}

#[test]
fn the_read_only_words_are_the_same_when_pcsx2_chooses_and_absent_with_write_access() {
    let root = fixture_root("chooses-note");
    let profile_root = root.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    let folder = root.join("shared-bios");
    let (a, b) = (big_bios(5), big_bios(6));
    write_bios(&folder, "a.bin", &a);
    write_bios(&folder, "b.bin", &b);
    write_ini(
        &profile_root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = gone.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&profile_root);
    let selection = selected(&profile, &[record_for("a", &a), record_for("b", &b)]);
    assert!(selection.picks_itself, "{selection:?}");
    let (_, details) = selection.choice_words().unwrap();
    assert!(
        details.contains(super::PCSX2_READ_ONLY_FOLDER_WORDS),
        "{details}"
    );
    assert_eq!(details.matches("MEC or NVRAM").count(), 1);
    // PCSX2's own folder is writable: no note.
    let own_root = root.join("own/.var/app/net.pcsx2.PCSX2/config/PCSX2");
    write_bios(&own_root.join("bios"), "a.bin", &a);
    write_bios(&own_root.join("bios"), "b.bin", &b);
    write_ini(&own_root, "[Filenames]\nBIOS = gone.bin\n");
    let own = selected(
        &profile_at(&own_root),
        &[record_for("a", &a), record_for("b", &b)],
    );
    assert!(own.picks_itself && own.read_only_note.is_none());
    let (_, own_details) = own.choice_words().unwrap();
    assert!(!own_details.contains("MEC or NVRAM"), "{own_details}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn existing_read_write_access_never_becomes_a_read_only_argument() {
    let root = fixture_root("rw-never-ro");
    let (a, b) = (big_bios(5), big_bios(6));
    let real = root.join("bios");
    write_bios(&real, "a.bin", &a);
    write_bios(&real, "b.bin", &b);
    let folder = real.join("ps2");
    fs::create_dir_all(&folder).unwrap();
    symlink(real.join("a.bin"), folder.join("a.bin")).unwrap();
    symlink(real.join("b.bin"), folder.join("b.bin")).unwrap();
    write_ini(
        &root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = gone.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&root);
    let selection = answer(&profile, &[record_for("a", &a), record_for("b", &b)]);
    // A writable PARENT of everything (the user-wide override, or a bigger
    // grant) covers the folder and the files the links lead to.
    let root_rw = fs::canonicalize(&root).unwrap();
    let root_plain = root.clone();
    let rw = move |path: &std::path::Path| {
        if path.starts_with(&root_rw) || path.starts_with(&root_plain) {
            FlatpakAccess::ReadWrite
        } else {
            FlatpakAccess::None
        }
    };
    assert_eq!(
        pcsx2_bios_read_grants_with(&profile, &selection, &rw),
        Ok(Vec::new())
    );
    // Only what is NOT writable is granted, and only read-only: a link to a
    // file outside the writable parent gives exactly that file.
    let outside = fixture_root("rw-never-ro-outside");
    write_bios(&outside, "c.bin", &big_bios(7));
    symlink(outside.join("c.bin"), folder.join("c.bin")).unwrap();
    let selection = answer(&profile, &[record_for("a", &a), record_for("b", &b)]);
    let grants = pcsx2_bios_read_grants_with(&profile, &selection, &rw).unwrap();
    assert_eq!(
        grants,
        vec![fs::canonicalize(outside.join("c.bin")).unwrap()]
    );
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(outside).unwrap();
}

#[test]
fn many_links_into_two_folders_each_file_goes_with_its_own_folder() {
    let root = fixture_root("links-two-folders");
    let (a, b) = (big_bios(5), big_bios(6));
    let folder = root.join("bios/ps2");
    fs::create_dir_all(&folder).unwrap();
    for store in ["s0", "s1"] {
        for n in 0..5u8 {
            let path = write_bios(&root.join(store), &format!("x{n}.bin"), &big_bios(30 + n));
            symlink(&path, folder.join(format!("{store}{n}.bin"))).unwrap();
        }
    }
    write_ini(
        &root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = gone.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&root);
    let mut selection = answer(&profile, &[record_for("a", &a), record_for("b", &b)]);
    let none = |_: &std::path::Path| FlatpakAccess::None;
    let grants = pcsx2_bios_read_grants_with(&profile, &selection, &none).unwrap();
    for store in ["s0", "s1"] {
        assert!(
            grants.contains(&fs::canonicalize(root.join(store)).unwrap()),
            "{grants:?}"
        );
    }
    // The details count the same links the start looked at.
    selection.count_links();
    assert_eq!((selection.link_files, selection.link_folders), (10, 2));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_link_target_a_grant_cannot_carry_is_left_out_itself() {
    let root = fixture_root("links-odd-name");
    let a = big_bios(5);
    let folder = root.join("bios/ps2");
    fs::create_dir_all(&folder).unwrap();
    let odd = write_bios(&root.join("store"), "odd:name.bin", &big_bios(8));
    let fine = write_bios(&root.join("store"), "fine.bin", &big_bios(9));
    symlink(&odd, folder.join("odd.bin")).unwrap();
    symlink(&fine, folder.join("fine.bin")).unwrap();
    write_ini(
        &root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = gone.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&root);
    let selection = answer(&profile, &[record_for("a", &a)]);
    assert!(selection.picks_itself, "{selection:?}");
    let none = |_: &std::path::Path| FlatpakAccess::None;
    let grants = pcsx2_bios_read_grants_with(&profile, &selection, &none).unwrap();
    assert!(
        grants.contains(&fs::canonicalize(&fine).unwrap()),
        "{grants:?}"
    );
    assert!(
        !grants
            .iter()
            .any(|g| g.to_string_lossy().contains("odd:name")),
        "{grants:?}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_private_home_folder_is_never_opened_as_a_folder_for_a_bios() {
    use super::home_private_folder;
    let home = std::path::Path::new("/home/someone");
    for private in [
        "/home/someone/.config/x",
        "/home/someone/.ssh",
        "/home/someone/.local/share/y",
        "/home/someone/.gnupg",
        "/home/someone/Documents",
        "/home/someone/Desktop/bios",
        "/home/someone/Downloads",
    ] {
        assert!(
            home_private_folder(
                std::path::Path::new(private),
                home,
                &Default::default(),
                &|_| None
            ),
            "{private}"
        );
    }
    for fine in [
        "/home/someone/games/bios",
        "/home/someone",
        "/mnt/usbdrive/bios",
        "/home/other/.config",
    ] {
        assert!(
            !home_private_folder(
                std::path::Path::new(fine),
                home,
                &Default::default(),
                &|_| None
            ),
            "{fine}"
        );
    }
}

/// The two real isolated starts, rebuilt in a fixture: the arguments the code
/// makes must be exactly what those starts were given (run-args.txt of the
/// cases `ownerchoose` and `linkfiles`).
#[test]
fn the_arguments_equal_those_of_the_two_real_starts() {
    let game = |root: &std::path::Path| root.join("games/ps2/Shadow/Shadow.iso");
    let none = |_: &std::path::Path| FlatpakAccess::None;
    let render = |game: &std::path::Path, grants: &[PathBuf]| -> Vec<String> {
        start_arguments(game, grants)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    };

    // Case ownerchoose: 80 BIOS files in ps2/, every one a relative link to `..`.
    let root = fixture_root("real-start-owner");
    let bios = root.join("[BIOS]/bios");
    let ps2 = bios.join("ps2");
    fs::create_dir_all(&ps2).unwrap();
    let mut records = Vec::new();
    for n in 0..80u8 {
        let bytes = big_bios(n);
        write_bios(&bios, &format!("b{n}.bin"), &bytes);
        symlink(format!("../b{n}.bin"), ps2.join(format!("b{n}.bin"))).unwrap();
        if n < 2 {
            records.push(record_for("x", &bytes));
        }
    }
    write_ini(
        &root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = ps2-0200ed-20040614.bin\n",
            ps2.display()
        ),
    );
    let profile = profile_at(&root);
    let selection = answer(&profile, &records);
    assert!(selection.picks_itself, "{selection:?}");
    let grants = pcsx2_bios_read_grants_with(&profile, &selection, &none).unwrap();
    let iso = game(&root);
    let canonical = |p: &std::path::Path| fs::canonicalize(p).unwrap().display().to_string();
    assert_eq!(
        render(&iso, &grants),
        vec![
            "run".to_string(),
            format!("--filesystem={}:ro", iso.parent().unwrap().display()),
            format!("--filesystem={}:ro", lexical_normal(&ps2).display()),
            format!("--filesystem={}:ro", canonical(&bios)),
            "net.pcsx2.PCSX2".to_string(),
            iso.display().to_string(),
        ],
        "ownerchoose: game folder, the ps2 folder, the folder the links lead to"
    );
    fs::remove_dir_all(&root).unwrap();

    // Case linkfiles: three absolute links to files in one other folder.
    let root = fixture_root("real-start-linkfiles");
    let store = root.join("[BIOS]/bios");
    let dir = root.join("biosdir");
    fs::create_dir_all(&dir).unwrap();
    let names = [
        "ps2_scph50008.bin",
        "ps2_scph75000.bin",
        "ps2_scph90005_0220.bin",
    ];
    for (n, name) in names.iter().enumerate() {
        write_bios(&store, name, &big_bios(100 + n as u8));
        symlink(store.join(name), dir.join(name)).unwrap();
    }
    write_ini(
        &root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = ps2-0200ed-20040614.bin\n",
            dir.display()
        ),
    );
    let profile = profile_at(&root);
    let selection = answer(&profile, &[]);
    assert!(selection.picks_itself, "{selection:?}");
    let grants = pcsx2_bios_read_grants_with(&profile, &selection, &none).unwrap();
    let iso = game(&root);
    let mut expected = vec![
        "run".to_string(),
        format!("--filesystem={}:ro", iso.parent().unwrap().display()),
        format!("--filesystem={}:ro", lexical_normal(&dir).display()),
    ];
    for name in names {
        expected.push(format!("--filesystem={}:ro", canonical(&store.join(name))));
    }
    expected.push("net.pcsx2.PCSX2".to_string());
    expected.push(iso.display().to_string());
    assert_eq!(
        render(&iso, &grants),
        expected,
        "linkfiles: game folder, the folder, then the three real files"
    );
    fs::remove_dir_all(&root).unwrap();
}

/// A folder PCSX2 can already write, said in a way the plain text comparison
/// misses: never a `:ro` grant and no read-only note. The fixture lives under a
/// temporary folder (which Flatpak never shows an app), so the access closure
/// moves the fixture root to the invented `/mnt/t` before it judges a path;
/// `resolve` pretends to follow links there.
fn assert_writable_folder_is_left_alone(
    root: &std::path::Path,
    folder: &std::path::Path,
    home: &str,
    entries: &[&str],
    resolve: fn(&std::path::Path) -> Option<PathBuf>,
) {
    let profile_root = root.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    write_bios(folder, "x.bin", BIOS_BYTES);
    write_ini(
        &profile_root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = x.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&profile_root);
    let selection = selected(&profile, &[record_for("synthetic", BIOS_BYTES)]);
    assert!(matches!(
        selection.outcome,
        Pcsx2BiosVerificationOutcome::Verified(_)
    ));
    let (plain, real) = (root.to_path_buf(), fs::canonicalize(root).unwrap());
    let home = PathBuf::from(home);
    let entries: Vec<String> = entries.iter().map(|e| e.to_string()).collect();
    let no_dirs: std::collections::HashMap<String, PathBuf> = Default::default();
    let access = move |path: &std::path::Path| {
        let moved = path
            .strip_prefix(&real)
            .or_else(|_| path.strip_prefix(&plain))
            .map(|rest| std::path::Path::new("/mnt/t").join(rest))
            .unwrap_or_else(|_| path.to_path_buf());
        access_from_entries_resolving(
            std::slice::from_ref(&entries),
            &moved,
            Some(&home),
            &no_dirs,
            &resolve,
        )
    };
    let grants = pcsx2_bios_read_grants_with(&profile, &selection, &access).unwrap();
    assert!(
        grants.is_empty(),
        "never a read-only grant for a writable folder: {grants:?}"
    );
    assert!(pcsx2_bios_read_only_note_with(&profile, &selection, &access).is_none());
}

fn pretend_link(p: &std::path::Path) -> Option<PathBuf> {
    p.strip_prefix("/mnt/t/shortcut")
        .ok()
        .map(|rest| std::path::Path::new("/mnt/t/shared-bios").join(rest))
}

fn pretend_home_link(p: &std::path::Path) -> Option<PathBuf> {
    p.strip_prefix("/mnt/t/homelink")
        .ok()
        .map(|rest| std::path::Path::new("/mnt/t/data").join(rest))
}

fn no_links(_: &std::path::Path) -> Option<PathBuf> {
    None
}

#[test]
fn a_permission_written_through_a_link_never_turns_a_writable_folder_read_only() {
    let root = fixture_root("w1-link");
    let folder = root.join("shared-bios");
    assert_writable_folder_is_left_alone(
        &root,
        &folder,
        "/mnt/t/nohome",
        &["/mnt/t/shortcut:rw"],
        pretend_link,
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_linked_home_folder_never_turns_a_writable_folder_read_only() {
    let root = fixture_root("w1-home");
    let folder = root.join("data/u/bios");
    assert_writable_folder_is_left_alone(
        &root,
        &folder,
        "/mnt/t/homelink/u",
        &["home"],
        pretend_home_link,
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_xdg_documents_name_never_turns_a_writable_folder_read_only() {
    let root = fixture_root("w1-xdg");
    let folder = root.join("home/Documents/bios");
    assert_writable_folder_is_left_alone(
        &root,
        &folder,
        "/mnt/t/home",
        &["xdg-documents"],
        no_links,
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn details_name_how_many_odd_links_are_not_opened_one_by_one() {
    let root = fixture_root("f9-odd");
    let a = big_bios(5);
    let folder = root.join("bios/ps2");
    fs::create_dir_all(&folder).unwrap();
    let odd = write_bios(&root.join("store"), "odd:name.bin", &big_bios(8));
    let fine = write_bios(&root.join("store"), "fine.bin", &big_bios(9));
    symlink(&odd, folder.join("odd.bin")).unwrap();
    symlink(&fine, folder.join("fine.bin")).unwrap();
    write_ini(
        &root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = gone.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&root);
    let mut selection = answer(&profile, &[record_for("a", &a)]);
    selection.count_links();
    let (_, details) = selection.choice_words().unwrap();
    assert!(
        details.contains(
            "EmuWiz opens some of those files or their folders read-only for this start."
        ),
        "{details}"
    );
    assert!(
        details.contains("1 of them has a name a sandbox grant cannot carry"),
        "{details}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_file_of_the_right_size_without_the_bios_marker_is_not_a_bios_pcsx2_can_pick() {
    let root = fixture_root("no-marker");
    let folder = root.join("bios");
    // Right size, no ROMDIR/ROMVER: not a BIOS.
    write_bios(&folder, "photo.bin", &vec![7u8; 4 * 1024 * 1024]);
    write_ini(
        &root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = gone.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&root);
    let selection = answer(&profile, &[]);
    assert!(
        matches!(selection.outcome, Pcsx2BiosVerificationOutcome::Missing),
        "{selection:?}"
    );
    assert!(!selection.picks_itself);
    // The same size WITH the marker is what PCSX2 may pick, unverified.
    write_bios(&folder, "photo.bin", &big_bios(3));
    let selection = answer(&profile, &[]);
    assert!(selection.picks_itself, "{selection:?}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_healthy_bios_is_answered_and_offered_while_three_permission_places_hang() {
    use super::bounded::{BoundedGate, Class};
    let root = fixture_root("three-dead-places");
    let profile_root = root.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    let folder = root.join("shared-bios");
    write_bios(&folder, "x.bin", BIOS_BYTES);
    write_ini(
        &profile_root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = x.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&profile_root);
    let started = std::time::Instant::now();
    let selection = selected(&profile, &[record_for("synthetic", BIOS_BYTES)]);
    assert!(matches!(
        selection.outcome,
        Pcsx2BiosVerificationOutcome::Verified(_)
    ));
    // Every permission-rule question goes to three places that never answer.
    let dead = BoundedGate::with_limits_for(
        Class::Probe,
        std::time::Duration::from_millis(100),
        std::time::Duration::from_millis(400),
    );
    let access = move |_: &std::path::Path| {
        for place in ["/mnt/t/dead-a", "/mnt/t/dead-b", "/mnt/t/dead-c"] {
            let _ = dead.ask(std::path::Path::new(place), || {
                std::thread::sleep(std::time::Duration::from_secs(3))
            });
        }
        FlatpakAccess::None
    };
    // Play is offered (the grants are made), the BIOS file is among them.
    let grants = pcsx2_bios_read_grants_with(&profile, &selection, &access).expect("grants");
    assert!(!grants.is_empty(), "{grants:?}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn many_bios_sized_files_without_the_marker_are_not_confirmed_and_play_stays_offered() {
    let root = fixture_root("many-no-marker");
    let folder = root.join("bios");
    fs::create_dir_all(&folder).unwrap();
    for n in 0..17 {
        // Sparse files of BIOS size; the marker is looked for in their first bytes only.
        let file = fs::File::create(folder.join(format!("f{n}.bin"))).unwrap();
        file.set_len(4 * 1024 * 1024).unwrap();
    }
    write_ini(
        &root,
        &format!(
            "[Folders]\nBios = {}\n[Filenames]\nBIOS = gone.bin\n",
            folder.display()
        ),
    );
    let profile = profile_at(&root);
    let selection = answer(&profile, &[]);
    assert!(
        selection.picks_itself,
        "Play stays offered, with the warning: {selection:?}"
    );
    let (_, details) = selection.choice_words().unwrap();
    assert!(
        details.contains("could not confirm a BIOS there"),
        "{details}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_bios_marker_follows_pcsx2s_own_table_walk() {
    let root = fixture_root("marker-walk");
    let table = |at: usize, names: &[&[u8]]| {
        let mut bytes = vec![0xAAu8; 4 * 1024 * 1024];
        for (n, name) in names.iter().enumerate() {
            let start = at + n * 16;
            bytes[start..start + 16].fill(0);
            bytes[start..start + name.len()].copy_from_slice(name);
        }
        bytes[at + names.len() * 16..at + names.len() * 16 + 16].fill(0);
        bytes
    };
    let check = |name: &str, bytes: Vec<u8>| {
        let path = write_bios(&root, name, &bytes);
        super::has_ps2_bios_marker(&path) == super::BiosMarker::Found
    };
    // RESET far in (the owner's real files have it at 10112 at most) still counts.
    assert!(check(
        "late.bin",
        table(10112, &[b"RESET", b"ROMDIR", b"EXTINFO", b"ROMVER"])
    ));
    assert!(check(
        "later.bin",
        table(3 * 1024 * 1024, &[b"RESET", b"ROMVER"])
    ));
    // No RESET, or no ROMVER before the empty entry, or the names only as text.
    assert!(!check("noreset.bin", table(256, &[b"ROMDIR", b"ROMVER"])));
    assert!(!check("nover.bin", table(256, &[b"RESET", b"ROMDIR"])));
    let mut text = vec![0xAAu8; 4 * 1024 * 1024];
    text[5..11].copy_from_slice(b"ROMDIR");
    text[40..46].copy_from_slice(b"ROMVER");
    assert!(!check("text.bin", text));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_file_that_cannot_be_read_is_unknown_not_missing() {
    use std::os::unix::fs::PermissionsExt;
    let root = fixture_root("marker-unreadable");
    let path = write_bios(&root, "locked.bin", &big_bios(1));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    // (A superuser can read it anyway; then it is simply found.)
    let readable = fs::File::open(&path).is_ok();
    let marker = super::has_ps2_bios_marker(&path);
    if readable {
        assert_eq!(marker, super::BiosMarker::Found);
    } else {
        assert_eq!(marker, super::BiosMarker::Unreadable);
        let selection =
            select_in_folder_with(&super::bounded::BoundedGate::new(), &root, None, &[]);
        assert!(
            matches!(
                selection.outcome,
                Pcsx2BiosVerificationOutcome::Unreadable { .. }
            ),
            "{:?}",
            selection.outcome
        );
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    fs::remove_dir_all(root).unwrap();
}

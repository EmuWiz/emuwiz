//! Tests for native DuckStation launch execution.
//!
//! The execution tests cover the native command and its fresh, authoritative
//! identity revalidation without duplicating the identity reader.
//!
//! What is provable and tested here:
//! - [`spawn_duckstation`] and the shared [`crate::launch::process_spawn`]
//!   watcher mechanics, exercised directly against a hand-built
//!   [`DuckStationCommand`] (spawning never touches identity at all).
//! - [`preflight_duckstation_launch`] revalidates a real PS1 disc's serial
//!   before producing a command.

use std::path::PathBuf;
use std::time::Duration;

use super::*;
use crate::launch::duckstation_command::DuckStationCommandSelection;
use crate::patch_manager::DuckStationProfileDiscoveryRoots;

static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn fixture_root(label: &str) -> PathBuf {
    let sequence = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "archivefs-duckstation-execution-{label}-{}-{sequence}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn write_executable(path: &std::path::Path, contents: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn hand_built_command(executable: PathBuf, content_path: PathBuf) -> DuckStationCommand {
    DuckStationCommand {
        executable,
        arguments: vec![
            OsString::from("-batch"),
            OsString::from("--"),
            content_path.clone().into_os_string(),
        ],
        working_directory: None,
        selection: DuckStationCommandSelection {
            profile_id: "test".to_string(),
            user_directory_mode: DuckStationUserDirectoryMode::DefaultNative,
            platform_id: "PSX".to_string(),
            verified_ps1_serial: "SLUS-12345".to_string(),
            content_path,
        },
    }
}

fn wait_for_exit(
    process: &mut LaunchedDuckStationProcess,
) -> &crate::launch::process_spawn::ProcessExitReport {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if process.poll().is_some() {
            break;
        }
        if std::time::Instant::now() > deadline {
            panic!("the fake script did not exit in time");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    process.poll().expect("exit report must be cached now")
}

// --- 28: fake executable receives exact argv --------------------------------------------------------

#[test]
fn fake_executable_receives_exact_argv() {
    let root = fixture_root("argv-capture");
    let capture_path = root.join("argv-capture.txt");
    let executable = root.join("bin/duckstation-qt");
    write_executable(
        &executable,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 0\n",
            capture_path.display()
        )
        .as_bytes(),
    );
    let content_path = root.join("games/game.iso");
    std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
    std::fs::write(&content_path, b"synthetic content").unwrap();

    let command = hand_built_command(executable, content_path.clone());
    let mut process = spawn_duckstation(command).expect("the fake script must spawn");
    wait_for_exit(&mut process);
    let captured = std::fs::read_to_string(&capture_path).unwrap();
    let lines: Vec<&str> = captured.lines().collect();
    assert_eq!(lines, vec!["-batch", "--", content_path.to_str().unwrap()]);
    std::fs::remove_dir_all(root).unwrap();
}

// --- 29/30: successful spawn returns PID, clean exit reported -----------------------------------------

#[test]
fn successful_spawn_returns_a_real_pid_and_clean_exit() {
    let root = fixture_root("spawn-success");
    let executable = root.join("bin/duckstation-qt");
    write_executable(&executable, b"#!/bin/sh\nexit 0\n");
    let content_path = root.join("games/game.iso");
    std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
    std::fs::write(&content_path, b"synthetic content").unwrap();

    let command = hand_built_command(executable, content_path);
    let mut process = spawn_duckstation(command).expect("the fake script must spawn");
    assert!(process.pid > 0);
    assert!(process.is_running() || process.poll().is_some());
    let report = wait_for_exit(&mut process);
    let status = report.status.as_ref().expect("wait() must succeed");
    assert!(status.success(), "the fake script exits 0");
    std::fs::remove_dir_all(root).unwrap();
}

// --- 31/32: non-zero exit and bounded stderr reported -------------------------------------------------

#[test]
fn non_zero_exit_and_stderr_are_reported() {
    let root = fixture_root("spawn-nonzero");
    let executable = root.join("bin/duckstation-qt");
    write_executable(
        &executable,
        b"#!/bin/sh\necho 'synthetic duckstation failure' 1>&2\nexit 7\n",
    );
    let content_path = root.join("games/game.iso");
    std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
    std::fs::write(&content_path, b"synthetic content").unwrap();

    let command = hand_built_command(executable, content_path);
    let mut process = spawn_duckstation(command).unwrap();
    let report = wait_for_exit(&mut process);
    let status = report.status.as_ref().unwrap();
    assert!(!status.success());
    assert_eq!(status.code(), Some(7));
    assert!(String::from_utf8_lossy(&report.stderr).contains("synthetic duckstation failure"));
    std::fs::remove_dir_all(root).unwrap();
}

// --- 33: shell metacharacters never interpreted -------------------------------------------------

#[test]
fn shell_metacharacters_in_content_path_are_never_interpreted() {
    let marker = std::env::temp_dir().join(format!(
        "archivefs-duckstation-execution-shell-marker-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&marker);
    let root = fixture_root("shell-metacharacters");
    let executable = root.join("bin/duckstation-qt");
    write_executable(&executable, b"#!/bin/sh\nexit 0\n");
    let dangerous_name = format!("game; touch {} #.iso", marker.display());
    let dangerous_path = root.join("games").join(&dangerous_name);
    std::fs::create_dir_all(dangerous_path.parent().unwrap()).unwrap();
    std::fs::write(&dangerous_path, b"synthetic content").unwrap();

    let command = hand_built_command(executable, dangerous_path);
    let mut process = spawn_duckstation(command).unwrap();
    wait_for_exit(&mut process);
    assert!(
        !marker.exists(),
        "shell metacharacters in a content path must never be interpreted"
    );
    let _ = std::fs::remove_file(&marker);
    std::fs::remove_dir_all(root).unwrap();
}

// --- spawn failure reported -----------------------------------------------------------------------

#[test]
fn spawn_failure_is_reported() {
    let root = fixture_root("spawn-failure");
    let content_path = root.join("games/game.iso");
    std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
    std::fs::write(&content_path, b"synthetic content").unwrap();
    let command = hand_built_command(root.join("bin/does-not-exist"), content_path);
    let result = spawn_duckstation(command);
    assert!(matches!(result, Err(DuckStationLaunchSpawnError::Spawn(_))));
    std::fs::remove_dir_all(root).unwrap();
}

// --- bounded real-media identity fixtures --------------------------------------------------------

/// A structurally valid, minimal PS1 ISO9660 image with a real
/// `SYSTEM.CNF`/`BOOT = cdrom:\...;1` entry.
fn ps1_iso_bytes() -> Vec<u8> {
    const ISO_SECTOR_SIZE: usize = 2_048;
    const SECTORS: usize = 24;

    fn directory_record(name: &[u8], extent: u32, size: u32, directory: bool) -> Vec<u8> {
        let length = 33 + name.len() + usize::from(name.len().is_multiple_of(2));
        let mut record = vec![0_u8; length];
        record[0] = length as u8;
        record[2..6].copy_from_slice(&extent.to_le_bytes());
        record[6..10].copy_from_slice(&extent.to_be_bytes());
        record[10..14].copy_from_slice(&size.to_le_bytes());
        record[14..18].copy_from_slice(&size.to_be_bytes());
        record[25] = if directory { 2 } else { 0 };
        record[28..30].copy_from_slice(&1_u16.to_le_bytes());
        record[30..32].copy_from_slice(&1_u16.to_be_bytes());
        record[32] = name.len() as u8;
        record[33..33 + name.len()].copy_from_slice(name);
        record
    }

    let mut iso = vec![0_u8; SECTORS * ISO_SECTOR_SIZE];
    let pvd = 16 * ISO_SECTOR_SIZE;
    iso[pvd] = 1;
    iso[pvd + 1..pvd + 6].copy_from_slice(b"CD001");
    iso[pvd + 6] = 1;
    let root = directory_record(&[0], 20, ISO_SECTOR_SIZE as u32, true);
    iso[pvd + 156..pvd + 156 + root.len()].copy_from_slice(&root);
    let terminator = 17 * ISO_SECTOR_SIZE;
    iso[terminator] = 255;
    iso[terminator + 1..terminator + 6].copy_from_slice(b"CD001");
    iso[terminator + 6] = 1;

    let cnf = b"BOOT = cdrom:\\SLUS_123.45;1\r\nTCB = 4\r\n";
    let root_offset = 20 * ISO_SECTOR_SIZE;
    let cnf_record = directory_record(b"SYSTEM.CNF;1", 21, cnf.len() as u32, false);
    iso[root_offset..root_offset + cnf_record.len()].copy_from_slice(&cnf_record);

    let cnf_offset = 21 * ISO_SECTOR_SIZE;
    iso[cnf_offset..cnf_offset + cnf.len()].copy_from_slice(cnf);
    let executable_name = b"SLUS_123.45;1";
    let executable_record = directory_record(executable_name, 22, 12, false);
    let executable_record_offset = root_offset + cnf_record.len();
    iso[executable_record_offset..executable_record_offset + executable_record.len()]
        .copy_from_slice(&executable_record);
    let executable_offset = 22 * ISO_SECTOR_SIZE;
    iso[executable_offset..executable_offset + 12].copy_from_slice(b"PS-X EXE\0\0\0\0");
    iso
}

fn ps1_raw_bin_bytes(image: &[u8]) -> Vec<u8> {
    use crate::raw_cd_sector::{
        LOGICAL_BLOCK_BYTES, MODE1_USER_DATA_OFFSET, RAW_SECTOR_BYTES, SYNC_PATTERN,
    };

    image
        .chunks_exact(LOGICAL_BLOCK_BYTES)
        .flat_map(|logical| {
            let mut sector = [0_u8; RAW_SECTOR_BYTES];
            sector[..SYNC_PATTERN.len()].copy_from_slice(&SYNC_PATTERN);
            sector[15] = 1;
            sector[MODE1_USER_DATA_OFFSET..MODE1_USER_DATA_OFFSET + LOGICAL_BLOCK_BYTES]
                .copy_from_slice(logical);
            sector
        })
        .collect()
}

/// Wraps `ps1_iso_bytes()`-shaped ISO9660 content into a genuine,
/// `open_chd_track_logical_media`-openable uncompressed CHD v5 file. Mirrors
/// `crate::game_identity::tests::ps1_chd` (which cannot be imported across
/// module boundaries, being private to that module's own test mod) - not a
/// second CHD reader, only a second CHD test-fixture writer.
fn ps1_chd_bytes(image: &[u8]) -> Vec<u8> {
    use crate::dat::archive::chd::CHD_MAGIC;
    use crate::raw_cd_sector::{LOGICAL_BLOCK_BYTES, MODE1_USER_DATA_OFFSET, RAW_SECTOR_BYTES};

    fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    }
    fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_be_bytes());
    }

    let mut image = image.to_vec();
    let pvd = 16 * LOGICAL_BLOCK_BYTES;
    image[pvd + 128..pvd + 130].copy_from_slice(&(LOGICAL_BLOCK_BYTES as u16).to_le_bytes());
    image[pvd + 130..pvd + 132].copy_from_slice(&(LOGICAL_BLOCK_BYTES as u16).to_be_bytes());

    let sectors: Vec<[u8; RAW_SECTOR_BYTES]> = image
        .chunks(LOGICAL_BLOCK_BYTES)
        .map(|block| {
            let mut sector = [0u8; RAW_SECTOR_BYTES];
            sector[MODE1_USER_DATA_OFFSET..MODE1_USER_DATA_OFFSET + block.len()]
                .copy_from_slice(block);
            sector
        })
        .collect();
    let frames = sectors.len() as u32;
    let frames_per_hunk = frames.max(1);
    let unit_bytes = RAW_SECTOR_BYTES as u32;
    let hunk_bytes = unit_bytes * frames_per_hunk;
    let logical_bytes = frames as u64 * unit_bytes as u64;

    let mut data = vec![0u8; 124];
    data[0..8].copy_from_slice(CHD_MAGIC);
    put_u32(&mut data, 8, 124);
    put_u32(&mut data, 12, 5);
    put_u64(&mut data, 32, logical_bytes);
    put_u32(&mut data, 56, hunk_bytes);
    put_u32(&mut data, 60, unit_bytes);

    let meta_offset = data.len() as u64;
    let payload = format!(
        "TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:{frames} PREGAP:0 PGTYPE:NONE PGSUB:NONE POSTGAP:0"
    )
    .into_bytes();
    data.extend_from_slice(&u32::from_be_bytes(*b"CHT2").to_be_bytes());
    data.push(0);
    let length = payload.len() as u32;
    data.extend_from_slice(&length.to_be_bytes()[1..]);
    data.extend_from_slice(&0u64.to_be_bytes());
    data.extend_from_slice(&payload);

    let hunk_count = logical_bytes.div_ceil(hunk_bytes as u64) as u32;
    let map_offset = data.len() as u64;
    let map_end = map_offset + hunk_count as u64 * 4;
    let hunk_data_start = map_end.div_ceil(hunk_bytes as u64).max(1) * hunk_bytes as u64;
    let base_index = hunk_data_start / hunk_bytes as u64;
    for index in 0..hunk_count {
        let value = (base_index + index as u64) as u32;
        data.extend_from_slice(&value.to_be_bytes());
    }

    data.resize(hunk_data_start as usize, 0);
    for sector in &sectors {
        data.extend_from_slice(sector);
    }

    put_u64(&mut data, 40, map_offset);
    put_u64(&mut data, 48, meta_offset);
    data
}

#[test]
fn fresh_identity_revalidates_a_real_ps1_chd() {
    let root = fixture_root("identity-revalidation-chd");
    let executable = root.join("bin/duckstation-qt");
    write_executable(&executable, b"#!/bin/sh\nexit 0\n");
    let profile_root = root.join("config/duckstation");
    std::fs::create_dir_all(&profile_root).unwrap();
    std::fs::write(
        profile_root.join("settings.ini"),
        b"[BIOS]\nBIOSFilename=scph1001.bin\n",
    )
    .unwrap();
    let content_path = root.join("games/game.chd");
    std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
    std::fs::write(&content_path, ps1_chd_bytes(&ps1_iso_bytes())).unwrap();

    let roots = DuckStationProfileDiscoveryRoots {
        home: root.join("home"),
        xdg_config_home: root.join("config"),
        xdg_data_home: root.join("data"),
        xdg_config_home_explicit: true,
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: vec![executable.clone()],
        known_version_outputs: std::collections::BTreeMap::new(),
        appimage_directory: None,
        path_override: Some(Vec::new()),
    };
    let request = DuckStationLaunchRequest {
        expected_cue_members: if content_path
            .extension()
            .is_some_and(|extension| extension == "cue")
        {
            capture_duckstation_cue_release(&content_path).ok()
        } else {
            None
        },
        selected_content_path: content_path,
        expected_platform_id: "PSX".to_string(),
        expected_game_key: "SLUS-12345".to_string(),
        expected_ps1_serial: "SLUS-12345".to_string(),
        profile_id: format!("duckstation:{}", profile_root.display()),
        expected_executable: executable,
        expected_user_directory_mode: DuckStationUserDirectoryMode::DefaultNative,
        expected_installation: crate::launch::installation::LaunchInstallation::Native,
    };
    // Identity itself must succeed for the CHD, exactly as it does for the
    // equivalent ISO above. The caller-confirmed Explicit executable now
    // binds against this Native XDG profile, so the terminal failure is the
    // independent BIOS gate (`CandidateNotReady`), not IdentityUnresolved /
    // Ps1SerialUnavailable / BindingUnavailable - which still proves fresh
    // CHD identity revalidation, and additionally proves a trusted
    // executable does not imply readiness while BIOS is unverified.
    let error = preflight_duckstation_launch(&request, &roots, &[]).unwrap_err();
    assert_eq!(
        error.kind,
        DuckStationLaunchPreflightErrorKind::CandidateNotReady
    );

    // The same game in a mounted archive of which another game is being read
    // all the while: Play gets exactly as far (a game that started before the
    // turns were taken starts with them), and nothing found so is saved.
    use crate::identity_source::mounted_reads::{PRETENDED, member_at, pretend, stored_zip};
    let zip = root.join("games.zip");
    stored_zip(&zip, &[("other.chd", &[7; 9000]), ("game.chd", b"x")]);
    pretend(&root.join("games"), &zip);
    let held = member_at(&root.join("games/other.chd"), None)
        .unwrap()
        .wait_for_turn(None)
        .unwrap();
    let error = preflight_duckstation_launch(&request, &roots, &[]).unwrap_err();
    assert_eq!(
        error.kind,
        DuckStationLaunchPreflightErrorKind::CandidateNotReady
    );
    let report = crate::game_identity::inspect_catalogued_game_identity(
        &request.selected_content_path,
        Some("PSX"),
    );
    assert!(report.read_out_of_turn());
    // A game it cannot tell says why, not that it is another game.
    let mut other = request;
    other.expected_game_key = "SLUS-99999".into();
    let error = preflight_duckstation_launch(&other, &roots, &[]).unwrap_err();
    assert_eq!(error.detail, crate::identity_source::mounted_reads::NOT_NOW);
    drop(held);
    PRETENDED.set(None);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn fresh_identity_rejects_a_mismatched_real_ps1_chd_serial() {
    let root = fixture_root("identity-mismatch-chd");
    let content_path = root.join("games/game.chd");
    std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
    std::fs::write(&content_path, ps1_chd_bytes(&ps1_iso_bytes())).unwrap();
    let request = DuckStationLaunchRequest {
        expected_cue_members: if content_path
            .extension()
            .is_some_and(|extension| extension == "cue")
        {
            capture_duckstation_cue_release(&content_path).ok()
        } else {
            None
        },
        selected_content_path: content_path,
        expected_platform_id: "PSX".to_string(),
        expected_game_key: "SLUS-12345".to_string(),
        expected_ps1_serial: "SLES-23456".to_string(),
        profile_id: "duckstation:test".to_string(),
        expected_executable: root.join("duckstation-qt"),
        expected_user_directory_mode: DuckStationUserDirectoryMode::DefaultNative,
        expected_installation: crate::launch::installation::LaunchInstallation::Native,
    };

    let error = fresh_identity_status(&request.selected_content_path, &request).unwrap_err();
    assert_eq!(
        error.kind,
        DuckStationLaunchPreflightErrorKind::Ps1SerialMismatch
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn fresh_identity_revalidates_a_real_ps1_disc() {
    // The fixture is a directly inspectable PS1 image; this test isolates the
    // fresh identity revalidation stage from later profile-binding checks.
    let root = fixture_root("identity-revalidation");
    let executable = root.join("bin/duckstation-qt");
    write_executable(&executable, b"#!/bin/sh\nexit 0\n");
    let profile_root = root.join("config/duckstation");
    std::fs::create_dir_all(&profile_root).unwrap();
    std::fs::write(
        profile_root.join("settings.ini"),
        b"[BIOS]\nBIOSFilename=scph1001.bin\n",
    )
    .unwrap();
    let content_path = root.join("games/game.iso");
    std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
    std::fs::write(&content_path, ps1_iso_bytes()).unwrap();

    let roots = DuckStationProfileDiscoveryRoots {
        home: root.join("home"),
        xdg_config_home: root.join("config"),
        xdg_data_home: root.join("data"),
        xdg_config_home_explicit: true,
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: vec![executable.clone()],
        known_version_outputs: std::collections::BTreeMap::new(),
        appimage_directory: None,
        path_override: Some(Vec::new()),
    };
    let request = DuckStationLaunchRequest {
        expected_cue_members: if content_path
            .extension()
            .is_some_and(|extension| extension == "cue")
        {
            capture_duckstation_cue_release(&content_path).ok()
        } else {
            None
        },
        selected_content_path: content_path,
        expected_platform_id: "PSX".to_string(),
        expected_game_key: "SLUS-12345".to_string(),
        expected_ps1_serial: "SLUS-12345".to_string(),
        profile_id: format!("duckstation:{}", profile_root.display()),
        expected_executable: executable,
        expected_user_directory_mode: DuckStationUserDirectoryMode::DefaultNative,
        expected_installation: crate::launch::installation::LaunchInstallation::Native,
    };
    // The caller-confirmed Explicit executable binds against this Native XDG
    // profile; the terminal failure is now the independent, unverified-BIOS
    // readiness gate, not BindingUnavailable. Fresh identity revalidation
    // still had to succeed to get this far.
    let error = preflight_duckstation_launch(&request, &roots, &[]).unwrap_err();
    assert_eq!(
        error.kind,
        DuckStationLaunchPreflightErrorKind::CandidateNotReady
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn preflight_revalidates_a_real_ps1_cue_bin_disc() {
    let root = fixture_root("identity-revalidation-cue-bin");
    let executable = root.join("bin/duckstation-qt");
    write_executable(&executable, b"#!/bin/sh\nexit 0\n");
    let profile_root = root.join("config/duckstation");
    std::fs::create_dir_all(&profile_root).unwrap();
    std::fs::write(
        profile_root.join("settings.ini"),
        b"[BIOS]\nBIOSFilename=scph1001.bin\n",
    )
    .unwrap();
    let content_path = root.join("games/unrelated-title.cue");
    std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
    std::fs::write(
        content_path.with_file_name("actual-disc.bin"),
        ps1_raw_bin_bytes(&ps1_iso_bytes()),
    )
    .unwrap();
    std::fs::write(
        &content_path,
        b"FILE \"actual-disc.bin\" BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n",
    )
    .unwrap();

    let roots = DuckStationProfileDiscoveryRoots {
        home: root.join("home"),
        xdg_config_home: root.join("config"),
        xdg_data_home: root.join("data"),
        xdg_config_home_explicit: true,
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: vec![executable.clone()],
        known_version_outputs: std::collections::BTreeMap::new(),
        appimage_directory: None,
        path_override: Some(Vec::new()),
    };
    let request = DuckStationLaunchRequest {
        expected_cue_members: if content_path
            .extension()
            .is_some_and(|extension| extension == "cue")
        {
            capture_duckstation_cue_release(&content_path).ok()
        } else {
            None
        },
        selected_content_path: content_path,
        expected_platform_id: "PSX".to_string(),
        expected_game_key: "SLUS-12345".to_string(),
        expected_ps1_serial: "SLUS-12345".to_string(),
        profile_id: format!("duckstation:{}", profile_root.display()),
        expected_executable: executable,
        expected_user_directory_mode: DuckStationUserDirectoryMode::DefaultNative,
        expected_installation: crate::launch::installation::LaunchInstallation::Native,
    };
    // The caller-confirmed Explicit executable binds against this Native XDG
    // profile; the terminal failure is now the independent, unverified-BIOS
    // readiness gate, not BindingUnavailable. Fresh identity revalidation
    // still had to succeed to get this far.
    let error = preflight_duckstation_launch(&request, &roots, &[]).unwrap_err();
    assert_eq!(
        error.kind,
        DuckStationLaunchPreflightErrorKind::CandidateNotReady
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn fresh_identity_rejects_a_mismatched_real_ps1_cue_bin_serial() {
    let root = fixture_root("identity-mismatch-cue-bin");
    let content_path = root.join("games/game.cue");
    std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
    std::fs::write(
        content_path.with_file_name("disc.bin"),
        ps1_raw_bin_bytes(&ps1_iso_bytes()),
    )
    .unwrap();
    std::fs::write(
        &content_path,
        b"FILE \"disc.bin\" BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n",
    )
    .unwrap();
    let request = DuckStationLaunchRequest {
        expected_cue_members: if content_path
            .extension()
            .is_some_and(|extension| extension == "cue")
        {
            capture_duckstation_cue_release(&content_path).ok()
        } else {
            None
        },
        selected_content_path: content_path,
        expected_platform_id: "PSX".to_string(),
        expected_game_key: "SLUS-12345".to_string(),
        expected_ps1_serial: "SLES-23456".to_string(),
        profile_id: "duckstation:test".to_string(),
        expected_executable: root.join("duckstation-qt"),
        expected_user_directory_mode: DuckStationUserDirectoryMode::DefaultNative,
        expected_installation: crate::launch::installation::LaunchInstallation::Native,
    };
    let error = fresh_identity_status(&request.selected_content_path, &request).unwrap_err();
    assert_eq!(
        error.kind,
        DuckStationLaunchPreflightErrorKind::Ps1SerialMismatch
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn fresh_identity_rejects_a_mismatched_real_ps1_serial() {
    let root = fixture_root("identity-mismatch");
    let content_path = root.join("games/game.iso");
    std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
    std::fs::write(&content_path, ps1_iso_bytes()).unwrap();
    let request = DuckStationLaunchRequest {
        expected_cue_members: if content_path
            .extension()
            .is_some_and(|extension| extension == "cue")
        {
            capture_duckstation_cue_release(&content_path).ok()
        } else {
            None
        },
        selected_content_path: content_path,
        expected_platform_id: "PSX".to_string(),
        expected_game_key: "SLUS-12345".to_string(),
        expected_ps1_serial: "SLES-23456".to_string(),
        profile_id: "duckstation:test".to_string(),
        expected_executable: root.join("duckstation-qt"),
        expected_user_directory_mode: DuckStationUserDirectoryMode::DefaultNative,
        expected_installation: crate::launch::installation::LaunchInstallation::Native,
    };

    let error = fresh_identity_status(&request.selected_content_path, &request).unwrap_err();
    assert_eq!(
        error.kind,
        DuckStationLaunchPreflightErrorKind::Ps1SerialMismatch
    );
    std::fs::remove_dir_all(root).unwrap();
}

fn reviewed_cue_request() -> (
    tempfile::TempDir,
    DuckStationLaunchRequest,
    DuckStationProfileDiscoveryRoots,
) {
    let owned = tempfile::tempdir().unwrap();
    let root = owned.path();
    std::fs::write(root.join("data.bin"), ps1_raw_bin_bytes(&ps1_iso_bytes())).unwrap();
    std::fs::write(root.join("audio.bin"), vec![0u8; 2352 * 8]).unwrap();
    let content = root.join("Game.cue");
    std::fs::write(&content, "FILE \"data.bin\" BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\nFILE \"audio.bin\" BINARY\nTRACK 02 AUDIO\nINDEX 01 00:00:00\n").unwrap();
    let request = DuckStationLaunchRequest {
        expected_cue_members: Some(capture_duckstation_cue_release(&content).unwrap()),
        selected_content_path: content,
        expected_platform_id: "PSX".into(),
        expected_game_key: "SLUS-12345".into(),
        expected_ps1_serial: "SLUS-12345".into(),
        profile_id: "not-installed".into(),
        expected_executable: root.join("unused-emulator"),
        expected_user_directory_mode: DuckStationUserDirectoryMode::DefaultNative,
        expected_installation: crate::launch::installation::LaunchInstallation::Native,
    };
    let roots = DuckStationProfileDiscoveryRoots {
        home: root.join("home"),
        xdg_config_home: root.join("config"),
        xdg_data_home: root.join("data"),
        xdg_config_home_explicit: true,
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: Default::default(),
        appimage_directory: None,
        path_override: Some(Vec::new()),
    };
    (owned, request, roots)
}

#[test]
fn cue_launch_requires_the_reviewed_complete_release_not_just_a_serial() {
    let (root, mut request, roots) = reviewed_cue_request();
    let receipt = request.expected_cue_members.as_ref().unwrap();
    assert_eq!(
        receipt
            .iter()
            .map(|file| file.path.clone())
            .collect::<Vec<_>>(),
        [
            root.path().join("Game.cue"),
            root.path().join("data.bin"),
            root.path().join("audio.bin")
        ]
    );
    // An unchanged reviewed release gets through media/identity validation
    // and reaches the independent, intentionally absent emulator profile.
    assert_eq!(
        preflight_duckstation_launch(&request, &roots, &[])
            .unwrap_err()
            .kind,
        DuckStationLaunchPreflightErrorKind::ProfileNotFound
    );
    request.expected_cue_members = None;
    assert_eq!(
        preflight_duckstation_launch(&request, &roots, &[])
            .unwrap_err()
            .kind,
        DuckStationLaunchPreflightErrorKind::ContentChangedBeforeSpawn
    );
}

#[test]
fn cue_launch_refuses_changed_replaced_missing_linked_and_ambiguous_companions() {
    for mutation in [
        "restored-mtime",
        "replace",
        "missing",
        "symlink",
        "fifo",
        "ambiguous",
        "ordering",
    ] {
        let (root, request, roots) = reviewed_cue_request();
        let audio = root.path().join("audio.bin");
        let original_data = std::fs::read(root.path().join("data.bin")).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        match mutation {
            "restored-mtime" => {
                let modified = std::fs::metadata(&audio).unwrap().modified().unwrap();
                std::fs::write(&audio, vec![1u8; 2352 * 8]).unwrap();
                std::fs::File::options()
                    .write(true)
                    .open(&audio)
                    .unwrap()
                    .set_times(std::fs::FileTimes::new().set_modified(modified))
                    .unwrap();
            }
            "replace" => {
                std::fs::remove_file(&audio).unwrap();
                std::fs::write(&audio, vec![0u8; 2352 * 8]).unwrap();
            }
            "missing" => {
                std::fs::remove_file(&audio).unwrap();
            }
            "symlink" => {
                std::fs::remove_file(&audio).unwrap();
                std::os::unix::fs::symlink(root.path().join("data.bin"), &audio).unwrap();
            }
            "fifo" => {
                use std::os::unix::ffi::OsStrExt;
                std::fs::remove_file(&audio).unwrap();
                let path = std::ffi::CString::new(audio.as_os_str().as_bytes()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
            }
            "ambiguous" => {
                std::fs::copy(
                    &request.selected_content_path,
                    root.path().join("Second.cue"),
                )
                .unwrap();
            }
            "ordering" => {
                let text = std::fs::read_to_string(&request.selected_content_path).unwrap();
                std::fs::write(
                    &request.selected_content_path,
                    text.replace("TRACK 02", "TRACK 01"),
                )
                .unwrap();
            }
            _ => unreachable!(),
        }
        let error = preflight_duckstation_launch(&request, &roots, &[]).unwrap_err();
        assert!(
            matches!(
                error.kind,
                DuckStationLaunchPreflightErrorKind::ContentChangedBeforeSpawn
                    | DuckStationLaunchPreflightErrorKind::ContentFormatUnsupported
            ),
            "{mutation}: {error:?}"
        );
        assert_eq!(
            std::fs::read(root.path().join("data.bin")).unwrap(),
            original_data
        );
    }
}

/// The three concepts stay apart on DuckStation's route: the system and the
/// game are established by the disc's own serial (no DAT needed), and the
/// file is re-read at Play. An `unverified:` key (a folder guess, a try or a
/// remembered choice) can never pass that check, so the route fails safe and
/// Blue blocks it up front instead of offering a Play that is refused.
#[test]
fn duckstation_launches_on_the_discs_own_serial_and_never_on_an_unverified_key() {
    let root = fixture_root("unverified-key");
    let content_path = root.join("games/game.iso");
    std::fs::create_dir_all(content_path.parent().unwrap()).unwrap();
    std::fs::write(&content_path, ps1_iso_bytes()).unwrap();
    let request = |key: &str| DuckStationLaunchRequest {
        expected_cue_members: None,
        selected_content_path: content_path.clone(),
        expected_platform_id: "PSX".to_string(),
        expected_game_key: key.to_string(),
        expected_ps1_serial: "SLUS-12345".to_string(),
        profile_id: "duckstation:test".to_string(),
        expected_executable: root.join("duckstation-qt"),
        expected_user_directory_mode: DuckStationUserDirectoryMode::DefaultNative,
        expected_installation: crate::launch::installation::LaunchInstallation::Native,
    };
    // Not DAT-recognised, but the disc names itself: accepted.
    assert!(fresh_identity_status(&content_path, &request("SLUS-12345")).is_ok());
    // The content-bound key the unverified lane would hand it: refused.
    let unverified =
        crate::launch::unverified_media::platform_media_identity_fresh(&content_path, "PSX")
            .expect("iso is a PSX format")
            .game_key;
    assert!(crate::launch::unverified_media::is_unverified_key(
        &unverified
    ));
    assert_eq!(
        fresh_identity_status(&content_path, &request(&unverified))
            .unwrap_err()
            .kind,
        DuckStationLaunchPreflightErrorKind::IdentityMismatch
    );
    // A disc changed to another serial is refused on the serial route too.
    let mut bytes = ps1_iso_bytes();
    let mut changed = 0;
    while let Some(at) = bytes.windows(11).position(|w| w == b"SLUS_123.45") {
        bytes[at..at + 4].copy_from_slice(b"SLES");
        changed += 1;
    }
    assert!(changed > 0);
    std::fs::write(&content_path, bytes).unwrap();
    assert!(fresh_identity_status(&content_path, &request("SLUS-12345")).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

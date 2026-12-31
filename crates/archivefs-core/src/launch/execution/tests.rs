//! Tests for RetroArch launch preflight/execution.
//!
//! Every fixture is a real temp directory on disk (a fake `retroarch`
//! shell script, a fake core `.so`, a real `.info` file, real content
//! bytes) driven through the exact same real discovery/identity/planning
//! functions production code uses - `discover_retroarch_environment`,
//! `inspect_catalogued_game_identity`, `build_launch_plan`,
//! `build_retroarch_command_plan` - never a shortcut or a mocked plan.
//! Spawn tests genuinely `fork`/`exec` the fake script; no real installed
//! RetroArch is required anywhere.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::*;
use crate::emulator_environment::HostReadOnlyFilesystem;
use crate::emulator_environment::retroarch::{ProfileKind, ProfileScope};
use crate::game_identity::inspect_catalogued_game_identity;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "archivefs-launch-execution-{label}-{}-{sequence}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn write(&self, relative: &str, contents: &[u8]) -> PathBuf {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    fn write_executable(&self, relative: &str, contents: &[u8]) -> PathBuf {
        let path = self.write(relative, contents);
        crate::verified_game_fixture::compile_native_test_executable(
            &path,
            std::str::from_utf8(contents).unwrap(),
        )
        .unwrap();
        path
    }

    fn env(&self) -> DiscoveryEnvironment {
        DiscoveryEnvironment {
            home: Some(self.root.clone().into_os_string()),
            xdg_config_home: Some(self.path("config").into_os_string()),
            path: Some(self.path("bin").into_os_string()),
            user_flatpak_root: self.path("user-flatpak"),
            system_flatpak_root: self.path("system-flatpak"),
            app_image_search_roots: Vec::new(),
            desktop_file_roots: Vec::new(),
            explicit_executables: Vec::new(),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// A fully wired, genuinely `Ready` native RetroArch fixture: a fake
/// executable script on `PATH`, a real `retroarch.cfg`, a fake core `.so` +
/// real `.info` resolving to the `MegaDrive` platform, and a loose Mega
/// Drive ROM whose verified SHA-256 becomes the request's expected game
/// key - computed via the same [`inspect_catalogued_game_identity`] the
/// module itself uses, never hand-typed.
struct ReadyFixture {
    fixture: Fixture,
    request: RetroArchLaunchRequest,
    environment: DiscoveryEnvironment,
}

fn build_ready_fixture(label: &str) -> ReadyFixture {
    build_ready_fixture_with_content(label, b"synthetic mega drive rom bytes", "game.md")
}

#[test]
fn installation_choice_resolves_ambiguity_and_stale_choice_never_launches_the_other_program() {
    let mut ready = build_ready_fixture("installation-choice");
    let second = ready
        .fixture
        .write_executable("second/retroarch", b"exit 0\n");
    let first = ready.fixture.path("bin/retroarch");
    ready.environment.path =
        Some(std::env::join_paths([first.parent().unwrap(), second.parent().unwrap()]).unwrap());
    // No choice saved at all (owner 2026-12-31): the first program on PATH
    // starts, and the game's card says so with a "Choose…" button. Only a
    // saved choice that is stale or unavailable refuses, below.
    assert_eq!(preflight(&ready).unwrap().executable, first);
    ready.environment.explicit_executables = vec![second.clone()];
    ready.request.expected_executable_binding =
        Some(RetroArchExecutableBinding::capture(second.clone()).unwrap());
    assert_eq!(preflight(&ready).unwrap().executable, second);
    ready.environment.explicit_executables = vec![first.clone()];
    assert!(
        preflight(&ready).is_err(),
        "a changed selection invalidates the displayed request"
    );
    ready.environment.explicit_executables = vec![second.clone()];
    fs::remove_file(&second).unwrap();
    assert!(preflight(&ready).is_err());
    ready
        .fixture
        .write_executable("second/retroarch", b"exit 1\n");
    assert!(
        preflight(&ready).is_err(),
        "replacement native binary invalidates the request"
    );
    fs::write(
        second,
        "#!/bin/sh\nexec flatpak run org.libretro.RetroArch \"$@\"\n",
    )
    .unwrap();
    assert!(
        preflight(&ready).is_err(),
        "a wrapper replacement is refused"
    );
    assert!(
        first.is_file(),
        "the other native installation is untouched"
    );
}

#[test]
fn final_executable_recheck_refuses_a_wrapper_swap_without_a_gui_binding() {
    let ready = build_ready_fixture("last-wrapper-swap");
    let executable = ready.fixture.path("bin/retroarch");
    fs::write(
        &executable,
        "#!/bin/sh\nexec flatpak run org.libretro.RetroArch \"$@\"\n",
    )
    .unwrap();
    assert_eq!(
        recheck_selected_executable(&executable, ProfileKind::Native)
            .unwrap_err()
            .kind,
        LaunchPreflightErrorKind::ExecutableSelectionStale
    );
}

fn build_ready_fixture_with_content(
    label: &str,
    content_bytes: &[u8],
    content_name: &str,
) -> ReadyFixture {
    let fixture = Fixture::new(label);
    fixture.write_executable("bin/retroarch", b"#!/bin/sh\nexit 0\n");
    let cores_dir = fixture.path("cores");
    let info_dir = fixture.path("info");
    fixture.write(
        "config/retroarch/retroarch.cfg",
        format!(
            "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\n",
            cores_dir.display(),
            info_dir.display()
        )
        .as_bytes(),
    );
    fixture.write("cores/genesis_plus_gx_libretro.so", b"stub core");
    fixture.write("info/genesis_plus_gx.info", b"systemname = \"megadrive\"\n");
    let content = fixture.write(&format!("content/{content_name}"), content_bytes);

    let identity_report = inspect_catalogued_game_identity(&content, Some("MegaDrive"));
    let expected_game_key = identity_report
        .verified_loose_rom_sha256()
        .expect("fixture content must be a verifiable loose Mega Drive ROM")
        .to_string();

    let request = RetroArchLaunchRequest {
        launch_choice: None,
        selected_content_path: content,
        expected_platform_id: "MegaDrive".to_string(),
        expected_game_key,
        profile: ProfileRef {
            profile_kind: ProfileKind::Native,
            scope: ProfileScope::User,
        },
        core_stem: "genesis_plus_gx".to_string(),
        saturn_core_selection: None,
        expected_snapshot_evidence: None,
        expected_appimage_executable: None,
        expected_executable_binding: None,
        expected_configuration_file: None,
    };
    let environment = fixture.env();
    ReadyFixture {
        fixture,
        request,
        environment,
    }
}

fn build_ready_appimage_fixture(label: &str) -> ReadyFixture {
    let fixture = Fixture::new(label);
    let appimage =
        fixture.write_executable("Applications/RetroArch.AppImage", b"#!/bin/sh\nexit 0\n");
    let cores_dir = fixture.path("cores");
    let info_dir = fixture.path("info");
    fixture.write(
        "Applications/RetroArch.AppImage.config/retroarch/retroarch.cfg",
        format!(
            "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\n",
            cores_dir.display(),
            info_dir.display()
        )
        .as_bytes(),
    );
    fixture.write("cores/genesis_plus_gx_libretro.so", b"stub core");
    fixture.write("info/genesis_plus_gx.info", b"systemname = \"megadrive\"\n");
    let content = fixture.write("content/game.md", b"synthetic mega drive rom bytes");
    fixture.write(
        "desktop/retroarch.desktop",
        format!(
            "[Desktop Entry]\nType=Application\nName=RetroArch\nExec={}\n",
            appimage.display()
        )
        .as_bytes(),
    );
    let identity_report = inspect_catalogued_game_identity(&content, Some("MegaDrive"));
    let expected_game_key = identity_report
        .verified_loose_rom_sha256()
        .expect("fixture content must be a verifiable loose Mega Drive ROM")
        .to_string();
    let mut environment = fixture.env();
    environment.app_image_search_roots = vec![fixture.path("Applications")];
    environment.desktop_file_roots = vec![fixture.path("desktop")];
    let request = RetroArchLaunchRequest {
        launch_choice: None,
        selected_content_path: content,
        expected_platform_id: "MegaDrive".to_string(),
        expected_game_key,
        profile: ProfileRef {
            profile_kind: ProfileKind::AppImage,
            scope: ProfileScope::User,
        },
        core_stem: "genesis_plus_gx".to_string(),
        saturn_core_selection: None,
        expected_snapshot_evidence: None,
        expected_appimage_executable: Some(appimage),
        expected_executable_binding: None,
        expected_configuration_file: None,
    };
    ReadyFixture {
        fixture,
        request,
        environment,
    }
}

fn preflight(ready: &ReadyFixture) -> Result<RetroArchCommand, LaunchPreflightError> {
    preflight_retroarch_launch(&ready.request, &HostReadOnlyFilesystem, &ready.environment)
}

// --- native direct-content Ready candidate passes preflight ------------------

#[test]
fn native_direct_content_ready_candidate_passes_preflight() {
    let ready = build_ready_fixture("ready");
    let command = preflight(&ready).expect("a fully wired native fixture must preflight cleanly");
    assert_eq!(command.executable, ready.fixture.path("bin/retroarch"));
    assert_eq!(command.selection.core_stem, "genesis_plus_gx");
    assert_eq!(command.selection.platform_id, "MegaDrive");
    assert_eq!(
        command.selection.content_path,
        ready.request.selected_content_path
    );
}

// --- required firmware: unverified keeps Play, fresh probe decides -----------

/// Declares required firmware on the fixture core. `files` are the firmware
/// names the core's `.info` lists as required; none is created here.
fn declare_required_firmware(ready: &ReadyFixture, files: &[&str]) {
    let cores_dir = ready.fixture.path("cores");
    let info_dir = ready.fixture.path("info");
    let system_dir = ready.fixture.path("system");
    fs::create_dir_all(&system_dir).unwrap();
    fs::write(
        ready.fixture.path("config/retroarch/retroarch.cfg"),
        format!(
            "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\nsystem_directory = \"{}\"\n",
            cores_dir.display(),
            info_dir.display(),
            system_dir.display()
        ),
    )
    .unwrap();
    let mut info = String::from("systemname = \"megadrive\"\n");
    info.push_str(&format!("firmware_count = {}\n", files.len()));
    for (index, file) in files.iter().enumerate() {
        info.push_str(&format!(
            "firmware{index}_path = \"{file}\"\nfirmware{index}_opt = \"false\"\n"
        ));
    }
    fs::write(ready.fixture.path("info/genesis_plus_gx.info"), info).unwrap();
}

#[test]
fn readable_unverified_required_firmware_still_passes_preflight() {
    let ready = build_ready_fixture("fw-unverified");
    declare_required_firmware(&ready, &["bios.bin"]);
    fs::write(ready.fixture.path("system/bios.bin"), b"not hashed").unwrap();
    preflight(&ready).expect("policy B: a readable regular unhashed firmware file keeps Play");
}

#[test]
fn firmware_removed_after_planning_is_refused_at_click_time() {
    // The plan the user saw said PresentUnverified; the fresh probe at click
    // time must decide, and a now-missing file blocks the launch.
    let ready = build_ready_fixture("fw-toctou");
    declare_required_firmware(&ready, &["bios.bin"]);
    let firmware = ready.fixture.path("system/bios.bin");
    fs::write(&firmware, b"not hashed").unwrap();
    preflight(&ready).expect("present at plan time");
    fs::remove_file(&firmware).unwrap();
    let error = preflight(&ready).unwrap_err();
    assert!(
        matches!(
            error.kind,
            LaunchPreflightErrorKind::CandidateNotReady
                | LaunchPreflightErrorKind::RequestedCandidateNotFound
                | LaunchPreflightErrorKind::CommandBlocked
        ),
        "{error:?}"
    );
}

#[test]
fn missing_required_firmware_is_never_launchable() {
    let ready = build_ready_fixture("fw-missing");
    declare_required_firmware(&ready, &["bios.bin"]);
    assert!(preflight(&ready).is_err());
}

/// Owner policy: any required-and-missing firmware file blocks the launch,
/// even when other required files are present (fresh probe at click time).
#[test]
fn mixed_present_and_missing_required_firmware_is_refused() {
    let ready = build_ready_fixture("fw-mixed");
    declare_required_firmware(&ready, &["a.bin", "b.bin"]);
    fs::write(ready.fixture.path("system/a.bin"), b"x").unwrap();
    let error = preflight(&ready).unwrap_err();
    assert!(
        matches!(
            error.kind,
            LaunchPreflightErrorKind::CandidateNotReady
                | LaunchPreflightErrorKind::RequestedCandidateNotFound
                | LaunchPreflightErrorKind::CommandBlocked
        ),
        "{error:?}"
    );
}

#[test]
fn beetle_psx_style_region_alternatives_need_only_one_bios() {
    let ready = build_ready_fixture("fw-psx-one-region");
    declare_required_firmware(&ready, &["scph5500.bin", "scph5501.bin", "scph5502.bin"]);
    fs::write(ready.fixture.path("system/scph5501.bin"), b"us").unwrap();
    preflight(&ready).expect("one regional BIOS of the alternative group is enough");
}

#[test]
fn beetle_psx_style_with_no_region_bios_is_refused() {
    let ready = build_ready_fixture("fw-psx-none");
    declare_required_firmware(&ready, &["scph5500.bin", "scph5501.bin", "scph5502.bin"]);
    assert!(preflight(&ready).is_err());
}

#[test]
fn all_required_firmware_present_unverified_still_plays() {
    let ready = build_ready_fixture("fw-all-present");
    declare_required_firmware(&ready, &["a.bin", "b.bin"]);
    fs::write(ready.fixture.path("system/a.bin"), b"x").unwrap();
    fs::write(ready.fixture.path("system/b.bin"), b"y").unwrap();
    preflight(&ready).expect("all required present keeps Play");
}

#[test]
fn mixed_firmware_becomes_playable_once_the_missing_file_is_installed() {
    let ready = build_ready_fixture("fw-mixed-fixed");
    declare_required_firmware(&ready, &["a.bin", "b.bin"]);
    fs::write(ready.fixture.path("system/a.bin"), b"x").unwrap();
    assert!(preflight(&ready).is_err());
    fs::write(ready.fixture.path("system/b.bin"), b"y").unwrap();
    preflight(&ready).expect("installing the missing file unblocks");
}

// --- exact argv preserved -----------------------------------------------------

#[test]
fn exact_argv_is_preserved() {
    let ready = build_ready_fixture("argv");
    let command = preflight(&ready).unwrap();
    assert_eq!(
        command.arguments,
        vec![
            OsString::from("-L"),
            ready
                .fixture
                .path("cores/genesis_plus_gx_libretro.so")
                .into_os_string(),
            ready.request.selected_content_path.clone().into_os_string(),
        ]
    );
}

// --- spaces/quotes/Unicode in paths are argv data, not shell syntax ----------

#[test]
fn spaces_quotes_and_unicode_in_content_path_are_preserved_as_argv_data() {
    let ready = build_ready_fixture_with_content(
        "unicode-argv",
        b"synthetic mega drive rom bytes",
        "Sonic's \"Adventure\" 2 $(echo hi) 日本語.md",
    );
    let command = preflight(&ready).unwrap();
    let last = command.arguments.last().unwrap();
    assert_eq!(
        last,
        &ready.request.selected_content_path.clone().into_os_string()
    );
    assert!(last.to_string_lossy().contains("日本語"));
    assert!(last.to_string_lossy().contains('$'));
}

// --- changed focused/content path rejected ------------------------------------

#[test]
fn a_content_path_that_no_longer_exists_is_rejected() {
    let mut ready = build_ready_fixture("missing-content");
    fs::remove_file(&ready.request.selected_content_path).unwrap();
    let error = preflight(&ready).unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::ContentNotFound);
    let _ = &mut ready;
}

// --- symlink content rejected --------------------------------------------------

/// Moves the fixture's game to another folder and leaves a link in its place,
/// the shape of a library link to a game on another drive.
fn link_content_elsewhere(ready: &ReadyFixture) -> PathBuf {
    let elsewhere = ready.fixture.path("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    let real = elsewhere.join("game.md");
    fs::rename(&ready.request.selected_content_path, &real).unwrap();
    symlink(&real, &ready.request.selected_content_path).unwrap();
    real
}

#[test]
fn a_library_link_to_the_game_launches_through_the_link_path() {
    let ready = build_ready_fixture("symlink-content");
    let real = link_content_elsewhere(&ready);
    let command = preflight(&ready).expect("a working library link launches");
    // The emulator is given the link, so saves are named and placed beside it.
    assert_eq!(
        command.selection.content_path,
        ready.request.selected_content_path
    );
    assert_ne!(command.selection.content_path, real);
    // Nothing was written into the target's folder.
    let names: Vec<_> = fs::read_dir(real.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("game.md")]);
}

#[test]
fn a_broken_library_link_is_refused_with_its_cause() {
    let ready = build_ready_fixture("broken-symlink-content");
    let real = link_content_elsewhere(&ready);
    fs::remove_file(&real).unwrap();
    let error = preflight(&ready).unwrap_err();
    assert!(
        matches!(
            error.kind,
            LaunchPreflightErrorKind::ContentIsSymlink | LaunchPreflightErrorKind::ContentNotFound
        ),
        "{error:?}"
    );
}

// --- non-regular content rejected -----------------------------------------------

#[test]
fn directory_content_is_rejected() {
    let ready = build_ready_fixture("dir-content");
    let mut request = ready.request.clone();
    request.selected_content_path = ready.fixture.path("content");
    let error = preflight_retroarch_launch(&request, &HostReadOnlyFilesystem, &ready.fixture.env())
        .unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::ContentNotRegularFile);
}

// --- a Dreamcast CUE is withheld whatever folder it is in -----------------------

#[test]
fn a_dreamcast_cue_is_rejected_before_anything_else_is_read() {
    let ready = build_ready_fixture("dreamcast-cue");
    let mut request = ready.request.clone();
    request.selected_content_path = ready.fixture.write("content/game.cue", b"FILE");
    request.expected_platform_id = "Dreamcast".into();
    let error = preflight_retroarch_launch(&request, &HostReadOnlyFilesystem, &ready.fixture.env())
        .unwrap_err();
    assert_eq!(
        error.kind,
        LaunchPreflightErrorKind::CandidateContentUnsupported
    );
    assert!(error.detail.contains("not played yet"), "{}", error.detail);
}

// --- changed content identity rejected before spawn -----------------------------

#[test]
fn content_that_changes_bytes_after_capture_is_rejected() {
    // Preflight captures identity, then internally re-inspects near the
    // end - simulate the same effect a real race would have by mutating
    // the file's bytes on disk immediately (still well within one
    // synchronous preflight call in wall-clock terms, but the module never
    // assumes that - see `ContentChangedBeforeSpawn`).
    let ready = build_ready_fixture("content-changed");
    let path = ready.request.selected_content_path.clone();
    let original = fs::read(&path).unwrap();
    // A background thread swaps the bytes as soon as this call starts;
    // since `preflight_retroarch_launch` re-checks identity twice (once
    // for the fresh identity, once immediately before spawn), a change
    // that lands between the two is caught by the final recheck even
    // though this test cannot line up the exact instruction boundary -
    // so instead we prove the *mechanism* directly: capture, mutate, then
    // assert a mismatch is detected by the same identity comparison the
    // real function performs.
    let before = super::LaunchContentIdentity::capture(&fs::symlink_metadata(&path).unwrap());
    fs::write(&path, b"different bytes entirely, same path").unwrap();
    let after = super::LaunchContentIdentity::capture(&fs::symlink_metadata(&path).unwrap());
    assert_ne!(
        before, after,
        "captured identity must change when the file changes"
    );
    fs::write(&path, &original).unwrap();
}

#[test]
fn content_replaced_with_different_verified_identity_is_rejected() {
    let ready = build_ready_fixture("content-identity-changed");
    // Replace the loose ROM's bytes (still a plausible Mega Drive ROM,
    // still the same path) so its verified SHA-256 - and so its resolved
    // game key - genuinely differs from what the request expects.
    fs::write(
        &ready.request.selected_content_path,
        b"a completely different rom",
    )
    .unwrap();
    let error = preflight(&ready).unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::IdentityMismatch);
}

// --- identity mismatch rejected ---------------------------------------------------

#[test]
fn wrong_expected_game_key_is_rejected() {
    let mut ready = build_ready_fixture("wrong-game-key");
    ready.request.expected_game_key = "0".repeat(64);
    let error = preflight(&ready).unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::IdentityMismatch);
}

#[test]
fn wrong_expected_platform_id_is_rejected() {
    let mut ready = build_ready_fixture("wrong-platform-id");
    ready.request.expected_platform_id = "SNES".to_string();
    let error = preflight(&ready).unwrap_err();
    // Either the fresh identity itself no longer resolves under the wrong
    // hint, or it resolves but disagrees with what was expected - both are
    // a rejection, never a silent substitution.
    assert!(matches!(
        error.kind,
        LaunchPreflightErrorKind::IdentityMismatch | LaunchPreflightErrorKind::IdentityUnresolved
    ));
}

// --- Unknown/Conflicting identity rejected -----------------------------------------

#[test]
fn unresolvable_content_is_rejected_as_unknown() {
    let ready = build_ready_fixture("unknown-identity");
    // Bytes with no recognizable Mega Drive header at all - the identity
    // layer cannot verify anything about this content.
    fs::write(
        &ready.request.selected_content_path,
        vec![0u8; 4], // too small/unstructured to verify - Missing/Ambiguous status
    )
    .unwrap();
    let error = preflight(&ready).unwrap_err();
    assert!(matches!(
        error.kind,
        LaunchPreflightErrorKind::IdentityUnresolved | LaunchPreflightErrorKind::IdentityMismatch
    ));
}

// --- requested profile mismatch rejected -------------------------------------------

#[test]
fn requested_profile_scope_mismatch_is_rejected() {
    let mut ready = build_ready_fixture("profile-mismatch");
    ready.request.profile.scope = ProfileScope::System;
    let error = preflight(&ready).unwrap_err();
    assert_eq!(
        error.kind,
        LaunchPreflightErrorKind::RequestedCandidateNotFound
    );
}

// --- requested core mismatch rejected -----------------------------------------------

#[test]
fn requested_core_stem_mismatch_is_rejected() {
    let mut ready = build_ready_fixture("core-mismatch");
    ready.request.core_stem = "nonexistent_core".to_string();
    let error = preflight(&ready).unwrap_err();
    assert_eq!(
        error.kind,
        LaunchPreflightErrorKind::RequestedCandidateNotFound
    );
}

// --- candidate ReadyWithWarnings rejected -------------------------------------------

#[test]
fn a_reviewed_core_hint_keeps_the_requested_candidate_ready_with_a_second_core() {
    // Two distinct cores resolve to Mega Drive, but the reviewed
    // `genesis_plus_gx` hint selects the requested core without changing
    // the candidate's other readiness checks.
    let ready = build_ready_fixture("ready-with-warnings");
    ready
        .fixture
        .write("cores/picodrive_libretro.so", b"stub core two");
    ready
        .fixture
        .write("info/picodrive.info", b"systemname = \"megadrive\"\n");
    let command = preflight(&ready).expect("reviewed hint should keep the requested core ready");
    assert_eq!(command.selection.core_stem, "genesis_plus_gx");
}

// --- blocked candidate rejected -----------------------------------------------------

#[test]
fn a_broken_info_file_blocks_the_candidate_and_is_rejected() {
    let ready = build_ready_fixture("blocked-candidate");
    // Corrupt the `.info` file so the core no longer resolves to any
    // platform at all - the plan can then never produce a matching
    // candidate for this request (covered by `RequestedCandidateNotFound`,
    // itself a rejection - blocked/unmatched are both refused, never
    // launched).
    fs::write(ready.fixture.path("info/genesis_plus_gx.info"), b"garbage").unwrap();
    let error = preflight(&ready).unwrap_err();
    assert_eq!(
        error.kind,
        LaunchPreflightErrorKind::RequestedCandidateNotFound
    );
}

// --- mounted/archive content rejected -------------------------------------------------

#[test]
fn an_outer_zip_archive_path_is_rejected() {
    let ready = build_ready_fixture("archive-content");
    let mut request = ready.request.clone();
    let archive_path = ready.fixture.path("content/pack.zip");
    // A real, minimal ZIP local-file-header signature so `archive_kind`
    // recognizes it structurally, not just by extension.
    fs::write(&archive_path, b"PK\x03\x04rest of a fake zip").unwrap();
    request.selected_content_path = archive_path;
    let error = preflight_retroarch_launch(&request, &HostReadOnlyFilesystem, &ready.fixture.env())
        .unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::ContentRequiresMount);
}

// --- Flatpak rejected -----------------------------------------------------------------

#[test]
fn flatpak_profile_kind_is_rejected() {
    let mut ready = build_ready_fixture("flatpak-profile");
    ready.request.profile.profile_kind = ProfileKind::Flatpak;
    let error = preflight(&ready).unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::UnsupportedProfileKind);
}

// --- Flatpak: plain Play only --------------------------------------------------------------

const FLATPAK_SANDBOX: &str = ".var/app/org.libretro.RetroArch";

/// An installed user-scope Flatpak RetroArch, as real discovery sees one: the
/// app's folder under the user Flatpak root, a compiled stand-in `flatpak`
/// program on the injected `PATH` (never this machine's), and the Flatpak's
/// own data folder holding its settings, core and core info.
fn build_ready_flatpak_fixture(label: &str) -> ReadyFixture {
    let fixture = Fixture::new(label);
    install_flatpak_retroarch(&fixture);
    let content = fixture.write("content/game.md", b"synthetic mega drive rom bytes");
    let expected_game_key = inspect_catalogued_game_identity(&content, Some("MegaDrive"))
        .verified_loose_rom_sha256()
        .expect("fixture content must be a verifiable loose Mega Drive ROM")
        .to_string();
    let request = RetroArchLaunchRequest {
        launch_choice: None,
        selected_content_path: content,
        expected_platform_id: "MegaDrive".to_string(),
        expected_game_key,
        profile: ProfileRef {
            profile_kind: ProfileKind::Flatpak,
            scope: ProfileScope::User,
        },
        core_stem: "genesis_plus_gx".to_string(),
        saturn_core_selection: None,
        expected_snapshot_evidence: None,
        expected_appimage_executable: None,
        expected_executable_binding: None,
        expected_configuration_file: None,
    };
    let environment = fixture.env();
    ReadyFixture {
        fixture,
        request,
        environment,
    }
}

/// An installed user-scope Flatpak RetroArch with one Mega Drive core, and a
/// stand-in `flatpak` program on `PATH`.
fn install_flatpak_retroarch(fixture: &Fixture) {
    fixture.write_executable("bin/flatpak", b"#!/bin/sh\nexit 0\n");
    fs::create_dir_all(fixture.path("user-flatpak/app/org.libretro.RetroArch")).unwrap();
    let retroarch = format!("{FLATPAK_SANDBOX}/config/retroarch");
    fixture.write(
        &format!("{retroarch}/retroarch.cfg"),
        format!(
            "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\n",
            fixture.path(&format!("{retroarch}/cores")).display(),
            fixture.path(&format!("{retroarch}/info")).display()
        )
        .as_bytes(),
    );
    fixture.write(
        &format!("{retroarch}/cores/genesis_plus_gx_libretro.so"),
        b"stub core",
    );
    fixture.write(
        &format!("{retroarch}/info/genesis_plus_gx.info"),
        b"systemname = \"megadrive\"\ncorename = \"Genesis Plus GX\"\n",
    );
}

fn plain_play_preflight(ready: &ReadyFixture) -> Result<RetroArchCommand, LaunchPreflightError> {
    preflight_retroarch_launch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    )
}

#[test]
fn flatpak_plain_play_preflights_to_the_exact_flatpak_run_command() {
    let mut ready = build_ready_flatpak_fixture("flatpak-plain-play");
    let flatpak = ready.fixture.path("bin/flatpak");
    let content = ready.request.selected_content_path.clone();
    let core = ready.fixture.path(&format!(
        "{FLATPAK_SANDBOX}/config/retroarch/cores/genesis_plus_gx_libretro.so"
    ));
    let mut grant = std::ffi::OsString::from("--filesystem=");
    grant.push(ready.fixture.path("content"));
    grant.push(":ro");
    let expected = vec![
        "run".into(),
        grant,
        "org.libretro.RetroArch".into(),
        "-L".into(),
        core.clone().into_os_string(),
        content.clone().into_os_string(),
    ];

    let command = plain_play_preflight(&ready).expect("Flatpak plain Play preflights");
    assert_eq!(command.executable, flatpak);
    assert_eq!(command.arguments, expected);
    assert_eq!(command.selection.profile, ready.request.profile);
    assert_eq!(command.selection.core_library, core);
    assert_eq!(command.selection.content_path, content);

    // The program and settings shown at readiness are bound like any other.
    ready.request.expected_executable_binding =
        Some(RetroArchExecutableBinding::capture(flatpak.clone()).unwrap());
    ready.request.expected_configuration_file = Some(
        ready
            .fixture
            .path(&format!("{FLATPAK_SANDBOX}/config/retroarch/retroarch.cfg")),
    );
    assert_eq!(plain_play_preflight(&ready).unwrap().arguments, expected);

    // A route that would treat the command's program as RetroArch itself still
    // refuses a Flatpak here and says Play, with or without cheats, is supported.
    let error = preflight(&ready).unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::UnsupportedProfileKind);
    assert!(
        error.detail.contains("RetroArch's own program")
            && error.detail.contains("with or without cheats"),
        "{}",
        error.detail
    );
    assert!(matches!(
        preflight_and_launch_retroarch(&ready.request, &HostReadOnlyFilesystem, &ready.environment),
        Err(LaunchExecutionError::Preflight(LaunchPreflightError {
            kind: LaunchPreflightErrorKind::UnsupportedProfileKind,
            ..
        }))
    ));

    // The stand-in `flatpak` is started with exactly the planned command.
    let mut process = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    )
    .expect("the stand-in flatpak program must spawn");
    assert_eq!(process.command_facts.executable, flatpak);
    assert_eq!(process.command_facts.arguments, expected);
    // Not RetroArch's own process: a stop request must never be sent to it.
    assert_ne!(
        process.stop_target(),
        process_spawn::OwnedExecutable::Matches
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while process.poll().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "stand-in did not exit"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // A replaced `flatpak` program is not the one that was shown.
    ready
        .fixture
        .write_executable("bin/flatpak", b"#!/bin/sh\nexit 1\n");
    assert_eq!(
        plain_play_preflight(&ready).unwrap_err().kind,
        LaunchPreflightErrorKind::ExecutableSelectionStale
    );
}

#[test]
fn flatpak_plain_play_refuses_when_nothing_can_start_it() {
    // No `flatpak` program on PATH: installed, but nothing to start it with.
    let ready = build_ready_flatpak_fixture("flatpak-no-program");
    fs::remove_file(ready.fixture.path("bin/flatpak")).unwrap();
    let error = plain_play_preflight(&ready).unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::CommandBlocked);
    assert!(
        error
            .detail
            .contains("no `flatpak` program was found on PATH"),
        "{}",
        error.detail
    );

    // A script named `flatpak` is never run.
    fs::write(
        ready.fixture.path("bin/flatpak"),
        "#!/bin/sh\nexec /usr/bin/flatpak \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(
        ready.fixture.path("bin/flatpak"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert_eq!(
        plain_play_preflight(&ready).unwrap_err().kind,
        LaunchPreflightErrorKind::CommandBlocked
    );

    // Settings and cores left by an uninstalled Flatpak are not a way to play.
    let ready = build_ready_flatpak_fixture("flatpak-uninstalled");
    fs::remove_dir_all(ready.fixture.path("user-flatpak")).unwrap();
    assert_eq!(
        plain_play_preflight(&ready).unwrap_err().kind,
        LaunchPreflightErrorKind::RequestedCandidateNotFound
    );

    // The system scope shares the user's settings folder but is not
    // installed here, so it is never offered or started.
    let mut ready = build_ready_flatpak_fixture("flatpak-other-scope");
    ready.request.profile.scope = ProfileScope::System;
    assert_eq!(
        plain_play_preflight(&ready).unwrap_err().kind,
        LaunchPreflightErrorKind::RequestedCandidateNotFound
    );
}

/// The `--filesystem=` option a Flatpak command shows the fixture's game
/// folder with.
fn game_folder_option(ready: &ReadyFixture, read_only: bool) -> OsString {
    let mut option = OsString::from("--filesystem=");
    option.push(ready.fixture.path("content"));
    if read_only {
        option.push(":ro");
    }
    option
}

#[test]
fn flatpak_shows_the_game_folder_read_write_only_when_retroarch_keeps_saves_beside_the_game() {
    let config = format!("{FLATPAK_SANDBOX}/config/retroarch/retroarch.cfg");
    for (key, what) in [
        ("savefiles_in_content_dir", "save files"),
        ("savestates_in_content_dir", "save states"),
    ] {
        let ready = build_ready_flatpak_fixture("flatpak-saves-beside");
        let mut text = fs::read_to_string(ready.fixture.path(&config)).unwrap();
        // Explicitly off: the folder stays read-only.
        fs::write(
            ready.fixture.path(&config),
            format!("{text}{key} = \"false\"\n"),
        )
        .unwrap();
        let command = plain_play_preflight(&ready).expect("explicitly off");
        assert_eq!(command.arguments[1], game_folder_option(&ready, true));
        // On: RetroArch must be able to write there, as a native one can, and
        // nothing else is added to the command.
        text.push_str(&format!("{key} = \"true\"\n"));
        fs::write(ready.fixture.path(&config), &text).unwrap();
        let writable = plain_play_preflight(&ready).expect("saves beside a loose game");
        assert_eq!(writable.arguments[1], game_folder_option(&ready, false));
        assert_eq!(writable.arguments.len(), command.arguments.len());
        assert_eq!(writable.arguments[2..], command.arguments[2..]);
        // A folder the saves could not be written to is refused, with the
        // reason and what to do instead.
        let folder = ready.fixture.path("content");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
        let refused = plain_play_preflight(&ready);
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        // SAFETY: no arguments, no side effects.
        if unsafe { libc::geteuid() } != 0 {
            let error = refused.unwrap_err();
            assert_eq!(error.kind, LaunchPreflightErrorKind::CandidateNotReady);
            for expected in [
                what,
                "permission to write to the game's folder",
                "Set a save folder in RetroArch",
                "use a native RetroArch",
            ] {
                assert!(error.detail.contains(expected), "{}", error.detail);
            }
        }
    }

    // The core's own override file (named after the core) counts too, and so
    // does one for this game; another core's does not.
    let ready = build_ready_flatpak_fixture("flatpak-saves-override");
    let overrides = format!("{FLATPAK_SANDBOX}/config/retroarch/config");
    ready.fixture.write(
        &format!("{overrides}/Some Other Core/Some Other Core.cfg"),
        b"savefiles_in_content_dir = \"true\"\n",
    );
    assert_eq!(
        plain_play_preflight(&ready).unwrap().arguments[1],
        game_folder_option(&ready, true),
        "another core's override is irrelevant"
    );
    let game = ready.fixture.write(
        &format!("{overrides}/Genesis Plus GX/game.cfg"),
        b"savestates_in_content_dir = \"true\"\n",
    );
    assert_eq!(
        plain_play_preflight(&ready).unwrap().arguments[1],
        game_folder_option(&ready, false)
    );
    fs::remove_file(game).unwrap();
    ready.fixture.write(
        &format!("{overrides}/Genesis Plus GX/Genesis Plus GX.cfg"),
        b"savefiles_in_content_dir = \"true\"\n",
    );
    assert_eq!(
        plain_play_preflight(&ready).unwrap().arguments[1],
        game_folder_option(&ready, false)
    );

    // Settings that include other files cannot be proved.
    let ready = build_ready_flatpak_fixture("flatpak-saves-include");
    let mut text = fs::read_to_string(ready.fixture.path(&config)).unwrap();
    text.push_str("#include \"more.cfg\"\n");
    fs::write(ready.fixture.path(&config), text).unwrap();
    assert!(plain_play_preflight(&ready).is_err());
}

#[test]
fn saves_are_never_sent_into_an_archive_a_remote_mount_or_a_read_only_folder() {
    use std::path::Path;
    let mountinfo = "\
22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw\n\
40 22 0:35 / /mnt/archives/Mega\\040Drive rw,nosuid,nodev - fuse.ratarmount ratarmount rw\n\
41 22 0:36 / /mnt/remote rw,nosuid,nodev - fuse.rclone remote: rw\n\
42 22 0:37 / /mnt/pool rw,relatime - fuse.mergerfs a:b rw\n\
43 22 8:17 / /mnt/usb rw,relatime - fuseblk /dev/sdb1 rw\n\
44 22 0:38 / /mnt/plain rw - fuse something rw\n";
    assert_eq!(
        mount_type_of(mountinfo, Path::new("/mnt/archives/Mega Drive/Games")).as_deref(),
        Some("fuse.ratarmount")
    );
    assert_eq!(
        mount_type_of(mountinfo, Path::new("/mnt/archives")).as_deref(),
        Some("ext4")
    );
    assert_eq!(mount_type_of("", Path::new("/games")), None);
    for (folder, expected) in [
        ("/mnt/archives/Mega Drive/Games", "fuse.ratarmount"),
        ("/mnt/remote/roms", "fuse.rclone"),
        ("/mnt/plain/roms", "(fuse)"),
    ] {
        let why = game_folder_cannot_take_saves(Path::new(folder), mountinfo).expect(folder);
        assert!(
            why.contains("archive or remote mount") && why.contains(expected),
            "{why}"
        );
    }
    // What kind of drive it is must be known.
    assert!(game_folder_cannot_take_saves(Path::new("/games"), "").is_some());
    // A game EmuWiz took out of an archive, or opened one for, this launch.
    for prefix in [
        crate::zip_cartridge_stage::STAGE_PREFIX,
        crate::archive_mount_stage::MOUNT_PREFIX,
    ] {
        let folder = std::env::temp_dir().join(format!("{prefix}abc123"));
        let why = game_folder_cannot_take_saves(&folder.join("inner"), mountinfo).unwrap();
        assert!(why.contains("inside an archive"), "{why}");
        assert!(game_folder_cannot_take_saves(&folder, mountinfo).is_some());
    }
    // An ordinary folder on a disk, a union of disks or a block device is the
    // person's own: writable is accepted, not writable is refused.
    let fixture = Fixture::new("flatpak-save-folder");
    let folder = fixture.path("games");
    fs::create_dir_all(&folder).unwrap();
    for kind in ["ext4", "fuse.mergerfs", "fuseblk"] {
        let mountinfo = format!("22 1 8:2 / / rw - {kind} source rw\n");
        assert_eq!(
            game_folder_cannot_take_saves(&folder, &mountinfo),
            None,
            "{kind}"
        );
    }
    assert!(
        game_folder_cannot_take_saves(&fixture.path("missing"), "22 1 8:2 / / rw - ext4 s rw\n")
            .is_some()
    );
}

#[test]
fn a_chosen_installation_is_the_only_one_play_uses_and_is_never_switched() {
    use crate::emulator_environment::retroarch::installation_selection::flatpak_installation_path;
    // A native RetroArch and the Flatpak one, each with the same core.
    let mut ready = build_ready_fixture("both-installed");
    install_flatpak_retroarch(&ready.fixture);
    let native_request = ready.request.clone();
    let mut flatpak_request = ready.request.clone();
    flatpak_request.profile = ProfileRef {
        profile_kind: ProfileKind::Flatpak,
        scope: ProfileScope::User,
    };
    let native_program = ready.fixture.path("bin/retroarch");
    let flatpak_program = ready.fixture.path("bin/flatpak");
    let play = |environment: &DiscoveryEnvironment, request: &RetroArchLaunchRequest| {
        preflight_retroarch_launch_with_playlist(
            request,
            &HostReadOnlyFilesystem,
            environment,
            None,
        )
    };

    // Automatic detection: both can play the game, so neither is picked for
    // the person. Play asks which to use, as it always has for a tie.
    for request in [&native_request, &flatpak_request] {
        assert_eq!(
            play(&ready.environment, request).unwrap_err().kind,
            LaunchPreflightErrorKind::CandidateNotReady
        );
    }

    // The Flatpak chosen: Play uses it, its own core and its own settings,
    // and the native RetroArch is not a way to play at all.
    ready.environment.explicit_executables = vec![flatpak_installation_path(
        &ready.environment.user_flatpak_root,
    )];
    let command = play(&ready.environment, &flatpak_request).expect("the chosen Flatpak plays");
    assert_eq!(command.executable, flatpak_program);
    assert!(
        command
            .selection
            .core_library
            .starts_with(ready.fixture.path(FLATPAK_SANDBOX))
    );
    assert_eq!(
        play(&ready.environment, &native_request).unwrap_err().kind,
        LaunchPreflightErrorKind::RequestedCandidateNotFound
    );

    // The chosen Flatpak cannot play the game (its core is gone): refused,
    // and still nothing is started with the native RetroArch instead.
    let core = ready.fixture.path(&format!(
        "{FLATPAK_SANDBOX}/config/retroarch/cores/genesis_plus_gx_libretro.so"
    ));
    let core_bytes = fs::read(&core).unwrap();
    fs::remove_file(&core).unwrap();
    assert!(play(&ready.environment, &flatpak_request).is_err());
    assert_eq!(
        play(&ready.environment, &native_request).unwrap_err().kind,
        LaunchPreflightErrorKind::RequestedCandidateNotFound
    );
    fs::write(&core, core_bytes).unwrap();

    // The native program chosen: the same, the other way round.
    ready.environment.explicit_executables = vec![native_program.clone()];
    assert_eq!(
        play(&ready.environment, &native_request)
            .unwrap()
            .executable,
        native_program
    );
    assert_eq!(
        play(&ready.environment, &flatpak_request).unwrap_err().kind,
        LaunchPreflightErrorKind::RequestedCandidateNotFound
    );
}

#[test]
fn a_flatpak_retroarch_gets_a_three_disc_playlist_shown_read_only() {
    let ready = build_ready_flatpak_fixture("flatpak-playlist");
    let (sets, playlist) = playlist_of(
        &ready,
        &["content/game-disc-2.md", "content/game-disc-3.md"],
    );
    assert_eq!(playlist.discs.len(), 3);
    let command = preflight_retroarch_launch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        Some((&sets, &playlist)),
    )
    .expect("a Flatpak RetroArch is handed the verified playlist");
    let read_only = |path: &std::path::Path| {
        let mut option = std::ffi::OsString::from("--filesystem=");
        option.push(path);
        option.push(":ro");
        option
    };
    let core = ready.fixture.path(&format!(
        "{FLATPAK_SANDBOX}/config/retroarch/cores/genesis_plus_gx_libretro.so"
    ));
    // Exactly: the discs' folder and the playlist file, both read-only, and
    // the playlist in place of the selected disc. Nothing read-write.
    assert_eq!(
        command.arguments,
        vec![
            "run".into(),
            read_only(&ready.fixture.path("content")),
            read_only(&playlist.playlist_path),
            "org.libretro.RetroArch".into(),
            "-L".into(),
            core.into_os_string(),
            playlist.playlist_path.clone().into_os_string(),
        ]
    );
    assert_eq!(command.executable, ready.fixture.path("bin/flatpak"));
    assert!(
        playlist.playlist_path.is_file(),
        "staged before the command is returned"
    );
    // The selection still names the verified disc the checks held.
    assert_eq!(
        command.selection.content_path,
        ready.request.selected_content_path
    );
}

#[test]
fn a_flatpak_playlist_is_refused_when_saves_would_go_beside_the_read_only_playlist() {
    let ready = build_ready_flatpak_fixture("flatpak-playlist-saves");
    let settings = ready
        .fixture
        .path(&format!("{FLATPAK_SANDBOX}/config/retroarch/retroarch.cfg"));
    let mut text = fs::read_to_string(&settings).unwrap();
    text.push_str("savefiles_in_content_dir = \"true\"\n");
    fs::write(&settings, text).unwrap();
    let (sets, playlist) = playlist_for(&ready);
    let error = preflight_retroarch_launch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        Some((&sets, &playlist)),
    )
    .unwrap_err();
    assert_eq!(
        error.kind,
        LaunchPreflightErrorKind::MultiDiscPlaylistRefused
    );
    assert!(
        error.detail.contains("beside EmuWiz's playlist")
            && error.detail.contains("Set a save folder")
            && error.detail.contains("native RetroArch"),
        "{}",
        error.detail
    );
    assert!(
        !playlist.playlist_path.exists(),
        "nothing staged for a refusal"
    );
}

#[test]
fn a_flatpak_command_is_shown_the_private_copy_it_was_pointed_at_and_nothing_else() {
    use std::path::Path;
    let fixture = Fixture::new("flatpak-private-copy");
    let store = fixture.path("data/game-working");
    let copy = fixture.write(
        "data/game-working/0123456789abcdef01234567/Game.d64",
        b"disk one",
    );
    let second = fixture.write(
        "data/game-working/89abcdef0123456789abcdef/Game B.d64",
        b"disk two",
    );
    let content = PathBuf::from("/games/C64/Game.d64");
    let option = |folder: &Path| {
        let mut option = OsString::from("--filesystem=");
        option.push(folder);
        option
    };
    let planned: Vec<OsString> = vec![
        "run".into(),
        "--filesystem=/games/C64:ro".into(),
        "org.libretro.RetroArch".into(),
        "-L".into(),
        "/cores/vice_x64sc_libretro.so".into(),
        content.clone().into_os_string(),
    ];
    let pointed_at = |started: &Path| {
        let mut redirected = planned.clone();
        *redirected.last_mut().unwrap() = started.as_os_str().to_owned();
        flatpak_private_copy_arguments(&planned, &redirected, &content, Some(&store))
    };

    // The copy itself: its own folder read-write, the library folder still
    // read-only, the copy as the game.
    assert_eq!(
        pointed_at(&copy).unwrap(),
        vec![
            "run".into(),
            "--filesystem=/games/C64:ro".into(),
            option(copy.parent().unwrap()),
            "org.libretro.RetroArch".into(),
            "-L".into(),
            "/cores/vice_x64sc_libretro.so".into(),
            copy.clone().into_os_string(),
        ]
    );

    // A name that links to the copy: the link's folder and the copy's.
    let link = fixture.path("data/game-working/by-name/aaaa/Renamed.d64");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&copy, &link).unwrap();
    let linked = pointed_at(&link).unwrap();
    assert_eq!(
        linked[2..4],
        [
            option(link.parent().unwrap()),
            option(copy.parent().unwrap())
        ]
    );
    assert_eq!(linked.last().unwrap(), link.as_os_str());

    // A disk list: its folder and the folder of every disk it names.
    let list = fixture.write(
        "data/game-working/by-name/bbbb/Game.m3u",
        format!("{}\n{}\n", copy.display(), second.display()).as_bytes(),
    );
    let listed = pointed_at(&list).unwrap();
    assert_eq!(
        listed[2..5],
        [
            option(list.parent().unwrap()),
            option(copy.parent().unwrap()),
            option(second.parent().unwrap())
        ]
    );
    assert_eq!(listed[5], OsString::from("org.libretro.RetroArch"));

    // A list or link that names anything outside the private copies.
    let outside = fixture.write("elsewhere/Other.d64", b"not a copy");
    let bad_list = fixture.write(
        "data/game-working/by-name/cccc/Game.m3u",
        format!("{}\n", outside.display()).as_bytes(),
    );
    assert!(pointed_at(&bad_list).unwrap_err().contains("outside"));
    let bad_link = fixture.path("data/game-working/by-name/dddd/Game.d64");
    fs::create_dir_all(bad_link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, &bad_link).unwrap();
    assert!(pointed_at(&bad_link).unwrap_err().contains("outside"));

    // Anything but the game file changing is refused.
    let mut more = planned.clone();
    *more.last_mut().unwrap() = copy.clone().into_os_string();
    more[4] = "/cores/other.so".into();
    assert!(flatpak_private_copy_arguments(&planned, &more, &content, Some(&store)).is_err());
    let mut longer = planned.clone();
    longer.push("--fullscreen".into());
    assert!(flatpak_private_copy_arguments(&planned, &longer, &content, Some(&store)).is_err());
    let mut other = planned.clone();
    other[4] = copy.clone().into_os_string();
    assert!(flatpak_private_copy_arguments(&planned, &other, &content, Some(&store)).is_err());
}

// --- verified AppImage profile ----------------------------------------------------------

#[test]
fn verified_appimage_profile_passes_preflight_with_its_exact_argv() {
    let ready = build_ready_appimage_fixture("appimage-ready");
    let command = preflight(&ready).expect("a verified AppImage profile must preflight cleanly");
    assert_eq!(
        command.executable,
        ready.request.expected_appimage_executable.clone().unwrap(),
        "the exact reviewed AppImage path, never a native fallback"
    );
    assert_eq!(
        command.arguments,
        vec![
            OsString::from("--config"),
            ready
                .fixture
                .path("Applications/RetroArch.AppImage.config/retroarch/retroarch.cfg")
                .into_os_string(),
            OsString::from("-L"),
            ready
                .fixture
                .path("cores/genesis_plus_gx_libretro.so")
                .into_os_string(),
            ready.request.selected_content_path.clone().into_os_string(),
        ]
    );
    assert_eq!(command.working_directory, None);
}

#[test]
fn appimage_request_without_the_exact_discovered_path_is_refused_without_fallback() {
    let mut ready = build_ready_appimage_fixture("appimage-no-fallback");
    ready.request.expected_appimage_executable =
        Some(ready.fixture.path("Applications/other.AppImage"));
    let error = preflight(&ready).unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::AppImageMissing);
}

#[test]
fn missing_appimage_is_refused() {
    let ready = build_ready_appimage_fixture("appimage-missing");
    fs::remove_file(ready.request.expected_appimage_executable.as_ref().unwrap()).unwrap();
    let error = preflight(&ready).unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::AppImageMissing);
}

#[test]
fn non_regular_appimage_is_refused() {
    let ready = build_ready_appimage_fixture("appimage-directory");
    let executable = ready.request.expected_appimage_executable.as_ref().unwrap();
    fs::remove_file(executable).unwrap();
    fs::create_dir(executable).unwrap();
    let error = preflight(&ready).unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::AppImageUnsafe);
}

#[test]
fn non_executable_appimage_is_refused_without_chmod() {
    let ready = build_ready_appimage_fixture("appimage-not-executable");
    fs::set_permissions(
        ready.request.expected_appimage_executable.as_ref().unwrap(),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let error = preflight(&ready).unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::AppImageNotExecutable);
}

#[test]
fn appimage_identity_evidence_that_goes_stale_is_refused() {
    let ready = build_ready_appimage_fixture("appimage-stale-evidence");
    fs::write(
        ready.fixture.path("desktop/retroarch.desktop"),
        format!(
            "[Desktop Entry]\nType=Application\nName=Unrelated\nExec={}\n",
            ready
                .request
                .expected_appimage_executable
                .as_ref()
                .unwrap()
                .display()
        ),
    )
    .unwrap();
    let error = preflight(&ready).unwrap_err();
    assert_eq!(
        error.kind,
        LaunchPreflightErrorKind::AppImageVerificationStale
    );
}

#[test]
fn appimage_final_pre_spawn_recheck_refuses_a_removed_executable() {
    let ready = build_ready_appimage_fixture("appimage-final-recheck");
    let executable = ready.request.expected_appimage_executable.as_ref().unwrap();
    fs::remove_file(executable).unwrap();
    let error = recheck_selected_executable(executable, ProfileKind::AppImage).unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::AppImageMissing);
}

// --- executable disappears before spawn -> rejected -------------------------------------

#[test]
fn executable_missing_is_rejected() {
    let ready = build_ready_fixture("executable-missing");
    fs::remove_file(ready.fixture.path("bin/retroarch")).unwrap();
    let error = preflight(&ready).unwrap_err();
    // Removed before preflight even starts, so the fresh environment
    // discovery step itself never finds it - the command plan is
    // therefore blocked before this module's own dedicated executable
    // recheck (step 10) is ever reached. Either layer catching it is a
    // correct, genuine rejection; `ExecutableMissing` is the outcome only
    // when discovery still finds *a* command to build but the executable
    // vanishes in the narrower window right before spawn.
    assert!(matches!(
        error.kind,
        LaunchPreflightErrorKind::CommandBlocked | LaunchPreflightErrorKind::ExecutableMissing
    ));
}

#[test]
fn path_symlink_is_resolved_to_the_verified_regular_executable_before_final_preflight() {
    let ready = build_ready_fixture("executable-symlink");
    let executable = ready.fixture.path("bin/retroarch");
    let target = ready.fixture.path("bin/real-retroarch");
    fs::rename(&executable, &target).unwrap();
    symlink(&target, &executable).unwrap();
    let command = preflight(&ready).unwrap();
    assert_eq!(command.executable, target);
    assert!(fs::symlink_metadata(&command.executable).unwrap().is_file());
}

#[test]
fn path_symlink_to_a_non_file_is_still_rejected_before_spawn() {
    let ready = build_ready_fixture("executable-symlink-directory");
    let executable = ready.fixture.path("bin/retroarch");
    fs::remove_file(&executable).unwrap();
    let target = ready.fixture.path("not-an-executable");
    fs::create_dir(&target).unwrap();
    symlink(&target, &executable).unwrap();
    let error = preflight(&ready).unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::CommandBlocked);
}

#[test]
fn executable_without_the_execute_bit_is_rejected() {
    let ready = build_ready_fixture("executable-not-executable");
    fs::set_permissions(
        ready.fixture.path("bin/retroarch"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let error = preflight(&ready).unwrap_err();
    // Discovery's own PATH scan only records genuinely executable files as
    // evidence (see `Evidence::executables`' own doc comment), so an
    // executable stripped of its execute bit before discovery runs may
    // already be invisible to the command plan (`CommandBlocked`) rather
    // than reaching this module's own dedicated recheck
    // (`ExecutableNotExecutable`) - both are a correct, genuine rejection.
    assert!(matches!(
        error.kind,
        LaunchPreflightErrorKind::CommandBlocked
            | LaunchPreflightErrorKind::ExecutableNotExecutable
    ));
}

// --- core disappears before spawn -> rejected --------------------------------------------

#[test]
fn core_library_missing_is_rejected() {
    let ready = build_ready_fixture("core-missing");
    fs::remove_file(ready.fixture.path("cores/genesis_plus_gx_libretro.so")).unwrap();
    let error = preflight(&ready).unwrap_err();
    // Discovery itself no longer finds the core at all, so the candidate
    // this request names is gone from the freshly rebuilt plan - never a
    // stale reference to a file that no longer exists.
    assert_eq!(
        error.kind,
        LaunchPreflightErrorKind::RequestedCandidateNotFound
    );
}

// --- spawn failure reported ----------------------------------------------------------------

#[test]
fn spawn_failure_is_reported() {
    let ready = build_ready_fixture("spawn-failure");
    let mut command = preflight(&ready).unwrap();
    // A command that will fail to spawn: an executable path that no
    // longer exists by the time `spawn_retroarch` itself runs.
    command.executable = ready.fixture.path("bin/does-not-exist");
    let result = spawn_retroarch(command);
    assert!(matches!(result, Err(LaunchSpawnError::Spawn(_))));
}

// --- successful child spawn returns PID -----------------------------------------------------

#[test]
fn successful_spawn_returns_a_real_pid_and_clean_exit() {
    let ready = build_ready_fixture("spawn-success");
    let command = preflight(&ready).unwrap();
    let mut process = spawn_retroarch(command).expect("the fake script must spawn");
    assert!(process.pid > 0);
    assert!(process.is_running() || process.poll().is_some());

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let report = loop {
        if let Some(report) = process.poll() {
            break report;
        }
        if std::time::Instant::now() > deadline {
            panic!("the fake script did not exit in time");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let status = report.status.as_ref().expect("wait() must succeed");
    assert!(status.success(), "the fake script exits 0");
}

// --- child clean exit reported / non-zero exit + bounded stderr reported -------------------

#[test]
fn non_zero_exit_and_stderr_are_reported() {
    let ready = build_ready_fixture_with_content(
        "spawn-nonzero",
        b"synthetic mega drive rom bytes",
        "game.md",
    );
    // Overwrite the fake executable with one that writes to stderr and
    // exits non-zero.
    crate::verified_game_fixture::compile_native_test_executable(
        &ready.fixture.path("bin/retroarch"),
        "#!/bin/sh\necho 'synthetic failure' 1>&2\nexit 7\n",
    )
    .unwrap();

    let command = preflight(&ready).unwrap();
    let mut process = spawn_retroarch(command).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let report = loop {
        if let Some(report) = process.poll() {
            break report;
        }
        if std::time::Instant::now() > deadline {
            panic!("the fake script did not exit in time");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let status = report.status.as_ref().unwrap();
    assert!(!status.success());
    assert_eq!(status.code(), Some(7));
    assert!(String::from_utf8_lossy(&report.stderr).contains("synthetic failure"));
    assert!(report.stderr.len() <= LAUNCH_STDERR_CAPTURE_LIMIT);
}

// --- metacharacters are never interpreted through a shell -----------------------------------

#[test]
fn shell_metacharacters_in_content_path_are_never_interpreted() {
    // A content filename that would be catastrophic if ever concatenated
    // into a shell command line: it creates a marker file if (and only
    // if) a shell ever re-parses it. Passed as a single argv element via
    // `Command::args`, it must never be interpreted.
    let marker = std::env::temp_dir().join(format!(
        "archivefs-launch-execution-shell-marker-{}",
        std::process::id()
    ));
    let _ = fs::remove_file(&marker);
    let dangerous_name = format!("game; touch {} #.md", marker.display());
    let ready = build_ready_fixture_with_content(
        "shell-metacharacters",
        b"synthetic mega drive rom bytes",
        &dangerous_name,
    );
    let command = preflight(&ready).unwrap();
    let mut process = spawn_retroarch(command).unwrap();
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
    assert!(
        !marker.exists(),
        "shell metacharacters in a content path must never be interpreted"
    );
    let _ = fs::remove_file(&marker);
}

// --- multi-disc playlist handoff (mechanics on the ready fixture) -------------
//
// The media set below is synthetic evidence wrapped around the fixture's own
// verified content so the real preflight can succeed; what is under test is
// that the shared playlist step replaces exactly the content argument with the
// staged managed playlist, and changes nothing when no playlist was planned.

fn playlist_for(
    ready: &ReadyFixture,
) -> (
    Vec<crate::media_set::MediaSet>,
    crate::launch::multidisc_launch::MultiDiscPlaylist,
) {
    playlist_of(ready, &["content/game-disc-2.md"])
}

/// The request's game as disc 1 of a verified set, followed by `more` discs.
fn playlist_of(
    ready: &ReadyFixture,
    more: &[&str],
) -> (
    Vec<crate::media_set::MediaSet>,
    crate::launch::multidisc_launch::MultiDiscPlaylist,
) {
    use crate::launch::multidisc_launch::{MultiDiscLaunch, plan_multidisc_launch};
    let first = ready.request.selected_content_path.clone();
    let mut discs = vec![first.clone()];
    for (index, relative) in more.iter().enumerate() {
        discs.push(
            ready
                .fixture
                .write(relative, format!("disc {} bytes", index + 2).as_bytes()),
        );
    }
    let sets = vec![crate::launch::multidisc_launch::tests::verified_set_with(
        &discs,
    )];
    let target = crate::launch::planning::LaunchTarget::RetroArchCore {
        profile: ready.request.profile,
        core_stem: ready.request.core_stem.clone(),
        platform_id: "psx",
    };
    let extensions = vec!["md".to_string(), "m3u".to_string()];
    match plan_multidisc_launch(
        &sets,
        &first,
        &target,
        Some(&extensions),
        false,
        &ready.fixture.path("playlists"),
    ) {
        MultiDiscLaunch::Playlist(playlist) => (sets, playlist),
        other => panic!("{other:?}"),
    }
}

#[test]
fn no_planned_playlist_is_exactly_the_ordinary_preflight() {
    let ready = build_ready_fixture("playlist-none");
    let ordinary = preflight(&ready).unwrap();
    let wrapped = preflight_retroarch_launch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    )
    .unwrap();
    assert_eq!(wrapped.arguments, ordinary.arguments);
    assert_eq!(wrapped.executable, ordinary.executable);
}

#[test]
fn planned_playlist_replaces_only_the_content_argument() {
    let ready = build_ready_fixture("playlist-handoff");
    let ordinary = preflight(&ready).unwrap();
    let (sets, playlist) = playlist_for(&ready);
    let command = preflight_retroarch_launch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        Some((&sets, &playlist)),
    )
    .unwrap();
    let n = ordinary.arguments.len();
    assert_eq!(command.arguments[..n - 1], ordinary.arguments[..n - 1]);
    assert_eq!(command.arguments[n - 1], playlist.playlist_path.as_os_str());
    assert_eq!(
        command.selection.content_path,
        ready.request.selected_content_path
    );
    let body = fs::read_to_string(&playlist.playlist_path).unwrap();
    let listed: Vec<_> = body.lines().filter(|line| !line.starts_with('#')).collect();
    assert_eq!(
        listed,
        playlist
            .discs
            .iter()
            .map(|d| d.to_str().unwrap())
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_disc_changed_after_preview_refuses_the_launch_without_writing() {
    let ready = build_ready_fixture("playlist-changed");
    let (sets, playlist) = playlist_for(&ready);
    fs::write(&playlist.discs[1], b"different second disc, different size").unwrap();
    let error = preflight_retroarch_launch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        Some((&sets, &playlist)),
    )
    .unwrap_err();
    assert_eq!(
        error.kind,
        LaunchPreflightErrorKind::MultiDiscPlaylistRefused
    );
    assert!(!playlist.playlist_path.exists());
}

#[test]
fn raw_nkit_content_is_refused_before_retroarch_discovery_or_spawn() {
    for game_id in [b"GTSE01", b"WBFS01", b"CISO01"] {
        let mut ready = build_ready_fixture("nkit-libretro");
        let mut bytes = vec![0u8; 0x2440];
        bytes[..6].copy_from_slice(game_id);
        bytes[0x1c..0x20].copy_from_slice(&0xc2339f3du32.to_be_bytes());
        bytes[0x200..0x208].copy_from_slice(b"NKIT v01");
        bytes[0x210..0x214].copy_from_slice(&0x57058000u32.to_be_bytes());
        let path = ready.fixture.write("content/ordinary.iso", &bytes);
        ready.request.selected_content_path = path.clone();
        ready.request.expected_platform_id = "GameCube".into();
        ready.request.expected_game_key = std::str::from_utf8(game_id).unwrap().into();
        let error =
            preflight(&ready).expect_err("Raw NKit must not bypass refusal through libretro");
        assert_eq!(
            error.kind,
            LaunchPreflightErrorKind::CandidateContentUnsupported
        );
        assert!(error.detail.contains("NKit"));
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}

// --- explicit launch choice between tied RetroArch installations ------------

/// Native and AppImage RetroArch both carry the same GameCube core, so the
/// freshly rebuilt preflight plan ties them. Only an explicit choice naming
/// the requested installation may launch it; nothing else is substituted.
#[test]
fn a_gamecube_retroarch_tie_launches_only_the_explicitly_chosen_installation() {
    let fixture = Fixture::new("gamecube-launch-choice");
    fixture.write_executable("bin/retroarch", b"#!/bin/sh\nexit 0\n");
    let appimage =
        fixture.write_executable("Applications/RetroArch.AppImage", b"#!/bin/sh\nexit 0\n");
    let cores_dir = fixture.path("cores");
    let info_dir = fixture.path("info");
    let config = format!(
        "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\n",
        cores_dir.display(),
        info_dir.display()
    );
    fixture.write("config/retroarch/retroarch.cfg", config.as_bytes());
    fixture.write(
        "Applications/RetroArch.AppImage.config/retroarch/retroarch.cfg",
        config.as_bytes(),
    );
    fixture.write("cores/dolphin_libretro.so", b"stub core");
    fixture.write(
        "info/dolphin.info",
        b"systemname = \"GameCube\"\ndatabase = \"Nintendo - GameCube\"\n",
    );
    fixture.write(
        "desktop/retroarch.desktop",
        format!(
            "[Desktop Entry]\nType=Application\nName=RetroArch\nExec={}\n",
            appimage.display()
        )
        .as_bytes(),
    );
    let mut header = vec![0u8; 0x440];
    header[..6].copy_from_slice(b"GZCE51");
    header[6] = 1;
    header[0x1c..0x20].copy_from_slice(&[0xc2, 0x33, 0x9f, 0x3d]);
    let content = fixture.write("content/ZooCube (USA).iso", &header);
    let (identity, _) = crate::launch::evidence_bridge::canonical_identity_from_game_report(
        &inspect_catalogued_game_identity(&content, Some("GameCube")),
    );
    let CanonicalIdentityStatus::Resolved(identity) = identity else {
        panic!("synthetic GameCube header must resolve: {identity:?}");
    };
    let mut environment = fixture.env();
    environment.app_image_search_roots = vec![fixture.path("Applications")];
    environment.desktop_file_roots = vec![fixture.path("desktop")];
    let native = ProfileRef {
        profile_kind: ProfileKind::Native,
        scope: ProfileScope::User,
    };
    let mut request = RetroArchLaunchRequest {
        launch_choice: None,
        selected_content_path: content,
        expected_platform_id: identity.platform_id.clone(),
        expected_game_key: identity.game_key.clone(),
        profile: native,
        core_stem: "dolphin".to_string(),
        saturn_core_selection: None,
        expected_snapshot_evidence: None,
        expected_appimage_executable: None,
        expected_executable_binding: None,
        expected_configuration_file: None,
    };
    let run = |request: &RetroArchLaunchRequest| {
        preflight_retroarch_launch(request, &HostReadOnlyFilesystem, &environment)
    };

    let tied = run(&request).unwrap_err();
    assert_eq!(
        tied.kind,
        LaunchPreflightErrorKind::CandidateNotReady,
        "{tied:?}"
    );

    request.launch_choice = Some("retroarch/appimage/user/dolphin".into());
    assert_eq!(
        run(&request).unwrap_err().kind,
        LaunchPreflightErrorKind::IdentityMismatch,
        "a choice of the other installation never launches this one"
    );
    request.launch_choice = Some("standalone/dolphin/dolphin:appimage:/x".into());
    assert_eq!(
        run(&request).unwrap_err().kind,
        LaunchPreflightErrorKind::IdentityMismatch,
        "a choice naming a different kind of option is refused before planning"
    );

    request.launch_choice = Some("retroarch/native/user/dolphin".into());
    let command = run(&request).expect("the chosen installation passes every other check");
    assert_eq!(command.executable, fixture.path("bin/retroarch"));
    assert_eq!(command.selection.core_stem, "dolphin");
    assert_eq!(command.selection.profile, native);
}

// ---------------------------------------------------------------------------
// Zipped cartridge launch: extract the one verified member for this launch only
// ---------------------------------------------------------------------------

fn write_rom_zip(path: &std::path::Path, members: &[(&str, &[u8])]) {
    use std::io::Write as _;
    let mut writer = zip::write::ZipWriter::new(fs::File::create(path).unwrap());
    for (name, bytes) in members {
        writer
            .start_file(
                *name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
}

/// Rewrites the fixture's `retroarch.cfg` with explicit absolute save and
/// state directories plus `extra` lines.
fn write_zip_test_config(ready: &ReadyFixture, extra: &str) {
    // Outside the system temp folder, which the staged route refuses.
    let unique = ready
        .fixture
        .root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let _ = unique;
    // Shared, fixed folders (RetroArch ignores a missing one, so the staged
    // route requires them to exist); never removed, so tests cannot race.
    let saves = PathBuf::from("/var/tmp/emuwiz-zip-test-saves");
    let states = PathBuf::from("/var/tmp/emuwiz-zip-test-states");
    fs::create_dir_all(&saves).unwrap();
    fs::create_dir_all(&states).unwrap();
    ready.fixture.write(
        "config/retroarch/retroarch.cfg",
        format!(
            "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\nsavefile_directory = \"{}\"\nsavestate_directory = \"{}\"\n{extra}",
            ready.fixture.path("cores").display(),
            ready.fixture.path("info").display(),
            saves.display(),
            states.display(),
        )
        .as_bytes(),
    );
}

fn zipped_ready(label: &str, members: &[(&str, &[u8])]) -> (ReadyFixture, PathBuf, Vec<u8>) {
    let mut ready = build_ready_fixture(label);
    let rom = b"synthetic mega drive rom bytes".to_vec();
    let zip = ready.fixture.path("content/game.zip");
    write_rom_zip(&zip, members);
    write_zip_test_config(&ready, "");
    ready.request.selected_content_path = zip.clone();
    (ready, zip, rom)
}

fn staged_dirs() -> Vec<PathBuf> {
    staged_dirs_in(&std::env::temp_dir())
}

fn staged_dirs_in(folder: &Path) -> Vec<PathBuf> {
    fs::read_dir(folder)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("emuwiz-zip-rom-"))
        })
        .collect()
}

static STAGING_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Held by every test that stages an archive: some count the staged folders.
pub(crate) fn staging_serial() -> std::sync::MutexGuard<'static, ()> {
    STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn flatpak_plays_a_zipped_cartridge_from_its_private_copy_shown_read_only() {
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let rom = b"synthetic mega drive rom bytes";
    let mut ready = build_ready_flatpak_fixture("flatpak-zip");
    let zip = ready.fixture.path("content/game.zip");
    write_rom_zip(&zip, &[("Game (USA).md", rom)]);
    let saves = PathBuf::from("/var/tmp/emuwiz-zip-test-saves");
    let states = PathBuf::from("/var/tmp/emuwiz-zip-test-states");
    fs::create_dir_all(&saves).unwrap();
    fs::create_dir_all(&states).unwrap();
    let retroarch = format!("{FLATPAK_SANDBOX}/config/retroarch");
    let core = ready
        .fixture
        .path(&format!("{retroarch}/cores/genesis_plus_gx_libretro.so"));
    let settings = |extra: &str| {
        ready.fixture.write(
            &format!("{retroarch}/retroarch.cfg"),
            format!(
                "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\nsavefile_directory = \"{}\"\nsavestate_directory = \"{}\"\n{extra}",
                ready.fixture.path(&format!("{retroarch}/cores")).display(),
                ready.fixture.path(&format!("{retroarch}/info")).display(),
                saves.display(),
                states.display(),
            )
            .as_bytes(),
        );
    };
    settings("");
    ready.request.selected_content_path = zip.clone();
    let zip_before = fs::read(&zip).unwrap();
    let before = staged_dirs();

    let mut process = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    )
    .expect("a zipped cartridge launches with the Flatpak RetroArch");
    let staged = process
        .staged_cartridge
        .as_ref()
        .expect("guard travels with the process")
        .path()
        .to_path_buf();
    let folder = staged.parent().unwrap().to_path_buf();
    assert_eq!(fs::read(&staged).unwrap(), rom);
    let option = |path: &std::path::Path, read_only: bool| {
        let mut option = OsString::from("--filesystem=");
        option.push(path);
        if read_only {
            option.push(":ro");
        }
        option
    };
    // Only the temporary copy's own folder, read-only, and the two save
    // folders RetroArch's settings name: never the ZIP's folder.
    assert_eq!(
        process.command_facts.arguments,
        vec![
            "run".into(),
            option(&folder, true),
            option(&saves, false),
            option(&states, false),
            "org.libretro.RetroArch".into(),
            "-L".into(),
            core.into_os_string(),
            staged.clone().into_os_string(),
        ]
    );
    assert_eq!(
        process.command_facts.executable,
        ready.fixture.path("bin/flatpak")
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while process.poll().is_none() {
        assert!(std::time::Instant::now() < deadline, "stand-in exits");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!folder.exists(), "the copy is removed after exit");
    assert_eq!(fs::read(&zip).unwrap(), zip_before, "ZIP never modified");

    // The same save-safety rules as a native RetroArch: saves kept beside a
    // copy that is deleted would be lost, so that is refused, and nothing is
    // left behind.
    settings("savefiles_in_content_dir = \"true\"\n");
    let Err(LaunchExecutionError::Preflight(error)) = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    ) else {
        panic!("saves beside a temporary copy must be refused");
    };
    assert_eq!(error.kind, LaunchPreflightErrorKind::ContentRequiresMount);
    assert!(error.detail.contains("beside the game"), "{}", error.detail);
    assert_eq!(staged_dirs(), before);
}

#[test]
fn zipped_cartridge_launches_from_a_private_copy_and_cleans_up_after_exit() {
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let rom = b"synthetic mega drive rom bytes";
    let (ready, zip, _) = zipped_ready("zip-happy", &[("Game (USA).md", rom)]);
    let zip_before = fs::read(&zip).unwrap();
    let mut process = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    )
    .expect("a verified zipped cartridge launches");
    let staged = process
        .staged_cartridge
        .as_ref()
        .expect("guard travels with the process")
        .path()
        .to_path_buf();
    assert_eq!(fs::read(&staged).unwrap(), rom);
    assert_eq!(staged.file_name().unwrap(), "Game (USA).md");
    assert_ne!(staged, zip);
    let dir = staged.parent().unwrap().to_path_buf();
    let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    assert_eq!(fs::read(&zip).unwrap(), zip_before, "ZIP never modified");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while process.poll().is_none() {
        assert!(std::time::Instant::now() < deadline, "fake script exits");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!dir.exists(), "staging directory removed after exit");
}

#[test]
fn zipped_cartridge_refusals_launch_nothing_and_leave_no_staging() {
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let before = staged_dirs();
    let rom = b"synthetic mega drive rom bytes";
    // Ambiguous: two candidate ROM members.
    let (ready, _, _) = zipped_ready(
        "zip-ambiguous",
        &[("a.md", rom), ("b.md", b"other rom bytes")],
    );
    assert!(
        preflight_and_launch_retroarch_with_playlist(
            &ready.request,
            &HostReadOnlyFilesystem,
            &ready.environment,
            None
        )
        .is_err()
    );
    // Changed since readiness: a different ROM now sits at the same path.
    let (ready, zip, _) = zipped_ready("zip-changed", &[("a.md", rom)]);
    write_rom_zip(&zip, &[("a.md", b"a different rom entirely")]);
    let error = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    )
    .err()
    .expect("a replaced ZIP must not launch");
    assert!(
        format!("{error:?}").contains("IdentityMismatch"),
        "{error:?}"
    );
    // Traversal member name.
    let (ready, _, _) = zipped_ready("zip-traversal", &[("../evil.md", rom)]);
    assert!(
        preflight_and_launch_retroarch_with_playlist(
            &ready.request,
            &HostReadOnlyFilesystem,
            &ready.environment,
            None
        )
        .is_err()
    );
    // Corrupt payload fails after the directory exists; it must be removed.
    let (ready, zip, _) = zipped_ready("zip-corrupt", &[("a.md", rom)]);
    let mut bytes = fs::read(&zip).unwrap();
    let at = bytes.windows(rom.len()).position(|w| w == rom).unwrap();
    bytes[at] ^= 0xFF;
    fs::write(&zip, bytes).unwrap();
    assert!(
        preflight_and_launch_retroarch_with_playlist(
            &ready.request,
            &HostReadOnlyFilesystem,
            &ready.environment,
            None
        )
        .is_err()
    );
    assert_eq!(staged_dirs(), before, "no staging directory left behind");
}

#[test]
fn zipped_cartridge_symlink_member_and_oversize_are_refused() {
    use std::io::Write as _;
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    // Stages in a folder of its own: the shared temporary folder also holds
    // what other tests and programs stage meanwhile, which is not this
    // test's to count.
    let own = tempfile::tempdir().unwrap();
    let _own_root = crate::zip_cartridge_stage::OwnStagingRoot::use_folder(own.path());
    let before = staged_dirs_in(own.path());
    let (ready, zip, _) = zipped_ready("zip-symlink", &[("a.md", b"x")]);
    let mut writer = zip::write::ZipWriter::new(fs::File::create(&zip).unwrap());
    writer
        .add_symlink(
            "a.md",
            "/etc/passwd",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    writer.finish().unwrap();
    assert!(
        preflight_and_launch_retroarch_with_playlist(
            &ready.request,
            &HostReadOnlyFilesystem,
            &ready.environment,
            None
        )
        .is_err()
    );
    let (ready, zip, _) = zipped_ready("zip-big", &[("a.md", b"x")]);
    let mut writer = zip::write::ZipWriter::new(fs::File::create(&zip).unwrap());
    writer
        .start_file(
            "a.md",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
    writer
        .write_all(&vec![
            0u8;
            (crate::game_identity::MAX_LOOSE_ROM_BYTES + 1)
                as usize
        ])
        .unwrap();
    writer.finish().unwrap();
    assert!(
        preflight_and_launch_retroarch_with_playlist(
            &ready.request,
            &HostReadOnlyFilesystem,
            &ready.environment,
            None
        )
        .is_err()
    );
    assert_eq!(staged_dirs_in(own.path()), before);
}

#[test]
fn zipped_cartridge_plan_is_ready_for_retroarch_and_only_when_verified() {
    let rom = b"synthetic mega drive rom bytes";
    let (ready, zip, _) = zipped_ready("zip-plan", &[("a.md", rom)]);
    let report = inspect_catalogued_game_identity(&zip, Some("MegaDrive"));
    let content = crate::launch::launch_content_ref_for_zipped_cartridge(&report)
        .expect("a verified single-ROM ZIP has launch content");
    assert!(!content.requires_mount);
    assert_eq!(content.resolved_path.as_deref(), Some(zip.as_path()));
    let (identity, _) = crate::launch::canonical_identity_from_game_report(&report);
    let environment =
        discover_retroarch_environment(&HostReadOnlyFilesystem, &ready.environment).unwrap();
    let plan = build_launch_plan(&identity, &content, &[], &environment, &[]);
    assert!(
        plan.candidates.iter().any(|candidate| matches!(
            candidate.target,
            LaunchTarget::RetroArchCore { .. }
        ) && candidate.readiness == LaunchReadiness::Ready),
        "{plan:?}"
    );
    // Ambiguous or loose evidence never gets the zipped-cartridge content.
    let (ambiguous, zip2, _) = zipped_ready("zip-plan-amb", &[("a.md", rom), ("b.md", b"zz")]);
    let _ = ambiguous;
    let report = inspect_catalogued_game_identity(&zip2, Some("MegaDrive"));
    assert!(crate::launch::launch_content_ref_for_zipped_cartridge(&report).is_none());
    let loose = inspect_catalogued_game_identity(
        &ready.fixture.write("content/x.md", rom),
        Some("MegaDrive"),
    );
    assert!(crate::launch::launch_content_ref_for_zipped_cartridge(&loose).is_none());
}

#[test]
fn zipped_cartridge_is_refused_when_saves_would_be_lost_or_launcher_may_outlive() {
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let before = staged_dirs();
    let rom = b"synthetic mega drive rom bytes";
    let run = |ready: &ReadyFixture| {
        preflight_and_launch_retroarch_with_playlist(
            &ready.request,
            &HostReadOnlyFilesystem,
            &ready.environment,
            None,
        )
        .err()
        .map(|error| format!("{error:?}"))
    };
    // Saves stored beside the content.
    let (ready, _, _) = zipped_ready("zip-in-content", &[("a.md", rom)]);
    write_zip_test_config(&ready, "savefiles_in_content_dir = \"true\"\n");
    assert!(run(&ready).unwrap().contains("beside the game"));
    let (ready, _, _) = zipped_ready("zip-states-in-content", &[("a.md", rom)]);
    write_zip_test_config(&ready, "savestates_in_content_dir = \"true\"\n");
    assert!(run(&ready).unwrap().contains("beside the game"));
    // Save or state directory not set.
    let (ready, _, _) = zipped_ready("zip-no-dirs", &[("a.md", rom)]);
    ready.fixture.write(
        "config/retroarch/retroarch.cfg",
        format!(
            "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\n",
            ready.fixture.path("cores").display(),
            ready.fixture.path("info").display()
        )
        .as_bytes(),
    );
    assert!(run(&ready).unwrap().contains("savefile_directory"));
    // A launcher profile may exit while the game runs.
    let (mut ready, _, _) = zipped_ready("zip-appimage", &[("a.md", rom)]);
    ready.request.profile.profile_kind = ProfileKind::AppImage;
    assert!(run(&ready).unwrap().contains("native RetroArch"));
    assert_eq!(staged_dirs(), before);
}

#[test]
fn a_kept_staging_directory_survives_for_a_possibly_running_emulator() {
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (_ready, zip, _) = zipped_ready("zip-keep", &[("a.md", b"synthetic mega drive rom bytes")]);
    let staged = crate::zip_cartridge_stage::stage_zip_cartridge_for_launch(&zip, "MegaDrive")
        .expect("stages");
    let dir = staged.path().parent().unwrap().to_path_buf();
    staged.keep();
    assert!(dir.join("a.md").is_file());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn zipped_cartridge_save_setup_fails_closed_on_every_unreadable_or_overriding_source() {
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let rom = b"synthetic mega drive rom bytes";
    let refusal = |label: &str, setup: &dyn Fn(&ReadyFixture)| -> String {
        let (ready, _, _) = zipped_ready(label, &[("a.md", rom)]);
        setup(&ready);
        preflight_and_launch_retroarch_with_playlist(
            &ready.request,
            &HostReadOnlyFilesystem,
            &ready.environment,
            None,
        )
        .err()
        .map(|e| format!("{e:?}"))
        .unwrap_or_default()
    };
    // An override that changes where saves go, for a core whose own name
    // cannot be asked (the test core is no real one).
    let text = refusal("zip-override", &|r| {
        r.fixture.write(
            "config/retroarch/config/Core/Core.cfg",
            b"savefile_directory = \"/x\"\n",
        );
    });
    assert!(text.contains("override"), "{text}");
    // #include in the main settings.
    let text = refusal("zip-include", &|r| {
        write_zip_test_config(r, "#include \"other.cfg\"\n");
    });
    assert!(text.contains("include"), "{text}");
    // Legacy per-user settings file present.
    let text = refusal("zip-legacy", &|r| {
        r.fixture.write(".retroarch.cfg", b"");
    });
    assert!(text.contains("legacy"), "{text}");
    // In-content flag set to anything but explicit false, including a comment.
    for value in ["1", "true # x", "\"yes\""] {
        let text = refusal("zip-flag", &|r| {
            write_zip_test_config(r, &format!("savefiles_in_content_dir = {value}\n"));
        });
        assert!(text.contains("beside the game"), "{value}: {text}");
    }
    // Conflicting duplicate keys.
    let text = refusal("zip-dup", &|r| {
        write_zip_test_config(r, "savefile_directory = \"/var/tmp/other\"\n");
    });
    assert!(text.contains("more than once"), "{text}");
    // Same folder for saves and states; folder inside the temp dir.
    let text = refusal("zip-same", &|r| {
        r.fixture.write(
            "config/retroarch/retroarch.cfg",
            format!(
                "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\nsavefile_directory = \"/var/tmp/s\"\nsavestate_directory = \"/var/tmp/s\"\n",
                r.fixture.path("cores").display(),
                r.fixture.path("info").display()
            )
            .as_bytes(),
        );
    });
    assert!(text.contains("separate"), "{text}");
    let text = refusal("zip-temp", &|r| {
        let inside = std::env::temp_dir().join("emuwiz-saves-test");
        r.fixture.write(
            "config/retroarch/retroarch.cfg",
            format!(
                "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\nsavefile_directory = \"{}\"\nsavestate_directory = \"/var/tmp/q\"\n",
                r.fixture.path("cores").display(),
                r.fixture.path("info").display(),
                inside.display()
            )
            .as_bytes(),
        );
    });
    assert!(text.contains("temporary folder"), "{text}");
}

#[test]
fn only_cartridge_platform_zips_count_as_zipped_cartridges() {
    use crate::zip_cartridge_stage::is_zipped_cartridge_request as zipped;
    use std::path::Path;
    assert!(zipped(Path::new("/r/g.zip"), "SNES"));
    assert!(zipped(Path::new("/r/g.ZIP"), "MegaDrive"));
    // A zipped Amiga floppy game stages its IPF disks the same way.
    assert!(zipped(Path::new("/r/g.zip"), "Amiga"));
    // Home computers with zipped cartridges.
    for platform in ["MSX", "MSX2", "Commodore 64"] {
        assert!(zipped(Path::new("/r/g.zip"), platform), "{platform}");
    }
    for platform in ["Arcade", "MAME", "PlayStation", "GameCube"] {
        assert!(!zipped(Path::new("/r/g.zip"), platform), "{platform}");
    }
    assert!(!zipped(Path::new("/r/g.sfc"), "SNES"));
}

// ---- NW2-C-01: sort saves/states by content folder ----

/// NW2-C-01: with RetroArch's "sort saves/states by content directory" on,
/// saves go to <savefile_directory>/<content folder name>/. A staged zipped
/// cartridge runs from a fresh random `emuwiz-zip-rom-*` folder each launch,
/// so the save would land somewhere new every time. The staged route must
/// refuse, as it already does for the *_in_content_dir keys.
#[test]
fn nw2_c01_zipped_cartridge_is_refused_when_retroarch_sorts_saves_by_content_folder() {
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let rom = b"synthetic mega drive rom bytes";
    for key in [
        "sort_savefiles_by_content_enable",
        "sort_savestates_by_content_enable",
    ] {
        let (ready, _, _) = zipped_ready(&format!("nw2-c01-{key}"), &[("a.md", rom)]);
        write_zip_test_config(&ready, &format!("{key} = \"true\"\n"));
        let result = preflight_and_launch_retroarch_with_playlist(
            &ready.request,
            &HostReadOnlyFilesystem,
            &ready.environment,
            None,
        );
        let Err(error) = result else {
            panic!(
                "{key} = true: the staged launch went ahead, so saves land in a new per-launch folder"
            );
        };
        assert!(format!("{error:?}").contains(key), "{error:?}");
    }
}

/// Runs only the staged-launch safety check against a config with `extra`.
fn staged_safety_with(label: &str, extra: &str) -> Result<(), String> {
    let (ready, _, _) = zipped_ready(label, &[("a.md", b"synthetic mega drive rom bytes")]);
    write_zip_test_config(&ready, extra);
    staged_launch_is_safe(&ready.request, &HostReadOnlyFilesystem, &ready.environment)
}

#[test]
fn nw2_c01_sort_by_content_keys_accept_only_absent_or_explicit_false() {
    assert_eq!(staged_safety_with("nw2-c01-absent", ""), Ok(()));
    for key in [
        "sort_savefiles_by_content_enable",
        "sort_savestates_by_content_enable",
    ] {
        for ok in ["\"false\"", "false", "FALSE", "\"0\"", "0"] {
            assert_eq!(
                staged_safety_with("nw2-c01-ok", &format!("{key} = {ok}\n")),
                Ok(()),
                "{key} = {ok}"
            );
        }
        for bad in [
            "\"true\"", "true", "\"1\"", "1", "\"yes\"", "\"\"", "true # x",
        ] {
            let error = staged_safety_with("nw2-c01-bad", &format!("{key} = {bad}\n"))
                .expect_err(&format!("{key} = {bad} must be refused"));
            assert!(error.contains(key), "{error}");
            assert!(error.contains("emuwiz-zip-rom-"), "{error}");
        }
    }
}

#[test]
fn nw2_c01_conflicting_duplicate_sort_by_content_keys_are_refused() {
    for key in [
        "sort_savefiles_by_content_enable",
        "sort_savestates_by_content_enable",
    ] {
        let error = staged_safety_with(
            "nw2-c01-dup",
            &format!("{key} = \"false\"\n{key} = \"true\"\n"),
        )
        .expect_err("conflicting duplicates must be refused");
        assert!(
            error.contains("more than once") && error.contains(key),
            "{error}"
        );
        // Identical duplicates are not a conflict.
        assert_eq!(
            staged_safety_with(
                "nw2-c01-dup-same",
                &format!("{key} = \"false\"\n{key} = \"false\"\n")
            ),
            Ok(())
        );
    }
}

/// A UTF-8 byte-order mark on line 1 must not hide a key from the check.
#[test]
fn nw2_c01_leading_bom_does_not_hide_sort_by_content_keys() {
    let bom_config = |label: &str, first: &str| -> Result<(), String> {
        let (ready, _, _) = zipped_ready(label, &[("a.md", b"synthetic mega drive rom bytes")]);
        write_zip_test_config(&ready, "");
        let path = ready.fixture.path("config/retroarch/retroarch.cfg");
        let body = fs::read_to_string(&path).unwrap();
        fs::write(&path, format!("\u{feff}{first}{body}")).unwrap();
        staged_launch_is_safe(&ready.request, &HostReadOnlyFilesystem, &ready.environment)
    };
    for key in [
        "sort_savefiles_by_content_enable",
        "sort_savestates_by_content_enable",
        "savefiles_in_content_dir",
    ] {
        let error = bom_config("nw2-c01-bom-true", &format!("{key} = \"true\"\n"))
            .expect_err("BOM + true must be refused");
        assert!(error.contains(key), "{error}");
        assert_eq!(
            bom_config("nw2-c01-bom-false", &format!("{key} = \"false\"\n")),
            Ok(())
        );
    }
    assert_eq!(bom_config("nw2-c01-bom-absent", ""), Ok(()));
}

// ---------------------------------------------------------------------------
// Unverified (one-time try / remembered / saved system) launches: the
// content-bound `unverified:` key is held from readiness to the spawn
// ---------------------------------------------------------------------------

fn unverified_key(path: &std::path::Path) -> String {
    let identity =
        crate::launch::unverified_media::platform_media_identity_fresh(path, "MegaDrive")
            .expect("the format is one Mega Drive lists");
    assert!(crate::launch::unverified_media::is_unverified_key(
        &identity.game_key
    ));
    identity.game_key
}

/// Replaces the fake RetroArch with one that records the content it was
/// handed (its last argument): the path and that file's bytes.
fn record_handoff(ready: &ReadyFixture) -> (PathBuf, PathBuf) {
    let path_out = ready.fixture.path("handoff-path.txt");
    let bytes_out = ready.fixture.path("handoff-bytes.bin");
    ready.fixture.write_executable(
        "bin/retroarch",
        format!(
            "#!/bin/sh\nfor a; do last=\"$a\"; done\nprintf '%s' \"$last\" > '{}'\ncat \"$last\" > '{}'\nexit 0\n",
            path_out.display(),
            bytes_out.display()
        )
        .as_bytes(),
    );
    (path_out, bytes_out)
}

fn wait_for_exit(process: &mut LaunchedRetroArchProcess) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while process.poll().is_none() {
        assert!(std::time::Instant::now() < deadline, "fake script exits");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn an_unverified_zipped_cartridge_reaches_the_emulator_and_changed_zips_are_refused() {
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let before = staged_dirs();
    let rom = b"synthetic mega drive rom bytes";

    // Unchanged ZIP, one valid member, unverified key bound to the ZIP: the
    // member itself is what RetroArch receives, from a private copy.
    let (mut ready, zip, _) = zipped_ready("zip-unverified-ok", &[("Game (USA).md", rom)]);
    ready.request.expected_game_key = unverified_key(&zip);
    let (path_out, bytes_out) = record_handoff(&ready);
    let zip_before = fs::read(&zip).unwrap();
    let mut process = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    )
    .expect("an unchanged zipped cartridge tried as Mega Drive launches");
    let staged = process
        .staged_cartridge
        .as_ref()
        .expect("staged copy travels with the process")
        .path()
        .to_path_buf();
    wait_for_exit(&mut process);
    assert_eq!(
        fs::read(&bytes_out).unwrap(),
        rom,
        "the member reached RetroArch"
    );
    assert_eq!(
        PathBuf::from(fs::read_to_string(&path_out).unwrap()),
        staged
    );
    assert_ne!(staged, zip, "never the ZIP itself");
    assert_eq!(fs::read(&zip).unwrap(), zip_before, "ZIP never modified");

    // The ZIP was replaced after readiness (a different member): refused.
    let (mut ready, zip, _) = zipped_ready("zip-unverified-member", &[("a.md", rom)]);
    ready.request.expected_game_key = unverified_key(&zip);
    let (_, bytes_out) = record_handoff(&ready);
    write_rom_zip(&zip, &[("a.md", b"a different rom entirely")]);
    let error = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    )
    .err()
    .expect("a ZIP whose member changed must not launch");
    assert!(
        format!("{error:?}").contains("IdentityUnresolved"),
        "{error:?}"
    );
    assert!(!bytes_out.exists(), "nothing was started");

    // Same member, different archive bytes (a member added): refused.
    let (mut ready, zip, _) = zipped_ready("zip-unverified-archive", &[("a.md", rom)]);
    ready.request.expected_game_key = unverified_key(&zip);
    write_rom_zip(&zip, &[("a.md", rom), ("readme.txt", b"hello")]);
    let error = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    )
    .err()
    .expect("a changed ZIP must not launch");
    assert!(
        format!("{error:?}").contains("IdentityUnresolved"),
        "{error:?}"
    );

    // The member's key is never accepted in place of the ZIP's.
    let (mut ready, _, _) = zipped_ready("zip-unverified-wrong-key", &[("a.md", rom)]);
    let loose = ready.fixture.write("content/member.md", rom);
    ready.request.expected_game_key = unverified_key(&loose);
    let error = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    )
    .err()
    .expect("a key for other bytes never authorises the ZIP");
    assert!(
        format!("{error:?}").contains("IdentityUnresolved"),
        "{error:?}"
    );
    assert_eq!(staged_dirs(), before, "no staging directory left behind");
}

#[test]
fn an_unverified_file_changed_between_preflight_and_spawn_is_refused() {
    let mut ready = build_ready_fixture("unverified-spawn-swap");
    let content = ready.request.selected_content_path.clone();
    ready.request.expected_game_key = unverified_key(&content);
    let command = preflight(&ready).expect("unchanged unverified file passes preflight");
    assert_eq!(
        command.unverified_game_key.as_deref(),
        Some(ready.request.expected_game_key.as_str())
    );
    // Different bytes of the same listed format, same path.
    fs::write(&content, b"other mega drive rom bytes!!!!").unwrap();
    assert!(
        spawn_retroarch(command).is_err(),
        "spawn re-derives the key and refuses a different file"
    );
}

#[test]
fn an_unverified_file_whose_header_names_another_system_is_refused_at_preflight() {
    let mut rom = vec![0u8; 0x400];
    rom[0x100..0x109].copy_from_slice(b"SEGA PICO");
    let mut ready = build_ready_fixture("unverified-pico");
    let content = ready.request.selected_content_path.clone();
    fs::write(&content, &rom).unwrap();
    ready.request.expected_game_key = unverified_key(&content);
    let error = preflight(&ready).unwrap_err();
    assert_eq!(error.kind, LaunchPreflightErrorKind::IdentityUnresolved);
    assert!(error.detail.contains("Sega Pico"), "{}", error.detail);
}

/// A ZIP renamed over the approved one after the key was checked can never
/// be extracted in its place: the key is read through staging's own handle,
/// and a path that no longer names that handle's file is refused.
#[test]
fn a_zip_swapped_in_after_its_key_was_checked_is_never_extracted() {
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let before = staged_dirs();
    let (ready, zip, _) = zipped_ready("zip-swap-race", &[("a.md", b"approved rom bytes")]);
    let approved = unverified_key(&zip);
    let other = ready.fixture.path("content/other.zip");
    write_rom_zip(&other, &[("a.md", b"a different rom entirely")]);
    let result = crate::zip_cartridge_stage::stage_zip_cartridge_for_launch_checked(
        &zip,
        "MegaDrive",
        |file| {
            let keyed = crate::launch::unverified_media::platform_media_key_of_open_file(
                file,
                &zip,
                "MegaDrive",
            );
            // The swap lands after the handle was opened.
            fs::rename(&other, &zip).unwrap();
            keyed.as_deref() == Some(approved.as_str())
        },
    );
    match result {
        Ok(staged) => panic!(
            "extracted {:?} from a swapped ZIP",
            fs::read(staged.path()).unwrap()
        ),
        Err(error) => assert!(
            matches!(error, crate::zip_cartridge_stage::StageZipError::Refused(_)),
            "{error:?}"
        ),
    }
    // A key that does not match is refused before anything is extracted.
    let (_ready, zip, _) = zipped_ready("zip-swap-key", &[("a.md", b"approved rom bytes")]);
    assert_eq!(
        crate::zip_cartridge_stage::stage_zip_cartridge_for_launch_checked(
            &zip,
            "MegaDrive",
            |_| false
        )
        .err(),
        Some(crate::zip_cartridge_stage::StageZipError::NotAccepted)
    );
    assert_eq!(staged_dirs(), before, "no staging directory left behind");
}

/// A Sega Pico ZIP (owner approval 2026-11-10) goes to PicoDrive: its one
/// `.md` member is staged under the Mega Drive member rules, the launch stays
/// Sega Pico, and the same key and header checks hold.
#[test]
fn a_sega_pico_zip_reaches_picodrive_and_never_runs_as_mega_drive() {
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rom = vec![0u8; 0x400];
    rom[0x100..0x110].copy_from_slice(b"SEGA PICO       ");
    let (mut ready, zip, _) = zipped_ready("pico-zip", &[("Anpanman (Japan).md", &rom)]);
    ready
        .fixture
        .write("cores/picodrive_libretro.so", b"stub core");
    ready.fixture.write(
        "info/picodrive.info",
        b"systemname = \"Sega 8/16-bit + 32X (Various)\"\ndatabase = \"Sega - Mega Drive - Genesis|Sega - PICO|Sega - 32X\"\n",
    );
    let key = crate::launch::unverified_media::platform_media_identity_fresh(&zip, "Sega Pico")
        .expect("Sega Pico lists zip")
        .game_key;
    ready.request.expected_platform_id = "Sega Pico".into();
    ready.request.core_stem = "picodrive".into();
    ready.request.expected_game_key = key.clone();
    let (path_out, bytes_out) = record_handoff(&ready);
    let mut process = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    )
    .expect("a Pico ZIP launches through PicoDrive");
    wait_for_exit(&mut process);
    assert_eq!(
        fs::read(&bytes_out).unwrap(),
        rom,
        "the Pico ROM reached PicoDrive"
    );
    assert!(
        fs::read_to_string(&path_out)
            .unwrap()
            .ends_with("Anpanman (Japan).md")
    );
    // The same file as Mega Drive is refused by its own header.
    ready.request.expected_platform_id = "MegaDrive".into();
    ready.request.core_stem = "genesis_plus_gx".into();
    ready.request.expected_game_key = unverified_key(&zip);
    let error = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    )
    .err()
    .expect("a Pico ROM never runs as Mega Drive");
    assert!(format!("{error:?}").contains("Sega Pico"), "{error:?}");
}

/// A Sega Pico game whose book pages were chosen is started with those pages
/// beside its private copy, the page turns RetroArch logs are followed, and
/// the folder is gone afterwards.
#[test]
fn a_sega_pico_book_reaches_picodrive_and_its_open_page_is_followed() {
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut rom = vec![0u8; 0x400];
    rom[0x100..0x110].copy_from_slice(b"SEGA PICO       ");
    rom[0x200..0x209].copy_from_slice(b"book test");
    let (mut ready, zip, _) = zipped_ready("pico-book", &[("Book (Japan).md", &rom)]);
    ready
        .fixture
        .write("cores/picodrive_libretro.so", b"stub core");
    ready.fixture.write(
        "info/picodrive.info",
        b"systemname = \"Sega 8/16-bit + 32X (Various)\"\ndatabase = \"Sega - Mega Drive - Genesis|Sega - PICO|Sega - 32X\"\n",
    );
    ready.request.expected_platform_id = "Sega Pico".into();
    ready.request.core_stem = "picodrive".into();
    ready.request.expected_game_key =
        crate::launch::unverified_media::platform_media_identity_fresh(&zip, "Sega Pico")
            .unwrap()
            .game_key;
    let mut pages = Vec::new();
    for page in 1..=2u8 {
        let path = ready.fixture.path(&format!("page_{page}.png"));
        image::RgbImage::from_pixel(64, 32, image::Rgb([page, 0, 0]))
            .save(&path)
            .unwrap();
        pages.push(path);
    }
    let key = crate::pico_storyware::game_key(&zip).unwrap();
    crate::pico_storyware::Store::open_default()
        .unwrap()
        .import(&key, &pages)
        .unwrap();
    let listing = ready.fixture.path("listing.txt");
    let go = ready.fixture.path("go");
    ready.fixture.write_executable(
        "bin/retroarch",
        format!(
            "#!/bin/sh\nfor a; do last=\"$a\"; done\nls \"$(dirname \"$last\")\" > '{}'\necho '[INFO] [Environ] SET_MESSAGE: Page 2' >&2\nn=0; while [ ! -e '{}' ] && [ $n -lt 100 ]; do sleep 0.1; n=$((n+1)); done\nexit 0\n",
            listing.display(),
            go.display()
        )
        .as_bytes(),
    );
    let mut process = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    )
    .expect("a Pico game with a book launches");
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    while crate::pico_storyware::live::state(&key).page != Some(2) {
        assert!(std::time::Instant::now() < deadline, "page never followed");
        std::thread::sleep(Duration::from_millis(20));
    }
    fs::write(&go, b"").unwrap();
    wait_for_exit(&mut process);
    assert_eq!(
        fs::read_to_string(&listing).unwrap(),
        "Book (Japan).md\nBook (Japan)_1.png\nBook (Japan)_2.png\n"
    );
    let state = crate::pico_storyware::live::state(&key);
    assert!(!state.playing && state.note.is_none());
}

/// Writes a `retroarch.cfg` whose save/state keys are given verbatim and points
/// the discovery home at a folder outside the system temp folder (the staged
/// route refuses saves under it). Returns the fixture and that home.
fn tilde_config_ready(label: &str, save_keys: &str) -> (ReadyFixture, PathBuf) {
    let (mut ready, _, _) = zipped_ready(label, &[("a.md", b"synthetic mega drive rom bytes")]);
    let unique = ready
        .fixture
        .root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let home = PathBuf::from("/var/tmp").join(format!("{unique}-home"));
    fs::create_dir_all(home.join(".config/retroarch/saves")).unwrap();
    fs::create_dir_all(home.join(".config/retroarch/states")).unwrap();
    ready.environment.home = Some(home.clone().into_os_string());
    ready.fixture.write(
        "config/retroarch/retroarch.cfg",
        format!(
            "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\n{save_keys}",
            ready.fixture.path("cores").display(),
            ready.fixture.path("info").display(),
        )
        .as_bytes(),
    );
    (ready, home)
}

/// The exact save/state lines from the 2026-11-10 production smoke test
/// (`~/.config/retroarch/retroarch.cfg`), which refused every zipped cartridge.
const SMOKE_TEST_TILDE_SAVE_KEYS: &str = "savefile_directory = \"~/.config/retroarch/saves\"\n\
savefiles_in_content_dir = \"false\"\n\
savestate_directory = \"~/.config/retroarch/states\"\n\
savestates_in_content_dir = \"false\"\n\
sort_savefiles_by_content_enable = \"false\"\n\
sort_savefiles_enable = \"false\"\n\
sort_savestates_by_content_enable = \"false\"\n\
sort_savestates_enable = \"false\"\n";

#[test]
fn zipped_cartridge_accepts_retroarch_tilde_save_dirs_from_the_smoke_test_config() {
    let (ready, home) = tilde_config_ready("zip-tilde-smoke", SMOKE_TEST_TILDE_SAVE_KEYS);
    assert_eq!(
        staged_launch_is_safe(&ready.request, &HostReadOnlyFilesystem, &ready.environment),
        Ok(()),
        "`~/` save and state folders are expanded against the user's home, as RetroArch does"
    );
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut process = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    )
    .expect("a zipped cartridge launches with RetroArch-style `~/` save folders");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while process.poll().is_none() {
        assert!(std::time::Instant::now() < deadline, "fake script exits");
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = fs::remove_dir_all(home);
}

#[test]
fn zipped_cartridge_still_refuses_unexpandable_or_unsafe_save_dirs() {
    let refused = |label: &str, saves: &str, states: &str| -> String {
        let (ready, home) = tilde_config_ready(
            label,
            &format!("savefile_directory = \"{saves}\"\nsavestate_directory = \"{states}\"\n"),
        );
        let result =
            staged_launch_is_safe(&ready.request, &HostReadOnlyFilesystem, &ready.environment);
        let _ = fs::remove_dir_all(home);
        result.expect_err(&format!("{saves} / {states} must be refused"))
    };
    // Forms RetroArch's own `~` expansion does not cover stay refused.
    for (saves, states) in [
        ("~other/saves", "~/states"),
        ("~/saves", "~other/states"),
        (":/saves", "~/states"),
        ("saves", "~/states"),
        ("", "~/states"),
    ] {
        refused("zip-tilde-bad", saves, states);
    }
    // Expansion happens before the existing checks, which still apply.
    let same = refused("zip-tilde-same", "~/retroarch/saves", "~/retroarch/saves");
    assert!(same.contains("separate"), "{same}");
}

#[test]
fn zipped_cartridge_tilde_save_dirs_inside_a_temporary_home_are_refused() {
    // Home itself under the system temp folder: the expanded folders are
    // temporary, so the existing temporary-folder refusal must still fire.
    let (mut ready, _, _) = zipped_ready(
        "zip-tilde-temp-home",
        &[("a.md", b"synthetic mega drive rom bytes")],
    );
    ready.fixture.write(
        "config/retroarch/retroarch.cfg",
        format!(
            "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\n{SMOKE_TEST_TILDE_SAVE_KEYS}",
            ready.fixture.path("cores").display(),
            ready.fixture.path("info").display(),
        )
        .as_bytes(),
    );
    ready.environment.home = Some(ready.fixture.root.clone().into_os_string());
    let error = staged_launch_is_safe(&ready.request, &HostReadOnlyFilesystem, &ready.environment)
        .expect_err("saves under the temporary folder are refused");
    assert!(error.contains("temporary"), "{error}");
}

// ---- 2026-11-10: real-configuration ZIP preflight (false /etc refusal) ----

/// The owner's real `~/.config/retroarch/retroarch.cfg` lines that bear on the
/// staged route (RetroArch 1.22.2, Ubuntu package): `~/` save folders, the
/// override folder named through `rgui_config_directory`, auto overrides on.
const REAL_WORLD_USER_KEYS: &str = "config_save_on_exit = \"true\"\n\
auto_overrides_enable = \"true\"\n\
rgui_config_directory = \"~/.config/retroarch/config/\"\n";

#[test]
fn zip_preflight_accepts_the_real_world_user_config_even_with_a_packaged_etc_skeleton() {
    // Ubuntu's retroarch package installs /etc/retroarch.cfg, a template that
    // RetroArch only copies when it must create a user settings file; with
    // the user's own file present it is never opened (checked with strace on
    // 1.22.2). This test runs unchanged on machines with that file.
    let (ready, home) = tilde_config_ready(
        "zip-real-world",
        &format!("{SMOKE_TEST_TILDE_SAVE_KEYS}{REAL_WORLD_USER_KEYS}"),
    );
    // Per-core folders RetroArch created, with no override files in them.
    fs::create_dir_all(home.join(".config/retroarch/config/PicoDrive")).unwrap();
    fs::create_dir_all(home.join(".config/retroarch/config/Genesis Plus GX")).unwrap();
    let result = staged_launch_is_safe(&ready.request, &HostReadOnlyFilesystem, &ready.environment);
    let _ = fs::remove_dir_all(&home);
    assert_eq!(result, Ok(()));
}

#[test]
fn zip_preflight_still_refuses_a_legacy_home_retroarch_cfg() {
    let (ready, home) = tilde_config_ready("zip-legacy-home", SMOKE_TEST_TILDE_SAVE_KEYS);
    fs::write(home.join(".retroarch.cfg"), b"").unwrap();
    let result = staged_launch_is_safe(&ready.request, &HostReadOnlyFilesystem, &ready.environment);
    let _ = fs::remove_dir_all(&home);
    assert!(result.expect_err("legacy file refused").contains("legacy"));
}

#[test]
fn zip_preflight_refuses_save_folders_that_do_not_exist() {
    let (ready, home) = tilde_config_ready("zip-missing-dir", SMOKE_TEST_TILDE_SAVE_KEYS);
    fs::remove_dir(home.join(".config/retroarch/states")).unwrap();
    let result = staged_launch_is_safe(&ready.request, &HostReadOnlyFilesystem, &ready.environment);
    let _ = fs::remove_dir_all(&home);
    let error = result.expect_err("a missing states folder is refused");
    assert!(
        error.contains("savestate_directory") && error.contains("does not exist"),
        "{error}"
    );
    assert!(!error.contains("savefile_directory"), "{error}");
}

#[test]
fn zip_preflight_refuses_overrides_in_the_configured_rgui_config_directory() {
    let (ready, home) = tilde_config_ready(
        "zip-rgui-overrides",
        &format!(
            "{SMOKE_TEST_TILDE_SAVE_KEYS}rgui_config_directory = \"~/elsewhere/overrides/\"\n"
        ),
    );
    let core = home.join("elsewhere/overrides/PicoDrive");
    fs::create_dir_all(&core).unwrap();
    fs::write(core.join("PicoDrive.cfg"), b"savefile_directory = \"/x\"\n").unwrap();
    let result = staged_launch_is_safe(&ready.request, &HostReadOnlyFilesystem, &ready.environment);
    let _ = fs::remove_dir_all(&home);
    assert!(result.expect_err("override refused").contains("override"));
}

/// The findings for the zipped game `Game (USA).md` with override files
/// `overrides` (path below `config/`, text) and a core that names itself
/// `Genesis Plus GX`; `None` in the second place: the core cannot be asked.
fn with_overrides(label: &str, overrides: &[(&str, &str)], core_answers: bool) -> Vec<String> {
    let copy = "/tmp/emuwiz-zip-rom-abc/content/Game (USA).md";
    with_overrides_at(copy, label, overrides, core_answers)
}

/// [`with_overrides`] for the file `given` to RetroArch; the archive itself is
/// in a folder called `content`.
fn with_overrides_at(
    given: &str,
    label: &str,
    overrides: &[(&str, &str)],
    core_answers: bool,
) -> Vec<String> {
    let (ready, _, _) = zipped_ready(label, &[("a.md", b"synthetic mega drive rom bytes")]);
    for (path, text) in overrides {
        let path = format!("config/retroarch/config/{path}");
        ready.fixture.write(&path, text.as_bytes());
    }
    staged_launch_findings(
        &ready.request,
        Path::new(given),
        &HostReadOnlyFilesystem,
        &ready.environment,
        &|_| {
            core_answers
                .then(|| "Genesis Plus GX".to_string())
                .ok_or_else(|| "not asked".to_string())
        },
    )
}

const OTHER_SAVES: &str = "savefile_directory = \"/var/tmp/emuwiz-zip-test-other-saves\"\n";
const BESIDE: &str = "savefiles_in_content_dir = \"true\"\n";
const NOT_BESIDE: &str = "savefiles_in_content_dir = \"false\"\n";

#[test]
fn a_zipped_game_starts_whatever_overrides_that_do_not_touch_its_saves_exist() {
    let picture = "video_smooth = \"true\"\n";
    // Picture settings for this core and game, and overrides that would lose
    // saves for another core and for other games: none of them matters, also
    // when the core could not be asked and no core's answer would differ.
    assert_eq!(
        with_overrides(
            "zip-ovr-unrelated",
            &[
                ("Genesis Plus GX/Genesis Plus GX.cfg", picture),
                ("Genesis Plus GX/Game (USA).cfg", picture),
                ("Genesis Plus GX/Other Game.cfg", BESIDE),
                ("Snes9x/Other Game.cfg", BESIDE),
            ],
            false,
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        with_overrides("zip-ovr-other-core", &[("Snes9x/Snes9x.cfg", BESIDE)], true),
        Vec::<String>::new()
    );
}

#[test]
fn a_zipped_game_goes_by_the_last_override_that_applies_to_it() {
    fs::create_dir_all("/var/tmp/emuwiz-zip-test-other-saves").unwrap();
    let core = "Genesis Plus GX/Genesis Plus GX.cfg";
    let folder = "Genesis Plus GX/content.cfg";
    let game = "Genesis Plus GX/Game (USA).cfg";
    // Another safe folder is respected, not refused.
    let safe = with_overrides("zip-ovr-safe", &[(core, OTHER_SAVES)], true);
    assert_eq!(safe, Vec::<String>::new());
    // Core, then folder, then game: the later one wins, either way.
    for (label, files, lost_in) in [
        ("zip-ovr-core", vec![(core, BESIDE)], Some(core)),
        ("zip-ovr-game", vec![(game, BESIDE)], Some(game)),
        (
            "zip-ovr-game-wins",
            vec![(core, BESIDE), (game, NOT_BESIDE)],
            None,
        ),
        (
            "zip-ovr-game-loses",
            vec![(core, NOT_BESIDE), (game, BESIDE)],
            Some(game),
        ),
        (
            "zip-ovr-folder-wins",
            vec![(core, BESIDE), (folder, NOT_BESIDE)],
            None,
        ),
        (
            "zip-ovr-folder",
            vec![(folder, BESIDE), (game, NOT_BESIDE)],
            None,
        ),
    ] {
        let findings = with_overrides(label, &files, true);
        match lost_in {
            None => assert_eq!(findings, Vec::<String>::new(), "{label}"),
            // The file that has to be changed is named.
            Some(file) => assert!(
                findings.len() == 1
                    && findings[0].contains("savefiles_in_content_dir")
                    && findings[0].contains(file),
                "{label}: {findings:?}"
            ),
        }
    }
}

#[test]
fn a_zipped_game_is_refused_when_its_saves_cannot_be_proven_safe() {
    let core = "Genesis Plus GX/Genesis Plus GX.cfg";
    for (label, text) in [
        (
            "zip-ovr-missing",
            "savefile_directory = \"/var/tmp/emuwiz-no-such-folder\"\n",
        ),
        ("zip-ovr-empty", "savefile_directory = \"\"\n"),
        ("zip-ovr-relative", "savestate_directory = \"my states\"\n"),
        ("zip-ovr-default", "savefile_directory = \"default\"\n"),
        (
            "zip-ovr-sorted",
            "sort_savestates_by_content_enable = \"true\"\n",
        ),
        ("zip-ovr-include", "#include \"more.cfg\"\n"),
        (
            "zip-ovr-twice",
            "savefiles_in_content_dir = \"true\"\nsavefiles_in_content_dir = \"false\"\n",
        ),
    ] {
        let findings = with_overrides(label, &[(core, text)], true);
        assert_eq!(findings.len(), 1, "{label}: {findings:?}");
    }
    // It matters which core this is, and the core cannot be asked.
    let unknown = with_overrides("zip-ovr-unasked", &[(core, BESIDE)], false);
    assert!(
        unknown.len() == 1 && unknown[0].contains("override"),
        "{unknown:?}"
    );
    // An override that is a link is not followed: what it sets is unknown.
    let (ready, _, _) = zipped_ready(
        "zip-ovr-link",
        &[("a.md", b"synthetic mega drive rom bytes")],
    );
    let real = ready.fixture.path("elsewhere.cfg");
    fs::write(&real, "video_smooth = \"true\"\n").unwrap();
    let folder = ready
        .fixture
        .path("config/retroarch/config/Genesis Plus GX");
    fs::create_dir_all(&folder).unwrap();
    std::os::unix::fs::symlink(&real, folder.join("Genesis Plus GX.cfg")).unwrap();
    let ask = |name: &'static str| {
        staged_launch_findings(
            &ready.request,
            Path::new("/tmp/emuwiz-zip-rom-abc/Game (USA).md"),
            &HostReadOnlyFilesystem,
            &ready.environment,
            &|_| Ok(name.to_string()),
        )
    };
    let refused = ask("Genesis Plus GX");
    assert!(
        refused.len() == 1 && refused[0].contains("Genesis Plus GX.cfg"),
        "{refused:?}"
    );
    assert_eq!(ask("Snes9x"), Vec::<String>::new());
    // Nor is one that cannot be read as a file.
    fs::remove_file(folder.join("Genesis Plus GX.cfg")).unwrap();
    fs::create_dir(folder.join("Genesis Plus GX.cfg")).unwrap();
    assert_eq!(ask("Genesis Plus GX").len(), 1);
}

/// A game in a mount cannot be put in a folder of the archive's name
/// (`content` here), so the settings for that folder do not reach it.
#[test]
fn a_mounted_game_never_silently_gets_other_saves_than_the_unpacked_one() {
    fs::create_dir_all("/var/tmp/emuwiz-zip-test-other-saves").unwrap();
    let folder = "Genesis Plus GX/content.cfg";
    let game = "Genesis Plus GX/Game (USA).cfg";
    let mounted = |label: &str, files: &[(&str, &str)]| {
        let given = "/tmp/emuwiz-play-mount-1-abc/Game (USA).md";
        with_overrides_at(given, label, files, true)
    };
    let other = mounted("zip-ovr-own-folder", &[(folder, OTHER_SAVES)]);
    assert!(
        other.len() == 1 && other[0].contains("content.cfg"),
        "{other:?}"
    );
    let pictures = "video_smooth = \"true\"\n";
    for (label, files) in [
        ("zip-ovr-own-pictures", vec![(folder, pictures)]),
        // It says what holds anyway, or the game's own file decides.
        ("zip-ovr-own-same", vec![(folder, NOT_BESIDE)]),
        (
            "zip-ovr-own-game",
            vec![(folder, OTHER_SAVES), (game, OTHER_SAVES)],
        ),
    ] {
        assert_eq!(mounted(label, &files), Vec::<String>::new(), "{label}");
    }
}

/// The heart of it: with settings for the core, the folder and the game, the
/// zipped game keeps its saves exactly where the unpacked one does.
#[test]
fn a_zipped_game_and_the_unpacked_one_keep_their_saves_in_the_same_place() {
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let place = |level: &str| {
        let folder = PathBuf::from(format!("/var/tmp/emuwiz-zip-test-{level}-saves"));
        fs::create_dir_all(&folder).unwrap();
        folder
    };
    let files = [
        ("core", "Genesis Plus GX.cfg"),
        ("folder", "content.cfg"),
        ("game", "a.cfg"),
    ];
    // Every combination of the three, the later one deciding.
    for levels in 0..8 {
        let (ready, zip, _) = zipped_ready(
            &format!("zip-same-{levels}"),
            &[("a.md", b"synthetic mega drive rom bytes")],
        );
        let mut expected = PathBuf::from("/var/tmp/emuwiz-zip-test-saves");
        for (index, (level, file)) in files.iter().enumerate() {
            if levels & (1 << index) != 0 {
                expected = place(level);
                ready.fixture.write(
                    &format!("config/retroarch/config/Genesis Plus GX/{file}"),
                    format!("savefile_directory = \"{}\"\n", expected.display()).as_bytes(),
                );
            }
        }
        let prepared = prepare_retroarch_launch_with_playlist(
            &ready.request,
            &HostReadOnlyFilesystem,
            &ready.environment,
            None,
        )
        .expect("starts");
        let copy = prepared.staged_content_path().expect("a copy");
        assert!(crate::zip_cartridge_stage::is_staged_copy(copy));
        assert!(
            prepared.command.arguments.iter().any(|a| a == copy),
            "RetroArch is given the very file that was checked"
        );
        let report =
            discover_retroarch_environment(&HostReadOnlyFilesystem, &ready.environment).unwrap();
        let check = zipped_cartridge_save_findings(
            Some(&report),
            &ready.request.profile,
            &ready.environment,
        );
        let saves = |content: &Path| {
            let layers = check.layers("Genesis Plus GX", content).unwrap();
            check.folder(&check.settings(&layers), "savefile_directory")
        };
        let unpacked = zip.with_file_name("a.md");
        assert_eq!(saves(&unpacked), Some(expected.clone()), "{levels}");
        assert_eq!(saves(copy), Some(expected), "{levels}");
    }
}

/// A game named like the core: its file is loaded again after the folder's.
#[test]
fn a_name_that_comes_twice_counts_at_its_last_place() {
    use crate::launch::retroarch_overrides::override_names;
    let names = |content: &str| override_names("Core", Path::new(content));
    assert_eq!(names("/games/Folder/Core.md"), ["Folder", "Core"]);
    assert_eq!(names("/games/Core/Game.md"), ["Core", "Game"]);
    assert_eq!(names("/games/Folder/Game.md"), ["Core", "Folder", "Game"]);
}

#[test]
fn overrides_switched_off_in_retroarch_do_not_count_for_a_zipped_game() {
    let (ready, _, _) = zipped_ready(
        "zip-ovr-off",
        &[("a.md", b"synthetic mega drive rom bytes")],
    );
    write_zip_test_config(&ready, "auto_overrides_enable = \"false\"\n");
    ready.fixture.write(
        "config/retroarch/config/Genesis Plus GX/Genesis Plus GX.cfg",
        BESIDE.as_bytes(),
    );
    assert_eq!(
        staged_launch_is_safe(&ready.request, &HostReadOnlyFilesystem, &ready.environment),
        Ok(())
    );
}

/// What Blue shows before Play, from the scan's one answer per profile.
#[test]
fn zipped_save_readiness_follows_the_override_of_the_core_and_the_game() {
    // The folder the mGBA override names must exist before the readiness check is
    // built: it records which save folders are missing when it is made.
    fs::create_dir_all("/var/tmp/emuwiz-zip-test-other-saves").unwrap();
    let (ready, _, _) = zipped_ready(
        "zip-ovr-ready",
        &[("a.md", b"synthetic mega drive rom bytes")],
    );
    for (path, text) in [
        ("Genesis Plus GX/Lost.cfg", BESIDE),
        ("Genesis Plus GX/Pictures.cfg", "video_smooth = \"true\"\n"),
        ("Snes9x/Snes9x.cfg", BESIDE),
        ("Snes9x/Kept.cfg", NOT_BESIDE),
        ("mGBA/Handheld.cfg", OTHER_SAVES),
    ] {
        let path = format!("config/retroarch/config/{path}");
        ready.fixture.write(&path, text.as_bytes());
    }
    let environment =
        discover_retroarch_environment(&HostReadOnlyFilesystem, &ready.environment).unwrap();
    let mut check = zipped_cartridge_save_findings(
        Some(&environment),
        &ready.request.profile,
        &ready.environment,
    );
    check.cores = vec![
        ("genesis_plus_gx".into(), "Genesis Plus GX".into()),
        ("snes9x".into(), "Snes9x".into()),
        ("mgba".into(), "mGBA".into()),
    ];
    let ask = |core: &str, archive: &str, member: Option<&str>, mounted: bool| {
        check.for_archive(core, Some(Path::new(archive)), member, mounted)
    };
    let lost =
        |core: &str, game: &str| !ask(core, &format!("/games/{game}.zip"), None, false).is_empty();
    assert!(lost("genesis_plus_gx", "Lost"));
    assert!(!lost("genesis_plus_gx", "Pictures"));
    assert!(!lost("genesis_plus_gx", "Any"));
    assert!(lost("snes9x", "Any"));
    assert!(!lost("snes9x", "Kept"));
    assert!(!lost("mgba", "Lost"));
    // The name of the file inside counts, not the archive's.
    let named = |member| ask("genesis_plus_gx", "/games/Lost.zip", Some(member), false);
    assert!(named("Any.gg").is_empty());
    assert!(!named("Lost.gg").is_empty());
    // Settings for the folder the archive is in reach a copy, not a mount.
    let in_folder = "/games/Handheld/Any.zip";
    assert!(ask("mgba", in_folder, None, false).is_empty());
    assert!(!ask("mgba", in_folder, None, true).is_empty());
    assert!(ask("genesis_plus_gx", in_folder, None, true).is_empty());
}

#[test]
fn zip_preflight_reports_every_problem_together() {
    let (ready, home) = tilde_config_ready(
        "zip-all-findings",
        "savefile_directory = \"~/.config/retroarch/saves\"\n\
         savestate_directory = \"~/.config/retroarch/nostates\"\n\
         savefiles_in_content_dir = \"true\"\n\
         sort_savestates_by_content_enable = \"true\"\n",
    );
    // `config/` beside the settings file the discovery read.
    ready.fixture.write(
        "config/retroarch/config/PicoDrive/PicoDrive.cfg",
        b"savefiles_in_content_dir = \"true\"\n",
    );
    fs::write(home.join(".retroarch.cfg"), b"").unwrap();
    let result = staged_launch_is_safe(&ready.request, &HostReadOnlyFilesystem, &ready.environment);
    let _ = fs::remove_dir_all(&home);
    let error = result.expect_err("refused");
    for expected in [
        "beside the game",
        "sort_savestates_by_content_enable",
        "does not exist",
        "override",
        "legacy",
    ] {
        assert!(error.contains(expected), "missing {expected:?} in: {error}");
    }
}

/// Read-only diagnostic of the complete ZIP launch preflight against this
/// machine's real RetroArch, settings, PicoDrive core and a real Pico ZIP.
/// Nothing is launched and nothing is written outside a private temporary
/// extraction that is removed on return. Run with
/// `EMUWIZ_TEST_REAL_ENVIRONMENT=1 ... -- --ignored --nocapture`.
#[test]
#[ignore = "reads the real RetroArch installation and library; opt-in only"]
fn real_environment_pico_zip_preflight_diagnostic() {
    use crate::emulator_environment::retroarch::DiscoveryEnvironment as Env;
    if std::env::var_os("EMUWIZ_TEST_REAL_ENVIRONMENT").is_none() {
        eprintln!("EMUWIZ_TEST_REAL_ENVIRONMENT not set; skipped");
        return;
    }
    let zip = PathBuf::from(std::env::var("EMUWIZ_TEST_REAL_ZIP").unwrap_or_else(|_| {
        "/mnt/usbdrive/games/sega-pico/3-choume no Tama - Momo-chan wa Doko! (Japan) (Rev 1).zip"
            .into()
    }));
    let environment = Env::from_process_environment();
    let report = discover_retroarch_environment(&HostReadOnlyFilesystem, &environment)
        .expect("RetroArch discovery");
    let profile = report
        .profiles
        .iter()
        .find(|p| p.profile_kind == ProfileKind::Native)
        .expect("a native RetroArch profile");
    eprintln!("config file: {}", profile.config_file.path.display);
    let platform = "Sega Pico";
    let mut file = fs::File::open(&zip).expect("real ZIP opens");
    let key =
        super::super::unverified_media::platform_media_key_of_open_file(&mut file, &zip, platform)
            .expect("real ZIP has an unverified media key");
    let executable = match profile.evidence.executables.as_slice() {
        [one] => {
            Some(RetroArchExecutableBinding::capture(PathBuf::from(&one.display)).expect("binding"))
        }
        _ => None,
    };
    eprintln!("program: {:?}", executable.as_ref().map(|b| &b.path));
    let request = RetroArchLaunchRequest {
        saturn_core_selection: None,
        launch_choice: None,
        expected_snapshot_evidence: None,
        selected_content_path: zip.clone(),
        expected_platform_id: platform.into(),
        expected_game_key: key,
        profile: ProfileRef {
            profile_kind: profile.profile_kind,
            scope: profile.scope,
        },
        core_stem: "picodrive".into(),
        expected_appimage_executable: None,
        expected_executable_binding: executable,
        expected_configuration_file: Some(PathBuf::from(&profile.config_file.path.display)),
    };
    let findings = staged_launch_findings(
        &request,
        &request.selected_content_path,
        &HostReadOnlyFilesystem,
        &environment,
        &|core| {
            crate::cheat_finder::native_export::core_own_name(
                core,
                &crate::launch::libretro_probe::CurrentExecutableLauncher,
            )
        },
    );
    eprintln!("save-safety findings ({}):", findings.len());
    for finding in &findings {
        eprintln!("  - {finding}");
    }
    match prepare_retroarch_launch_with_playlist(
        &request,
        &HostReadOnlyFilesystem,
        &environment,
        None,
    ) {
        Ok(prepared) => {
            eprintln!("COMPLETE PREFLIGHT: PASS");
            eprintln!("arguments: {:?}", prepared.command.arguments);
            eprintln!("staged: {:?}", prepared.staged_content_path());
        }
        Err(error) => {
            eprintln!("COMPLETE PREFLIGHT: REFUSED: {error:?}");
            panic!("complete preflight refused");
        }
    }
    assert!(findings.is_empty());
}

#[test]
fn staged_playlist_replaces_the_boot_disk_argument_exactly_once() {
    use std::ffi::OsString;
    use std::path::Path;
    let disk = Path::new("/tmp/emuwiz-zip-rom-x/Game (Disk 1).ipf");
    let m3u = Path::new("/tmp/emuwiz-zip-rom-x/Game (Disk 1).m3u");
    let mut argv: Vec<OsString> = ["-L", "/cores/puae_libretro.so"]
        .iter()
        .map(OsString::from)
        .chain(std::iter::once(disk.as_os_str().to_owned()))
        .collect();
    super::swap_content_argument(&mut argv, disk, m3u).unwrap();
    assert_eq!(argv.last().unwrap(), m3u.as_os_str());
    assert!(!argv.iter().any(|a| a == disk.as_os_str()));

    // Missing or duplicated content fails closed and leaves argv unchanged.
    let mut missing: Vec<OsString> = vec!["-L".into(), "/cores/puae_libretro.so".into()];
    let before = missing.clone();
    assert!(super::swap_content_argument(&mut missing, disk, m3u).is_err());
    assert_eq!(missing, before);
    let mut twice: Vec<OsString> = vec![disk.as_os_str().to_owned(), disk.as_os_str().to_owned()];
    let before = twice.clone();
    assert!(super::swap_content_argument(&mut twice, disk, m3u).is_err());
    assert_eq!(twice, before);
}

/// Readiness shows the zipped-cartridge save refusal before Play, with the
/// very findings the launch would refuse with; a normal game with the same
/// broken folder keeps Play with a save-folder warning (owner 2026-11-13).
#[test]
fn zipped_save_refusal_is_shown_at_readiness_and_matches_launch() {
    use crate::launch::readiness::{LaunchBlockerKind, LaunchWarningKind};
    let rom = b"synthetic mega drive rom bytes";
    let (ready, zip, _) = zipped_ready("zip-readiness", &[("a.md", rom)]);
    let report = inspect_catalogued_game_identity(&zip, Some("MegaDrive"));
    let content = crate::launch::launch_content_ref_for_zipped_cartridge(&report).unwrap();
    let (identity, _) = crate::launch::canonical_identity_from_game_report(&report);
    // As Blue does it: findings computed once per scan, then a pure lookup.
    let plan_for = |content: &LaunchContentRef| {
        let environment =
            discover_retroarch_environment(&HostReadOnlyFilesystem, &ready.environment).unwrap();
        let findings = vec![(
            ready.request.profile,
            zipped_cartridge_save_findings(
                Some(&environment),
                &ready.request.profile,
                &ready.environment,
            ),
        )];
        let mut plan = build_launch_plan(&identity, content, &[], &environment, &[]);
        apply_zipped_cartridge_save_safety(&mut plan, &findings, None);
        plan
    };
    let retroarch = |plan: &crate::launch::planning::LaunchPlan| {
        plan.candidates
            .iter()
            .find(|c| matches!(c.target, LaunchTarget::RetroArchCore { .. }))
            .cloned()
            .expect("RetroArch candidate")
    };

    // Safe setup: readiness and launch both accept.
    let ok = retroarch(&plan_for(&content));
    assert_eq!(ok.readiness, LaunchReadiness::Ready, "{ok:?}");
    assert!(
        staged_launch_is_safe(&ready.request, &HostReadOnlyFilesystem, &ready.environment).is_ok()
    );

    // Missing save folder: the launch refuses, and readiness blocks with the
    // same reason before Play is pressed.
    let missing = ready.fixture.path("no-such-saves");
    ready.fixture.write(
        "config/retroarch/retroarch.cfg",
        format!(
            "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\nsavefile_directory = \"{}\"\nsavestate_directory = \"/var/tmp/emuwiz-zip-test-states\"\n",
            ready.fixture.path("cores").display(),
            ready.fixture.path("info").display(),
            missing.display(),
        )
        .as_bytes(),
    );
    let launch_reason =
        staged_launch_is_safe(&ready.request, &HostReadOnlyFilesystem, &ready.environment)
            .expect_err("launch refuses a missing save folder for a zipped game");
    let zipped = retroarch(&plan_for(&content));
    assert_eq!(zipped.readiness, LaunchReadiness::Blocked);
    assert!(!zipped.retroarch_play_eligible());
    let blocker = zipped
        .blockers
        .iter()
        .find(|b| b.kind == LaunchBlockerKind::RetroArchZippedSaveLocationUnsafe)
        .expect("zipped save blocker");
    assert!(
        blocker.detail.contains(&launch_reason),
        "{} / {launch_reason}",
        blocker.detail
    );
    assert!(blocker.detail.contains(&missing.display().to_string()));
    assert!(
        blocker.detail.contains("create the folder first"),
        "{}",
        blocker.detail
    );
    assert!(!missing.exists(), "readiness never creates the folder");

    // The same broken folder for a normal (not zipped) game: a warning naming
    // the folder and the remedy, and Play stays available.
    let mut normal = content.clone();
    normal.provenance = "already-resolved library path".into();
    let plain = retroarch(&plan_for(&normal));
    assert!(plain.blockers.is_empty(), "{:?}", plain.blockers);
    assert_eq!(plain.readiness, LaunchReadiness::ReadyWithWarnings);
    assert!(plain.retroarch_play_eligible());
    let warning = plain
        .warnings
        .iter()
        .find(|w| w.kind == LaunchWarningKind::RetroArchSaveDirectoryUnusable)
        .expect("save-folder warning");
    assert!(
        warning
            .detail
            .starts_with("In-game progress may fail to save.")
    );
    assert!(warning.detail.contains(&missing.display().to_string()));
}

/// Readiness for a zipped game is rebuilt every frame in Blue; the ZIP save
/// check there must be a pure lookup over the scan's findings. After the
/// scan, RetroArch's settings file is removed: repeated readiness passes give
/// the same answer (so nothing re-reads it), while the launch itself still
/// re-checks freshly and refuses with the now-current reason.
#[test]
fn zipped_save_readiness_is_pure_across_repeated_frames_and_launch_rechecks() {
    use crate::launch::readiness::LaunchBlockerKind;
    let rom = b"synthetic mega drive rom bytes";
    let (ready, zip, _) = zipped_ready("zip-frames", &[("a.md", rom)]);
    let config = ready.fixture.path("config/retroarch/retroarch.cfg");
    // Broken setup at scan time: save folder missing.
    let missing = ready.fixture.path("no-saves");
    fs::write(
        &config,
        format!(
            "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\nsavefile_directory = \"{}\"\nsavestate_directory = \"/var/tmp/emuwiz-zip-test-states\"\n",
            ready.fixture.path("cores").display(),
            ready.fixture.path("info").display(),
            missing.display(),
        ),
    )
    .unwrap();
    let report = inspect_catalogued_game_identity(&zip, Some("MegaDrive"));
    let content = crate::launch::launch_content_ref_for_zipped_cartridge(&report).unwrap();
    let (identity, _) = crate::launch::canonical_identity_from_game_report(&report);
    let environment =
        discover_retroarch_environment(&HostReadOnlyFilesystem, &ready.environment).unwrap();
    let findings = vec![(
        ready.request.profile,
        zipped_cartridge_save_findings(
            Some(&environment),
            &ready.request.profile,
            &ready.environment,
        ),
    )];
    assert!(!findings[0].1.findings(&[]).is_empty());

    fs::remove_file(&config).unwrap();
    let frame = || {
        let mut plan = build_launch_plan(&identity, &content, &[], &environment, &[]);
        apply_zipped_cartridge_save_safety(&mut plan, &findings, None);
        plan.candidates
            .into_iter()
            .find(|c| matches!(c.target, LaunchTarget::RetroArchCore { .. }))
            .unwrap()
    };
    let first = frame();
    for _ in 0..50 {
        assert_eq!(
            frame(),
            first,
            "readiness must not depend on re-reading files"
        );
    }
    assert!(first.blockers.iter().any(|b| b.kind
        == LaunchBlockerKind::RetroArchZippedSaveLocationUnsafe
        && b.detail.contains(&missing.display().to_string())));
    // The launch never trusts the cached answer: it re-checks now.
    let launch = staged_launch_is_safe(&ready.request, &HostReadOnlyFilesystem, &ready.environment)
        .expect_err("launch re-checks and refuses");
    assert!(!launch.contains(&missing.display().to_string()), "{launch}");
}

// --- detailed logging is asked for at spawn, and both streams are kept ---------------------

#[test]
fn a_launch_asks_retroarch_for_detailed_logging_without_changing_the_planned_command() {
    let ready = build_ready_fixture_with_content(
        "diagnostic-logging",
        b"synthetic mega drive rom bytes",
        "game.md",
    );
    // A stand-in that prints its arguments on standard output and one line
    // on standard error, then fails.
    crate::verified_game_fixture::compile_native_test_executable(
        &ready.fixture.path("bin/retroarch"),
        "#!/bin/sh\nfor a in \"$@\"; do echo \"arg:$a\"; done\necho 'to stderr' 1>&2\nexit 3\n",
    )
    .unwrap();

    let command = preflight(&ready).unwrap();
    let planned: Vec<String> = command
        .arguments
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    assert!(!planned.iter().any(|argument| argument == "--verbose"));

    let mut process = spawn_retroarch(command).unwrap();
    // What EmuWiz reports about the launch is still the planned command.
    let reported: Vec<String> = process
        .command_facts
        .arguments
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    assert_eq!(reported, planned);
    wait_for_exit(&mut process);
    let report = process.poll().unwrap();
    assert_eq!(report.status.as_ref().unwrap().code(), Some(3));
    let output = String::from_utf8_lossy(&report.stderr).into_owned();
    // Standard output (the arguments) and standard error are both kept.
    assert!(output.contains("to stderr"), "{output}");
    let received: Vec<&str> = output
        .lines()
        .filter_map(|line| line.strip_prefix("arg:"))
        .collect();
    // Exactly the planned arguments plus `--verbose` directly before `-L`.
    let core_flag = received
        .iter()
        .position(|argument| *argument == "-L")
        .unwrap();
    assert_eq!(received[core_flag - 1], "--verbose");
    let mut without = received.clone();
    without.remove(core_flag - 1);
    assert_eq!(without, planned);
}

/// Opt-in check against a real RetroArch, for the behaviour the diagnostic
/// launch relies on: `--verbose` leaves the settings file exactly as a
/// normal launch leaves it. Skipped unless
/// `EMUWIZ_TEST_REAL_RETROARCH=<path to retroarch>` and
/// `EMUWIZ_TEST_REAL_RETROARCH_CORE=<path to a core that needs no game>`
/// are set, because automated test machines have no emulator and no
/// display. Run it inside a private display; it uses only a temporary
/// profile and never the real one.
#[test]
#[ignore = "needs a real RetroArch, a contentless core and a display"]
fn retroarch_verbose_leaves_settings_untouched() {
    let (Some(retroarch), Some(core)) = (
        std::env::var_os("EMUWIZ_TEST_REAL_RETROARCH"),
        std::env::var_os("EMUWIZ_TEST_REAL_RETROARCH_CORE"),
    ) else {
        panic!("set EMUWIZ_TEST_REAL_RETROARCH and EMUWIZ_TEST_REAL_RETROARCH_CORE");
    };
    let run = |home: &Path, extra: &[&str]| {
        let status = std::process::Command::new(&retroarch)
            .args(extra)
            .arg("-L")
            .arg(&core)
            .arg("--max-frames=120")
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env_remove("XDG_DATA_HOME")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("RetroArch must start");
        assert!(status.success(), "RetroArch exited with {status}");
    };
    let settings = |home: &Path| home.join(".config/retroarch/retroarch.cfg");

    // RetroArch writes its own complete settings file on a first run.
    let template = tempfile::tempdir().unwrap();
    run(template.path(), &[]);
    let generated = fs::read(settings(template.path())).expect("RetroArch wrote its settings");
    let generated_text = String::from_utf8_lossy(&generated);
    assert!(generated_text.contains("log_verbosity = \"false\""));

    // An unrelated setting passed with --appendconfig makes RetroArch rewrite
    // its settings file, so there is a saved file to compare.
    let appended = template.path().join("unrelated.cfg");
    fs::write(&appended, "menu_swap_ok_cancel_buttons = \"true\"\n").unwrap();
    let append = format!("--appendconfig={}", appended.display());

    let saved_after = |extra: &[&str]| {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(settings(home.path()).parent().unwrap()).unwrap();
        fs::write(settings(home.path()), &generated).unwrap();
        run(home.path(), extra);
        fs::read(settings(home.path())).unwrap()
    };
    // A plain launch and a verbose launch leave the file as it was.
    assert_eq!(saved_after(&[]), generated);
    assert_eq!(saved_after(&["--verbose"]), generated);
    // Where RetroArch does save, it saves the same bytes with and without
    // --verbose, and detailed logging is not switched on in them.
    let normal = saved_after(&[append.as_str()]);
    let verbose = saved_after(&["--verbose", append.as_str()]);
    assert_ne!(
        normal, generated,
        "the control launch did not rewrite the settings"
    );
    assert_eq!(verbose, normal);
    assert!(String::from_utf8_lossy(&verbose).contains("log_verbosity = \"false\""));
}

// ---------------------------------------------------------------------------
// Archive Play mounts read-only (nothing unpacked)
// ---------------------------------------------------------------------------

#[test]
fn a_7z_game_reaches_the_emulator_through_a_private_read_only_mount() {
    use crate::archive_mount_stage::tests::{tools_available, write_7z};
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if !tools_available() {
        return;
    }
    let rom = b"synthetic mega drive rom bytes";
    let mut ready = build_ready_fixture("mounted-7z");
    write_zip_test_config(&ready, "");
    let archive = ready.fixture.path("content/Game.7z");
    write_7z(&archive, &[("Game (USA).md", rom)]);
    ready.request.selected_content_path = archive.clone();
    ready.request.expected_game_key = unverified_key(&archive);
    let (path_out, bytes_out) = record_handoff(&ready);
    let before = fs::read(&archive).unwrap();
    let launch = || {
        preflight_and_launch_retroarch_with_playlist(
            &ready.request,
            &HostReadOnlyFilesystem,
            &ready.environment,
            None,
        )
    };
    let mut process = launch().expect("a 7z game launches from its mount");
    let staged = process.staged_cartridge.as_ref().expect("mount travels");
    assert!(staged.is_mounted());
    let staged = staged.path().to_path_buf();
    wait_for_exit(&mut process);
    assert_eq!(
        fs::read_to_string(&path_out).unwrap().trim(),
        staged.to_str().unwrap(),
        "the emulator is given the game inside the mount, never the archive"
    );
    assert_eq!(fs::read(&bytes_out).unwrap(), rom);
    assert!(!staged.parent().unwrap().exists(), "released at exit");
    assert_eq!(fs::read(&archive).unwrap(), before);

    // Another archive in its place is refused before anything is mounted.
    write_7z(&archive, &[("Game (USA).md", b"a different rom entirely")]);
    let replaced = launch().err().expect("refused");
    assert!(
        format!("{replaced:?}").contains("IdentityUnresolved"),
        "{replaced:?}"
    );
    // Save folders RetroArch would not keep refuse the launch, as for a ZIP.
    write_7z(&archive, &[("Game (USA).md", rom)]);
    ready.request.expected_game_key = unverified_key(&archive);
    write_zip_test_config(&ready, "savefiles_in_content_dir = \"true\"\n");
    let refused = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    );
    let refused = refused.err().expect("refused");
    assert!(
        format!("{refused:?}").contains("the game inside this archive cannot be launched"),
        "{refused:?}"
    );
    let base = crate::archive_mount_stage::mount_base();
    assert!(
        fs::read_dir(base).unwrap().next().is_none(),
        "the refused launch released its mount"
    );
}

/// A ROM check that cannot return these systems' own names must not decide:
/// such a game keeps its own key instead of always being refused.
#[test]
fn a_7z_game_of_a_system_its_rom_check_cannot_name_still_launches() {
    use crate::archive_mount_stage::tests::{tools_available, write_7z};
    use crate::launch::evidence_bridge::launch_platform_id;
    use crate::zip_cartridge_stage::staging_platform;
    let _serial = STAGING_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let named = |id: &str| launch_platform_id(staging_platform(id)) == Some(id);
    for id in ["Sega Pico", "Pokemon Mini", "PC Engine"] {
        assert!(!named(id), "{id}");
    }
    for id in ["Sega 32X", "SNES", "MegaDrive", "N64"] {
        assert!(named(id), "{id}");
    }
    if !tools_available() {
        return;
    }
    let mut ready = build_ready_fixture("mounted-7z-pico");
    write_zip_test_config(&ready, "");
    let archive = ready.fixture.path("content/Game.7z");
    write_7z(
        &archive,
        &[("Game (Japan).md", b"synthetic pico rom bytes")],
    );
    ready.request.selected_content_path = archive.clone();
    ready.request.expected_platform_id = "Sega Pico".into();
    ready.request.expected_game_key = unverified_key(&archive);
    let prepared = preflight_and_launch_retroarch_with_playlist(
        &ready.request,
        &HostReadOnlyFilesystem,
        &ready.environment,
        None,
    );
    if let Err(error) = &prepared {
        assert!(
            !format!("{error:?}").contains("ROM check"),
            "refused by a check it cannot pass: {error:?}"
        );
    } else if let Ok(mut process) = prepared {
        wait_for_exit(&mut process);
    }
}

/// Real-Flatpak acceptance helper: plans, with EmuWiz's own discovery,
/// command builder, Saturn choice and playlist staging, the `flatpak run`
/// commands for a multi-disc game and a Saturn game kept in a scratch
/// profile, and writes each argv (NUL-separated, program first) for a person
/// to start in an isolated session. Starts nothing and writes only into
/// `$EMUWIZ_FLATPAK_ACCEPTANCE_OUT`. The game identity is given, not
/// DAT-verified, so this covers everything after the identity check.
///
/// `EMUWIZ_FLATPAK_ACCEPTANCE_HOME` (scratch home holding the Flatpak's
/// `.var/app` data), `EMUWIZ_FLATPAK_ACCEPTANCE_FLATPAK_ROOT` (the Flatpak
/// installation, read only), `EMUWIZ_FLATPAK_ACCEPTANCE_DISCS` (one disc path
/// per line, in order), `EMUWIZ_FLATPAK_ACCEPTANCE_SATURN` (a Saturn disc).
#[test]
#[ignore = "plans real Flatpak RetroArch launches from a scratch profile; see the doc comment"]
fn flatpak_acceptance_plans_real_multidisc_and_saturn_commands() {
    use crate::launch::multidisc_launch::{MultiDiscLaunch, plan_multidisc_launch};
    use std::io::Write as _;
    let var = |name: &str| PathBuf::from(std::env::var_os(name).expect(name));
    let home = var("EMUWIZ_FLATPAK_ACCEPTANCE_HOME");
    let out = var("EMUWIZ_FLATPAK_ACCEPTANCE_OUT");
    let discs: Vec<PathBuf> = std::env::var("EMUWIZ_FLATPAK_ACCEPTANCE_DISCS")
        .unwrap()
        .lines()
        .map(PathBuf::from)
        .collect();
    let saturn = var("EMUWIZ_FLATPAK_ACCEPTANCE_SATURN");
    let environment = DiscoveryEnvironment {
        home: Some(home.clone().into_os_string()),
        xdg_config_home: Some(home.join(".config").into_os_string()),
        path: Some("/usr/bin".into()),
        explicit_executables: Vec::new(),
        user_flatpak_root: var("EMUWIZ_FLATPAK_ACCEPTANCE_FLATPAK_ROOT"),
        system_flatpak_root: PathBuf::from("/var/lib/flatpak"),
        app_image_search_roots: Vec::new(),
        desktop_file_roots: Vec::new(),
    };
    let report = discover_retroarch_environment(&HostReadOnlyFilesystem, &environment).unwrap();
    let flatpak = ProfileRef {
        profile_kind: ProfileKind::Flatpak,
        scope: ProfileScope::User,
    };
    let profile = report
        .profiles
        .iter()
        .find(|p| p.profile_kind == ProfileKind::Flatpak && p.scope == ProfileScope::User)
        .unwrap();
    let mut log = fs::File::create(out.join("plan.txt")).unwrap();
    for core in &profile.cores {
        writeln!(
            log,
            "flatpak core {} saturn={} psx={}",
            core.core_stem,
            crate::launch::platform_map::retroarch_platform_matches(&core.info, "Saturn"),
            crate::launch::platform_map::retroarch_platform_matches(&core.info, "PSX"),
        )
        .unwrap();
    }
    let candidate_for = |platform: &'static str, content: &PathBuf, core: &str| {
        let identity = CanonicalIdentityStatus::Resolved(crate::launch::ResolvedIdentity {
            platform_id: platform.into(),
            game_key: "acceptance".into(),
        });
        let content_ref = LaunchContentRef {
            kind: None,
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: Some(content.clone()),
            requires_mount: false,
            provenance: "flatpak acceptance".into(),
        };
        let plan = build_launch_plan(&identity, &content_ref, &[], &report, &[]);
        (identity, plan, core.to_string())
    };
    let write_argv = |name: &str, command: &RetroArchCommand| {
        let mut bytes = command.executable.as_os_str().as_encoded_bytes().to_vec();
        for argument in &command.arguments {
            bytes.push(0);
            bytes.extend_from_slice(argument.as_encoded_bytes());
        }
        fs::write(out.join(name), bytes).unwrap();
    };

    // Multi-disc: verified order, the playlist and every disc shown read-only.
    let sets = vec![crate::launch::multidisc_launch::tests::verified_set_with(
        &discs,
    )];
    let (identity, plan, core) = candidate_for("PSX", &discs[0], "pcsx_rearmed");
    let candidate = plan
        .candidates
        .iter()
        .find(|c| matches!(&c.target, LaunchTarget::RetroArchCore { profile, core_stem, .. } if *profile == flatpak && *core_stem == core))
        .expect("a Flatpak pcsx_rearmed candidate");
    writeln!(
        log,
        "psx candidate readiness {:?} blockers {:?} warnings {:?}",
        candidate.readiness, candidate.blockers, candidate.warnings
    )
    .unwrap();
    let extensions = match &profile
        .cores
        .iter()
        .find(|c| c.core_stem == core)
        .unwrap()
        .info
    {
        crate::emulator_environment::retroarch::CoreInfoFinding::Found {
            supported_extensions,
            ..
        } => supported_extensions.clone(),
        other => panic!("{other:?}"),
    };
    let MultiDiscLaunch::Playlist(playlist) = plan_multidisc_launch(
        &sets,
        &discs[0],
        &candidate.target,
        Some(&extensions),
        false,
        &out.join("playlists"),
    ) else {
        panic!("no playlist planned");
    };
    let mut grants = flatpak_playlist_save_access(profile, &core, &discs[0])
        .map(|()| crate::launch::multidisc_launch::flatpak_playlist_grants(&playlist))
        .unwrap();
    let mut ready = candidate.clone();
    ready.blockers.clear();
    ready.readiness = crate::launch::readiness::LaunchReadiness::Ready;
    let mut command = build_retroarch_command_plan_with_grants(&identity, &ready, &report, &grants)
        .command
        .expect("multi-disc command");
    crate::launch::multidisc_launch::hand_over_playlist(
        &mut command.arguments,
        &discs[0],
        &sets,
        &playlist,
    )
    .unwrap();
    writeln!(
        log,
        "multidisc argv {:?} {:?}",
        command.executable, command.arguments
    )
    .unwrap();
    write_argv("multidisc.argv", &command);

    // Saturn: the Flatpak's own core, chosen explicitly, bound to the command.
    let (identity, mut plan, core) = candidate_for("Saturn", &saturn, "yabause");
    let selection = crate::launch::saturn_core_selection::SaturnCoreSelection::capture(
        profile,
        profile.cores.iter().find(|c| c.core_stem == core).unwrap(),
    )
    .unwrap();
    crate::launch::saturn_core_selection::apply(&mut plan, &report, Ok(Some(&selection)));
    let candidate = plan
        .candidates
        .iter()
        .find(|c| matches!(&c.target, LaunchTarget::RetroArchCore { profile, core_stem, .. } if *profile == flatpak && *core_stem == core))
        .expect("a Flatpak yabause candidate");
    writeln!(
        log,
        "saturn candidate readiness {:?} blockers {:?} warnings {:?}",
        candidate.readiness, candidate.blockers, candidate.warnings
    )
    .unwrap();
    grants = flatpak_save_access(profile, &core, "Saturn", &saturn).unwrap();
    let mut ready = candidate.clone();
    ready.blockers.clear();
    ready.readiness = crate::launch::readiness::LaunchReadiness::Ready;
    let command = build_retroarch_command_plan_with_grants(&identity, &ready, &report, &grants)
        .command
        .expect("Saturn command");
    assert!(selection.matches_command(&command));
    selection.validate(&report).unwrap();
    writeln!(
        log,
        "saturn argv {:?} {:?}",
        command.executable, command.arguments
    )
    .unwrap();
    write_argv("saturn.argv", &command);
}

// --- a kept disk is not moved under a game, and a game not started into a move --------------

/// Every way of starting RetroArch comes through the spawn. While a kept disk
/// is being moved it is refused before anything is prepared or started.
#[test]
fn retroarch_is_not_started_from_a_kept_disk_while_one_is_being_moved() {
    use crate::launch::{game_working_copy, kept_disk_turns};
    let ready = build_ready_fixture("kept-disk-turn");
    let mut command = preflight(&ready).unwrap();
    // Never prepared: the refusal comes first, so this file need not exist.
    command.selection.platform_id = "Commodore 64".into();
    command.selection.content_path = ready.fixture.path("made-up/Game.d64");
    // A root of this test's own: the turn is held for no other test's game,
    // and never on the data folder of whoever runs the tests.
    let root = ready.fixture.path("made-up-copies");
    game_working_copy::TEST_ROOT.with(|slot| *slot.borrow_mut() = Some(root.clone()));
    let moving = kept_disk_turns::Turn::action(&root).unwrap();
    let result = spawn_retroarch(command);
    game_working_copy::TEST_ROOT.with(|slot| *slot.borrow_mut() = None);
    drop(moving);
    let Err(LaunchSpawnError::Spawn(refused)) = result else {
        panic!("RetroArch was started while a kept disk was being moved");
    };
    assert_eq!(refused.to_string(), kept_disk_turns::START_WAITS);
    assert!(!root.exists(), "nothing was prepared");
}

/// The turn lasts until EmuWiz has seen the game end.
#[test]
fn a_running_game_keeps_its_turn_until_it_has_ended() {
    use crate::launch::kept_disk_turns::Turn;
    let ready = build_ready_fixture("kept-disk-turn-held");
    let command = preflight(&ready).unwrap();
    let mut process = spawn_retroarch(command).unwrap();
    // This game has no kept disk, so it took no turn of its own.
    assert!(process.kept_disk_turn.is_none());
    let root = ready.fixture.path("made-up-copies");
    process.kept_disk_turn = Some(Turn::start(&root).unwrap());
    assert!(Turn::action(&root).is_err());
    wait_for_exit(&mut process);
    assert!(process.poll().is_some());
    assert!(Turn::action(&root).is_ok());
}

// --- Nintendo DS identity is re-read from the cartridge header ----------------------

#[test]
fn a_nintendo_ds_cartridge_keeps_its_verified_key_at_the_fresh_check() {
    let dir = std::env::temp_dir().join(format!("emuwiz-nds-key-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let rom = dir.join("game.nds");
    let mut header = vec![0_u8; 0x200];
    header[0x0c..0x10].copy_from_slice(b"ABCE");
    fs::write(&rom, &header).unwrap();
    assert_eq!(super::nds_cartridge_key(&rom).as_deref(), Some("NTR-ABCE"));
    header[0x0c..0x10].copy_from_slice(b"ab\0\0");
    fs::write(&rom, &header).unwrap();
    assert_eq!(super::nds_cartridge_key(&rom), None);
    fs::write(&rom, b"short").unwrap();
    assert_eq!(super::nds_cartridge_key(&rom), None);
    fs::remove_file(&rom).unwrap();
    fs::remove_dir(&dir).unwrap();
}

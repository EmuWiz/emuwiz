use super::*;
use std::os::unix::fs::PermissionsExt;

fn setup() -> (
    tempfile::TempDir,
    HatariLaunchRequest,
    HatariProfileDiscoveryRoots,
) {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config/hatari/hatari.cfg");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        b"[System]\nnModelType=0\n[ROM]\nszTosImageFileName=tos.img\n",
    )
    .unwrap();
    std::fs::write(config.parent().unwrap().join("tos.img"), b"tos").unwrap();
    let executable = dir.path().join("hatari");
    std::fs::write(&executable, b"#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    let content = dir.path().join("Game.st");
    std::fs::write(&content, b"disk").unwrap();
    let roots = HatariProfileDiscoveryRoots {
        home: dir.path().join("home"),
        xdg_config_home: dir.path().join("config"),
        xdg_data_home: dir.path().join("data"),
        explicit_config_roots: Vec::new(),
        portable_config_roots: Vec::new(),
        explicit_executables: vec![executable.clone()],
        known_version_outputs: Default::default(),
        appimage_directory: None,
        path_override: Some(Vec::new()),
    };
    let request = HatariLaunchRequest {
        selected_content_path: content.clone(),
        expected_platform_id: "AtariST".into(),
        profile_id: format!("hatari:{}", config.display()),
        expected_executable: executable,
        expected_config_path: config.clone(),
        expected_machine_model: HatariMachineModel::St,
        disk_drive: 'A',
        ipf_backend_available: false,
        expected_content_identity: Some(CapturedFileIdentity::capture(
            &std::fs::symlink_metadata(&content).unwrap(),
        )),
        expected_config_identity: Some(CapturedFileIdentity::capture(
            &std::fs::symlink_metadata(&config).unwrap(),
        )),
        tos_references: Vec::new(),
        emutos: None,
    };
    (dir, request, roots)
}

fn identity() -> CanonicalIdentityStatus {
    CanonicalIdentityStatus::Resolved(crate::launch::planning::ResolvedIdentity {
        platform_id: "AtariST".into(),
        game_key: "Game".into(),
    })
}

#[test]
fn preflight_rechecks_config_content_and_executable() {
    let (_dir, request, roots) = setup();
    let command = preflight_hatari_launch(&request, &roots, &identity()).unwrap();
    // The preview never carries the user's configuration; the real spawn
    // additionally swaps the disk for a private read-only copy.
    assert!(command.arguments.iter().all(|a| a != "--configfile"));
    assert!(command.arguments.iter().any(|a| a == "--disk-a"));
    assert!(command.arguments.iter().any(|a| a == "--drive-b"));
}

#[test]
fn same_path_content_replacement_is_rejected() {
    let (_dir, request, roots) = setup();
    std::fs::write(&request.selected_content_path, b"replacement").unwrap();
    assert_eq!(
        preflight_hatari_launch(&request, &roots, &identity())
            .unwrap_err()
            .kind,
        HatariLaunchPreflightErrorKind::ContentChangedBeforeSpawn
    );
}

#[test]
fn a_library_link_to_the_disk_launches_and_a_retargeted_or_broken_one_is_refused() {
    let (dir, mut request, roots) = setup();
    let real = request.selected_content_path.clone();
    let library = dir.path().join("library");
    std::fs::create_dir(&library).unwrap();
    let link = library.join("Linked Game.st");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    request.selected_content_path = link.clone();
    request.expected_content_identity = Some(
        crate::launch::linked_content::linked_file_identity(&link)
            .expect("the row is a link")
            .expect("the link is usable"),
    );
    // The command names the row (link) path; the session then runs on a
    // private copy of the disk it leads to, and the original is untouched.
    let command = preflight_hatari_launch(&request, &roots, &identity()).unwrap();
    assert_eq!(command.selection.content_path, link);
    assert_eq!(std::fs::read(&real).unwrap(), b"disk");
    // The link now leads to another disk: refused.
    let other = dir.path().join("other.st");
    std::fs::write(&other, b"another disk").unwrap();
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&other, &link).unwrap();
    assert_eq!(
        preflight_hatari_launch(&request, &roots, &identity())
            .unwrap_err()
            .kind,
        HatariLaunchPreflightErrorKind::ContentChangedBeforeSpawn
    );
    // The link leads nowhere: refused with the cause.
    std::fs::remove_file(&other).unwrap();
    let error = preflight_hatari_launch(&request, &roots, &identity()).unwrap_err();
    assert_eq!(error.kind, HatariLaunchPreflightErrorKind::ContentIsSymlink);
    assert!(error.detail.contains("not there"), "{}", error.detail);
}

/// The player's own TOS always comes first; EmuTOS stands in only when it
/// was offered, the own TOS is gone and the file still is EmuTOS.
#[test]
fn emutos_stands_in_only_for_a_missing_tos_and_only_when_offered() {
    let (dir, mut request, roots) = setup();
    let own = dir.path().join("config/hatari/tos.img");
    let emutos = dir.path().join("config/hatari/etos192uk.img");
    let image = crate::launch::hatari_emutos::tests::image("1.3", 192, "uk");
    std::fs::write(&emutos, &image).unwrap();
    let emutos = std::fs::canonicalize(emutos).unwrap();
    request.emutos = Some(emutos.clone());
    let tos = |request: &HatariLaunchRequest| {
        preflight_hatari_launch(request, &roots, &identity())
            .map(|command| command.selection.tos_path)
    };
    assert_eq!(tos(&request).unwrap(), own);
    std::fs::remove_file(&own).unwrap();
    assert_eq!(tos(&request).unwrap(), emutos);
    let mut not_offered = request.clone();
    not_offered.emutos = None;
    assert!(tos(&not_offered).is_err());
    std::fs::write(&emutos, &image[1..]).unwrap();
    assert!(tos(&request).is_err());
}

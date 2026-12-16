use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;

fn roots(dir: &Path) -> KnownInstallRoots {
    KnownInstallRoots {
        home: dir.join("home"),
        user_data: dir.join("home/.local/share"),
        system_data: dir.join("var/lib"),
        path_dirs: vec![dir.join("bin")],
    }
}

fn exe(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn known_appimages_are_found_in_the_fixed_places_with_portable_markers_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let r = roots(dir.path());
    let duck_portable = r.home.join("Applications/DuckStation/DuckStation.AppImage");
    let duck_plain = r.home.join("Applications/emulators/DuckStation.AppImage");
    exe(&duck_portable);
    exe(&duck_plain);
    fs::write(duck_portable.with_file_name("portable.txt"), b"").unwrap();
    exe(&r.home.join("Applications/Blender.AppImage"));
    exe(&r.home.join("Applications/melonDS/melonDS-x86_64.AppImage"));
    let found = discover_appimages(&DUCKSTATION, &r);
    assert_eq!(found.len(), 2, "{found:?}");
    let portable = found.iter().find(|f| f.path == duck_portable).unwrap();
    assert!(portable.portable_marker.is_some());
    assert!(
        found
            .iter()
            .find(|f| f.path == duck_plain)
            .unwrap()
            .portable_marker
            .is_none()
    );
    let melon = discover_appimages(&MELONDS, &r);
    assert_eq!(melon.len(), 1);
    assert!(melon[0].path.ends_with("melonDS-x86_64.AppImage"));
}

#[test]
fn unrelated_symlinked_and_non_executable_appimages_are_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let r = roots(dir.path());
    let real = dir.path().join("elsewhere/PCSX2.AppImage");
    exe(&real);
    fs::create_dir_all(r.home.join("Applications")).unwrap();
    symlink(&real, r.home.join("Applications/PCSX2.AppImage")).unwrap();
    let plain = r.home.join("Applications/PCSX2-v2.AppImage");
    fs::write(&plain, b"x").unwrap();
    assert!(discover_appimages(&PCSX2, &r).is_empty());
}

#[test]
fn flatpaks_are_found_by_exact_id_in_user_and_system_metadata_only() {
    let dir = tempfile::tempdir().unwrap();
    let r = roots(dir.path());
    let meta = |base: &Path, id: &str| {
        let m = base
            .join("flatpak/app")
            .join(id)
            .join("current/active/metadata");
        fs::create_dir_all(m.parent().unwrap()).unwrap();
        fs::write(m, b"[Application]\n").unwrap();
    };
    meta(&r.user_data, "org.ppsspp.PPSSPP");
    meta(&r.system_data, "net.pcsx2.PCSX2");
    meta(&r.user_data, "org.example.NotAnEmulator");
    assert_eq!(
        discover_flatpaks(&PPSSPP, &r),
        vec![FoundFlatpak {
            app_id: "org.ppsspp.PPSSPP".into(),
            scope: FlatpakScope::User
        }]
    );
    assert_eq!(discover_flatpaks(&PCSX2, &r)[0].scope, FlatpakScope::System);
    assert!(discover_flatpaks(&DUCKSTATION, &r).is_empty());
}

#[test]
fn flatpak_launch_needs_both_the_app_and_the_flatpak_program() {
    let dir = tempfile::tempdir().unwrap();
    let r = roots(dir.path());
    assert_eq!(
        resolve_flatpak_launch("org.ppsspp.PPSSPP", &r).unwrap_err(),
        "Flatpak application is not installed"
    );
    let m = r
        .user_data
        .join("flatpak/app/org.ppsspp.PPSSPP/current/active/metadata");
    fs::create_dir_all(m.parent().unwrap()).unwrap();
    fs::write(m, b"x").unwrap();
    assert_eq!(
        resolve_flatpak_launch("org.ppsspp.PPSSPP", &r).unwrap_err(),
        "the flatpak program was not found on PATH"
    );
    exe(&dir.path().join("bin/flatpak"));
    let (binary, installation) = resolve_flatpak_launch("org.ppsspp.PPSSPP", &r).unwrap();
    assert!(binary.ends_with("bin/flatpak"));
    assert_eq!(
        installation,
        LaunchInstallation::flatpak("org.ppsspp.PPSSPP").unwrap()
    );
    // An id EmuWiz does not know is never accepted, even if "installed".
    assert!(resolve_flatpak_launch("org.example.NotAnEmulator", &r).is_err());
}

#[test]
fn dolphin_and_rpcs3_flatpak_forwarding_scripts_are_not_native_binaries() {
    let dir = tempfile::tempdir().unwrap();
    let dolphin = dir.path().join("dolphin-emu");
    let rpcs3 = dir.path().join("rpcs3");
    for (path, app_id) in [
        (&dolphin, DOLPHIN.flatpak_ids[0]),
        (&rpcs3, RPCS3.flatpak_ids[0]),
    ] {
        fs::write(
            path,
            format!("#!/usr/bin/env bash\nexec flatpak run \"{app_id}\" \"$@\"\n"),
        )
        .unwrap();
        assert_eq!(flatpak_wrapper_app_id(path), Some(app_id));
    }
}

#[test]
fn appimage_validation_reports_each_failure() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("A B/Good.AppImage");
    exe(&good);
    assert!(validate_appimage(&good).is_ok());
    assert_eq!(
        validate_appimage(&dir.path().join("none.AppImage")),
        Err("AppImage does not exist")
    );
    assert_eq!(
        validate_appimage(Path::new("rel.AppImage")),
        Err("AppImage path is not absolute")
    );
    let plain = dir.path().join("plain.AppImage");
    fs::write(&plain, b"x").unwrap();
    assert_eq!(validate_appimage(&plain), Err("AppImage is not executable"));
    let link = dir.path().join("link.AppImage");
    symlink(&good, &link).unwrap();
    assert_eq!(validate_appimage(&link), Err("AppImage is a symlink"));
    assert_eq!(
        validate_appimage(dir.path()),
        Err("AppImage is not a regular file")
    );
}

#[test]
fn an_appimage_in_a_home_folder_named_for_the_emulator_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let r = roots(dir.path());
    // The owner's real layout: a versioned file name in ~/RPCS3-AppImage, with
    // an older copy whose name does not end in .AppImage.
    let current = r
        .home
        .join("RPCS3-AppImage/rpcs3-v0.0.41-19558-dc06cac0_linux64.AppImage");
    exe(&current);
    exe(&r
        .home
        .join("RPCS3-AppImage/rpcs3-v0.0.41-19558-dc06cac0_linux64.AppImage_old"));
    exe(&r.home.join("Downloads/RPCS3.AppImage"));
    exe(&r.home.join("Elsewhere/rpcs3.AppImage"));
    let found: Vec<_> = discover_appimages(&RPCS3, &r)
        .into_iter()
        .map(|f| f.path)
        .collect();
    assert!(found.contains(&current), "{found:?}");
    assert!(found.contains(&r.home.join("Downloads/RPCS3.AppImage")));
    assert_eq!(
        found.len(),
        2,
        "only the named folders are searched: {found:?}"
    );
}

#[test]
fn a_flycast_appimage_in_its_own_applications_folder_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let r = roots(dir.path());
    // The owner's real layout: a versioned name inside ~/Applications/Flycast.
    let real = r
        .home
        .join("Applications/Flycast/flycast-x86_64-2.7.AppImage");
    exe(&real);
    exe(&r.home.join("Applications/Other.AppImage"));
    let found: Vec<_> = discover_appimages(&FLYCAST, &r)
        .into_iter()
        .map(|f| f.path)
        .collect();
    assert_eq!(found, vec![real]);
    assert!(known_emulator("flycast").is_some());
}

#[test]
fn rmg_amiberry_appimages_and_the_mesen_folder_program_are_found() {
    let dir = tempfile::tempdir().unwrap();
    let r = roots(dir.path());
    let rmg = r
        .home
        .join("Applications/RMG/RMG-Portable-Linux64-v0.9.1.AppImage");
    let amiberry = r
        .home
        .join("Applications/Amiberry/Amiberry-8.5.0-x86_64.AppImage");
    let mesen = r.home.join("Applications/Mesen/Mesen");
    exe(&rmg);
    exe(&amiberry);
    exe(&mesen);
    // The downloaded archive beside the program is not a program.
    fs::write(
        r.home.join("Applications/Mesen/Mesen_2.1.1_Linux_x64.zip"),
        b"zip",
    )
    .unwrap();
    assert_eq!(discover_appimages(&RMG, &r)[0].path, rmg);
    assert_eq!(discover_appimages(&AMIBERRY, &r)[0].path, amiberry);
    assert_eq!(discover_folder_program("Mesen", "Mesen", &r), Some(mesen));
    assert_eq!(discover_folder_program("shadPS4", "shadps4", &r), None);
}

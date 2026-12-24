//! The program the player chose reaches the Amiga profiles: its kind comes
//! from the choice (never from its file name), a chosen link is followed, and
//! a chosen program that cannot be used is named instead of replaced.

use super::*;
use crate::emulator_install_choice::{self as choice, Choice};
use std::fs;
use std::os::unix::fs::PermissionsExt;

struct Scratch {
    _dir: tempfile::TempDir,
    home: PathBuf,
}

fn scratch() -> Scratch {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    for settings in ["amiberry", "fs-uae"] {
        let folder = home.join(".config").join(settings);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(format!("{settings}.conf")), b"x=1\n").unwrap();
    }
    Scratch { _dir: dir, home }
}

fn program(path: &Path) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    path.to_path_buf()
}

/// Roots the way `from_environment` builds them, with the choice as saved.
fn roots_for(scratch: &Scratch) -> AmigaProfileDiscoveryRoots {
    AmigaProfileDiscoveryRoots {
        home: scratch.home.clone(),
        xdg_config_home: scratch.home.join(".config"),
        xdg_data_home: scratch.home.join(".local/share"),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: choice::chosen_programs("Amiberry")
            .into_iter()
            .map(|path| (AmigaEmulatorKind::Amiberry, path))
            .chain(
                choice::chosen_programs("FS-UAE")
                    .into_iter()
                    .map(|path| (AmigaEmulatorKind::FsUae, path)),
            )
            .collect(),
        known_version_outputs: BTreeMap::new(),
    }
}

fn candidates(scratch: &Scratch, kind: AmigaEmulatorKind) -> Vec<PathBuf> {
    discover_amiga_profiles(&roots_for(scratch))
        .profiles
        .into_iter()
        .filter(|profile| profile.emulator == kind)
        .flat_map(|profile| profile.executable_candidates)
        .filter(|executable| executable.kind == kind)
        .map(|executable| executable.path)
        .collect()
}

fn choose(name: &str, path: &Path) {
    choice::set_in_memory_for_test(name, Some(Choice::Path { path: path.into() }));
}

fn forget() {
    choice::set_in_memory_for_test("Amiberry", None);
    choice::set_in_memory_for_test("FS-UAE", None);
}

#[test]
fn the_exact_n4_case_a_chosen_appimage_in_applications_is_found() {
    let _guard = choice::test_guard();
    let s = scratch();
    let chosen = program(&s.home.join("Applications/Amiberry-8.5.0-x86_64.AppImage"));
    choose("Amiberry", &chosen);
    assert_eq!(candidates(&s, AmigaEmulatorKind::Amiberry), vec![chosen]);
    forget();
}

#[test]
fn a_chosen_program_keeps_the_kind_of_its_choice_whatever_its_name() {
    let _guard = choice::test_guard();
    for (name, kind, file) in [
        ("Amiberry", AmigaEmulatorKind::Amiberry, "Emu.AppImage"),
        ("FS-UAE", AmigaEmulatorKind::FsUae, "my-amiberry-copy"),
    ] {
        let s = scratch();
        let chosen = program(&s.home.join("Applications").join(file));
        choose(name, &chosen);
        assert_eq!(candidates(&s, kind), vec![chosen], "{name}");
        forget();
    }
}

#[test]
fn a_chosen_link_is_followed_to_the_real_file_and_nothing_else_is_started() {
    let _guard = choice::test_guard();
    for (name, kind) in [
        ("Amiberry", AmigaEmulatorKind::Amiberry),
        ("FS-UAE", AmigaEmulatorKind::FsUae),
    ] {
        let s = scratch();
        let real = program(&s.home.join("real/emulator.AppImage"));
        let link = s.home.join("Applications/chosen-link");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        choose(name, &link);
        let found = candidates(&s, kind);
        assert_eq!(found, vec![fs::canonicalize(&real).unwrap()], "{name}");
        forget();
    }
}

#[test]
fn nothing_changes_when_everything_is_in_the_usual_places() {
    let _guard = choice::test_guard();
    forget();
    let s = scratch();
    let amiberry = program(&s.home.join("bin/amiberry"));
    let fs_uae = program(&s.home.join("bin/fs-uae"));
    let mut roots = roots_for(&s);
    roots.explicit_executables = vec![
        (AmigaEmulatorKind::Amiberry, amiberry.clone()),
        (AmigaEmulatorKind::FsUae, fs_uae.clone()),
    ];
    let found: Vec<(AmigaEmulatorKind, PathBuf)> = discover_amiga_profiles(&roots)
        .profiles
        .into_iter()
        .flat_map(|profile| {
            profile
                .executable_candidates
                .into_iter()
                .map(|e| (e.kind, e.path))
        })
        .collect();
    assert!(found.contains(&(AmigaEmulatorKind::Amiberry, amiberry)));
    assert!(found.contains(&(AmigaEmulatorKind::FsUae, fs_uae)));
}

#[test]
fn a_chosen_program_that_is_gone_is_named_and_no_other_takes_its_place() {
    let _guard = choice::test_guard();
    for name in ["Amiberry", "FS-UAE"] {
        let s = scratch();
        let other = program(&s.home.join("bin").join(name.to_ascii_lowercase()));
        // The folder is there; only the program has gone from it (a folder that
        // is not there is an unplugged drive, said by its own test).
        std::fs::create_dir_all(s.home.join("Applications")).unwrap();
        let gone = s.home.join("Applications/gone.AppImage");
        choose(name, &gone);
        let mut roots = roots_for(&s);
        roots.explicit_executables.push((
            if name == "Amiberry" {
                AmigaEmulatorKind::Amiberry
            } else {
                AmigaEmulatorKind::FsUae
            },
            other,
        ));
        // The choice narrows the list to the chosen one, which is gone: empty.
        let kind = if name == "Amiberry" {
            AmigaEmulatorKind::Amiberry
        } else {
            AmigaEmulatorKind::FsUae
        };
        let found: Vec<PathBuf> = discover_amiga_profiles(&roots)
            .profiles
            .into_iter()
            .filter(|profile| profile.emulator == kind)
            .flat_map(|profile| profile.executable_candidates)
            .map(|e| e.path)
            .collect();
        assert!(found.is_empty(), "{name}: {found:?}");
        let facts = crate::amiga_game_readiness::observe_amiga_environment(
            Some(&roots),
            Path::new("/g/Game.lha"),
            &std::sync::atomic::AtomicBool::new(false),
        );
        let said = facts.chosen_trouble.join(" ");
        assert!(said.contains("not there any more"), "{said}");
        assert!(said.contains("gone.AppImage"), "{said}");
        forget();
    }
}

#[test]
fn a_set_aside_choices_file_is_said_on_the_card_not_called_a_missing_program() {
    let _guard = choice::test_guard();
    forget();
    choice::set_unreadable_for_test(Some(PathBuf::from("/cfg/choices.json.unreadable-1")));
    let facts = crate::amiga_game_readiness::observe_amiga_environment(
        None,
        Path::new("/g/Game.lha"),
        &std::sync::atomic::AtomicBool::new(false),
    );
    choice::set_unreadable_for_test(None);
    let said = facts.chosen_trouble.join(" ");
    assert!(
        said.contains("could not read your saved emulator choices"),
        "{said}"
    );
    assert!(said.contains("unreadable-1"), "{said}");
}

#[test]
fn a_choice_saved_by_emuwiz_and_one_written_with_a_capital_letter_both_count() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("emulator_installation_choices.json");
    let mut saved = BTreeMap::new();
    saved.insert(
        "amiberry".to_string(),
        Choice::Path {
            path: "/a/Amiberry.AppImage".into(),
        },
    );
    choice::save_at(&file, &saved).unwrap();
    assert!(choice::load_at(&file).contains_key("amiberry"));
    // A file edited by hand with "Amiberry" must not silently choose nothing.
    fs::write(
        &file,
        br#"{"Amiberry":{"kind":"path","path":"/a/Amiberry.AppImage"}}"#,
    )
    .unwrap();
    assert!(choice::load_at(&file).contains_key("amiberry"));
}

#[test]
fn a_chosen_file_that_may_not_run_is_not_a_candidate_and_the_card_text_agrees() {
    let _guard = choice::test_guard();
    let s = scratch();
    let real = s.home.join("real/emu.AppImage");
    program(&real);
    fs::set_permissions(&real, fs::Permissions::from_mode(0o644)).unwrap();
    let link = s.home.join("Applications/emu-link");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    for chosen in [real.clone(), link] {
        choose("Amiberry", &chosen);
        assert!(candidates(&s, AmigaEmulatorKind::Amiberry).is_empty());
        assert_eq!(
            chosen_program_problem(&chosen),
            Some("it is not allowed to run")
        );
    }
    forget();
}

#[test]
fn a_chosen_link_is_still_the_chosen_one_beside_a_second_amiberry() {
    let _guard = choice::test_guard();
    let s = scratch();
    let real = program(&s.home.join("real/emulator.AppImage"));
    let link = s.home.join("Applications/chosen-link");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let other = program(&s.home.join("bin/amiberry"));
    choose("Amiberry", &link);
    let mut roots = roots_for(&s);
    roots
        .explicit_executables
        .push((AmigaEmulatorKind::Amiberry, other));
    let found: Vec<AmigaExecutable> = discover_amiga_profiles(&roots)
        .profiles
        .into_iter()
        .filter(|profile| profile.emulator == AmigaEmulatorKind::Amiberry)
        .flat_map(|profile| profile.executable_candidates)
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].path, fs::canonicalize(&real).unwrap());
    // The chosen program keeps the type its place gives it (never `Explicit`).
    assert_eq!(found[0].installation_type, AmigaInstallationType::Native);
    forget();
}

#[test]
fn applications_is_the_last_resort_only() {
    let _guard = choice::test_guard();
    forget();
    // Nothing found elsewhere, nothing chosen: the one AppImage there is found.
    let s = scratch();
    let alone = program(&s.home.join("Applications/Amiberry-8.5.0-x86_64.AppImage"));
    assert_eq!(candidates(&s, AmigaEmulatorKind::Amiberry), vec![alone]);
    // Something found elsewhere: Applications adds nothing, the setup is unchanged.
    let s = scratch();
    program(&s.home.join("Applications/Amiberry-8.5.0-x86_64.AppImage"));
    let usual = program(&s.home.join("bin/amiberry"));
    let mut roots = roots_for(&s);
    roots
        .explicit_executables
        .push((AmigaEmulatorKind::Amiberry, usual.clone()));
    let found: Vec<PathBuf> = discover_amiga_profiles(&roots)
        .profiles
        .into_iter()
        .flat_map(|profile| profile.executable_candidates)
        .filter(|e| e.kind == AmigaEmulatorKind::Amiberry)
        .map(|e| e.path)
        .collect();
    assert_eq!(found, vec![usual]);
    // Two AppImages and nothing else: both are offered, the person is asked.
    let s = scratch();
    program(&s.home.join("Applications/Amiberry-8.5.0-x86_64.AppImage"));
    program(&s.home.join("Applications/Amiberry-8.4.0-x86_64.AppImage"));
    assert_eq!(candidates(&s, AmigaEmulatorKind::Amiberry).len(), 2);
    // A file without the right to run, and a name that is not the emulator's,
    // are not found, and the search never starts anything.
    let s = scratch();
    let idle = program(&s.home.join("Applications/Amiberry-old.AppImage"));
    fs::set_permissions(&idle, fs::Permissions::from_mode(0o644)).unwrap();
    program(&s.home.join("Applications/SomethingElse.AppImage"));
    assert!(candidates(&s, AmigaEmulatorKind::Amiberry).is_empty());
}

#[test]
fn a_chosen_link_survives_its_own_target_being_found_elsewhere_too() {
    let _guard = choice::test_guard();
    let s = scratch();
    let real = program(&s.home.join("real/amiberry"));
    let link = s.home.join("Applications/chosen-link");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    choose("Amiberry", &link);
    // The link's target is also found, by its own name, elsewhere (on PATH).
    let mut roots = roots_for(&s);
    roots
        .explicit_executables
        .push((AmigaEmulatorKind::Amiberry, real.clone()));
    let found: Vec<AmigaExecutable> = discover_amiga_profiles(&roots)
        .profiles
        .into_iter()
        .flat_map(|profile| profile.executable_candidates)
        .filter(|e| e.kind == AmigaEmulatorKind::Amiberry)
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].path, fs::canonicalize(&real).unwrap());
    forget();
}

#[test]
fn applications_is_not_searched_while_that_emulators_flatpak_is_installed() {
    let _guard = choice::test_guard();
    forget();
    let s = scratch();
    program(&s.home.join("Applications/Amiberry-8.5.0-x86_64.AppImage"));
    assert_eq!(candidates(&s, AmigaEmulatorKind::Amiberry).len(), 1);
    fs::create_dir_all(s.home.join(".var/app").join(AMIBERRY_FLATPAK_ID)).unwrap();
    assert!(candidates(&s, AmigaEmulatorKind::Amiberry).is_empty());
    // The other emulator is untouched by it.
    program(&s.home.join("Applications/fs-uae"));
    assert_eq!(candidates(&s, AmigaEmulatorKind::FsUae).len(), 1);
}

#[test]
fn applications_takes_only_the_exact_name_or_an_appimage() {
    let _guard = choice::test_guard();
    forget();
    let s = scratch();
    program(&s.home.join("Applications/amiberry-notes.txt"));
    program(&s.home.join("Applications/amiberry-8.5.0.AppImage.zsync"));
    program(&s.home.join("Applications/amiberry-backup"));
    assert!(candidates(&s, AmigaEmulatorKind::Amiberry).is_empty());
    program(&s.home.join("Applications/Amiberry"));
    assert_eq!(candidates(&s, AmigaEmulatorKind::Amiberry).len(), 1);
}

#[test]
fn a_chosen_program_on_a_drive_that_is_not_connected_is_kept_not_called_gone() {
    let _guard = choice::test_guard();
    let s = scratch();
    let away = PathBuf::from("/nonexistent-drive-for-test/emulators/amiberry");
    choose("Amiberry", &away);
    assert_eq!(chosen_program_problem(&away), Some(PLACE_UNAVAILABLE));
    assert!(candidates(&s, AmigaEmulatorKind::Amiberry).is_empty());
    // The choice itself is untouched.
    assert_eq!(choice::chosen_program("Amiberry"), Some(away));
    // A program that is not there in a folder that is: gone.
    let here = s.home.join("Applications/amiberry");
    fs::create_dir_all(here.parent().unwrap()).unwrap();
    assert_eq!(
        chosen_program_problem(&here),
        Some("it is not there any more")
    );
    forget();
}

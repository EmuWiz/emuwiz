use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use super::*;
use crate::launch::installation::LaunchInstallation;

/// A synthetic PARAM.SFO holding the given text entries.
fn sfo(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut keys = Vec::new();
    let mut data = Vec::new();
    let mut index = Vec::new();
    for (key, value) in entries {
        let mut raw = value.as_bytes().to_vec();
        raw.push(0);
        index.extend_from_slice(&(keys.len() as u16).to_le_bytes());
        index.extend_from_slice(&0x0204_u16.to_le_bytes());
        index.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        index.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        index.extend_from_slice(&(data.len() as u32).to_le_bytes());
        keys.extend_from_slice(key.as_bytes());
        keys.push(0);
        data.extend_from_slice(&raw);
    }
    while keys.len() % 4 != 0 {
        keys.push(0);
    }
    let key_table = 20 + index.len() as u32;
    let data_table = key_table + keys.len() as u32;
    let mut out = Vec::new();
    out.extend_from_slice(b"\0PSF");
    out.extend_from_slice(&0x0101_u32.to_le_bytes());
    out.extend_from_slice(&key_table.to_le_bytes());
    out.extend_from_slice(&data_table.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    out.extend_from_slice(&index);
    out.extend_from_slice(&keys);
    out.extend_from_slice(&data);
    out
}

/// Installs a synthetic title: its folder, PARAM.SFO and (when asked) a
/// program to start.
fn install(
    dev_hdd0: &Path,
    folder: &str,
    title_id: &str,
    title: &str,
    category: &str,
    with_eboot: bool,
) -> PathBuf {
    let path = dev_hdd0.join("game").join(folder);
    fs::create_dir_all(path.join("USRDIR")).unwrap();
    fs::write(
        path.join("PARAM.SFO"),
        sfo(&[
            ("CATEGORY", category),
            ("APP_VER", "01.03"),
            ("TITLE", title),
            ("TITLE_ID", title_id),
        ]),
    )
    .unwrap();
    if with_eboot {
        fs::write(path.join("USRDIR").join("EBOOT.BIN"), b"self").unwrap();
    }
    path
}

fn native() -> Rpcs3LaunchBinding {
    Rpcs3LaunchBinding {
        executable: PathBuf::from("/opt/rpcs3/rpcs3"),
        installation: LaunchInstallation::Native,
    }
}

fn kind_in(inventory: &Ps3InstalledInventory, folder: &str) -> InstalledPs3Kind {
    inventory
        .titles
        .iter()
        .find(|title| title.folder_name() == folder)
        .unwrap_or_else(|| panic!("{folder} is not listed: {inventory:?}"))
        .kind
        .clone()
}

#[test]
fn every_kind_of_installed_folder_is_told_apart_by_what_it_states() {
    let dir = tempfile::tempdir().unwrap();
    let hdd = dir.path().join("dev_hdd0");
    install(&hdd, "NPEB00747", "NPEB00747", "A Game", "HG", true);
    install(&hdd, "BLES00001", "BLES00001", "A Disc Game", "DG", true);
    install(&hdd, "NP00PKGI3", "NP00PKGI3", "A Homebrew App", "CB", true);
    install(&hdd, "NPEE00006", "NPEE00006", "A PS1 Classic", "1P", false);
    install(&hdd, "NPUD20001", "NPUD20001", "A PS2 Classic", "2P", true);
    install(&hdd, "NPUH10010", "NPUH10010", "A PSP Title", "PP", false);
    install(&hdd, "NPUH10120", "NPUH10120", "No Program", "HG", false);
    install(&hdd, "NPEB00747_DLC", "NPEB00747", "Add-on", "GD", false);
    install(&hdd, "NPUA80001", "NPUA80001", "Something Else", "XX", true);
    install(&hdd, "NPEA00004", "NPUB30060", "Other Folder", "HG", true);
    let inventory = installed_ps3_titles(&hdd);
    assert!(inventory.skipped.is_empty(), "{:?}", inventory.skipped);
    assert!(!inventory.capped);
    assert_eq!(inventory.titles.len(), 10);
    assert_eq!(kind_in(&inventory, "NPEB00747"), InstalledPs3Kind::Game);
    assert_eq!(kind_in(&inventory, "BLES00001"), InstalledPs3Kind::Game);
    assert_eq!(
        kind_in(&inventory, "NP00PKGI3"),
        InstalledPs3Kind::HomebrewApp
    );
    let not = InstalledPs3Kind::NotStartable;
    assert_eq!(
        kind_in(&inventory, "NPEE00006"),
        not(NotStartableReason::Ps1Classic)
    );
    // A classic is not startable even when a program file is there.
    assert_eq!(
        kind_in(&inventory, "NPUD20001"),
        not(NotStartableReason::Ps2Classic)
    );
    assert_eq!(
        kind_in(&inventory, "NPUH10010"),
        not(NotStartableReason::PspTitle)
    );
    assert_eq!(
        kind_in(&inventory, "NPUH10120"),
        not(NotStartableReason::NoProgram)
    );
    assert_eq!(
        kind_in(&inventory, "NPEB00747_DLC"),
        InstalledPs3Kind::GameData
    );
    assert_eq!(
        kind_in(&inventory, "NPUA80001"),
        not(NotStartableReason::UnknownKind("XX".into()))
    );
    assert_eq!(
        kind_in(&inventory, "NPEA00004"),
        not(NotStartableReason::FolderNameDiffers)
    );
    // Title, serial, version and launch information are read for display.
    let game = inventory
        .titles
        .iter()
        .find(|title| title.folder_name() == "NPEB00747")
        .unwrap();
    assert_eq!(game.title_id, "NPEB00747");
    assert_eq!(game.title.as_deref(), Some("A Game"));
    assert_eq!(game.app_version.as_deref(), Some("01.03"));
    assert_eq!(game.category.as_deref(), Some("HG"));
    assert!(game.has_eboot);
    // The installer-neutral record the Library takes: identity is the
    // installer, the platform and the title ID, never the folder.
    let record = game.record().unwrap();
    assert_eq!(record.identity.installer.id(), "rpcs3");
    assert_eq!(record.identity.platform, "PS3");
    assert_eq!(record.identity.stable_id, "NPEB00747");
    assert_eq!(record.startable, Ok(()));
    let record_of = |folder: &str| {
        inventory
            .titles
            .iter()
            .find(|title| title.folder_name() == folder)
            .unwrap()
            .record()
    };
    assert!(record_of("NPEE00006").unwrap().startable.is_err());
    assert!(record_of("NPEB00747_DLC").is_none());
    // Only games and homebrew apps are startable; every reason is a sentence.
    for title in &inventory.titles {
        if let InstalledPs3Kind::NotStartable(reason) = &title.kind {
            assert!(reason.sentence().starts_with("Installed"), "{reason:?}");
            assert!(!title.kind.startable());
        }
    }
    assert_eq!(
        inventory
            .titles
            .iter()
            .filter(|title| title.kind.startable())
            .count(),
        3
    );
}

#[test]
fn folders_that_are_not_titles_are_skipped_by_rule_and_named() {
    let dir = tempfile::tempdir().unwrap();
    let hdd = dir.path().join("dev_hdd0");
    install(&hdd, "NPEB00747", "NPEB00747", "A Game", "HG", true);
    // RPCS3's own bookkeeping and a test folder: no PARAM.SFO.
    fs::create_dir_all(hdd.join("game").join("$locks")).unwrap();
    fs::create_dir_all(hdd.join("game").join("TEST12345").join("USRDIR")).unwrap();
    // A garbled PARAM.SFO, and one that states no title ID.
    let garbled = hdd.join("game").join("NPEB00001");
    fs::create_dir_all(&garbled).unwrap();
    fs::write(garbled.join("PARAM.SFO"), b"not an sfo").unwrap();
    let untitled = hdd.join("game").join("NPEB00002");
    fs::create_dir_all(&untitled).unwrap();
    fs::write(untitled.join("PARAM.SFO"), sfo(&[("CATEGORY", "HG")])).unwrap();
    // A folder with a PARAM.SFO whose name is not one to pass on.
    let odd = hdd.join("game").join("--help");
    fs::create_dir_all(&odd).unwrap();
    fs::write(odd.join("PARAM.SFO"), sfo(&[("TITLE_ID", "NPEB00003")])).unwrap();
    // A plain file beside the titles is ignored without a line.
    fs::write(hdd.join("game").join("notes.txt"), b"x").unwrap();
    let inventory = installed_ps3_titles(&hdd);
    assert_eq!(inventory.titles.len(), 1);
    assert_eq!(inventory.titles[0].title_id, "NPEB00747");
    let skipped = |name: &str| {
        inventory
            .skipped
            .iter()
            .find(|line| line.starts_with(&format!("{name}: ")))
            .unwrap_or_else(|| panic!("{name} has no line: {:?}", inventory.skipped))
            .clone()
    };
    assert!(skipped("$locks").contains("no PARAM.SFO"));
    assert!(skipped("TEST12345").contains("no PARAM.SFO"));
    assert!(skipped("NPEB00001").contains("could not be read"));
    assert!(skipped("NPEB00002").contains("does not state a title ID"));
    assert!(skipped("--help").contains("folder name"));
    assert_eq!(inventory.skipped.len(), 5, "{:?}", inventory.skipped);
    // What the Library is told: the folder was listed in full, and the
    // folders that are there but are not titles are named, not judged.
    let report = inventory.library_report(&hdd);
    assert_eq!(report.install_root, hdd.join("game"));
    assert!(report.listed && report.complete);
    assert!(report.not_judged.contains(&"NPEB00001".to_string()));
    assert_eq!(report.not_judged.len(), 5);
    // A folder that is not there was not listed: nothing is known.
    assert!(
        !installed_ps3_titles(&dir.path().join("absent"))
            .library_report(&dir.path().join("absent"))
            .listed
    );
    // No install folder at all is an empty inventory, not an error.
    assert_eq!(
        installed_ps3_titles(&dir.path().join("absent")),
        Ps3InstalledInventory::default()
    );
}

#[test]
fn links_inside_the_install_folder_are_refused_never_followed() {
    let dir = tempfile::tempdir().unwrap();
    let hdd = dir.path().join("dev_hdd0");
    let real = install(&hdd, "NPEB00747", "NPEB00747", "A Game", "HG", true);
    // A whole title folder that is a link.
    symlink(&real, hdd.join("game").join("NPEA00004")).unwrap();
    // A title whose PARAM.SFO is a link to a real one.
    let linked_sfo = hdd.join("game").join("NPEB00010");
    fs::create_dir_all(linked_sfo.join("USRDIR")).unwrap();
    symlink(real.join("PARAM.SFO"), linked_sfo.join("PARAM.SFO")).unwrap();
    // Titles whose program, or whose USRDIR, is a link.
    let linked_eboot = install(&hdd, "NPEB00011", "NPEB00011", "Linked", "HG", false);
    symlink(
        real.join("USRDIR").join("EBOOT.BIN"),
        linked_eboot.join("USRDIR").join("EBOOT.BIN"),
    )
    .unwrap();
    let linked_usrdir = install(&hdd, "NPEB00012", "NPEB00012", "Linked", "HG", false);
    fs::remove_dir(linked_usrdir.join("USRDIR")).unwrap();
    symlink(real.join("USRDIR"), linked_usrdir.join("USRDIR")).unwrap();
    let inventory = installed_ps3_titles(&hdd);
    let listed: Vec<String> = inventory
        .titles
        .iter()
        .map(InstalledPs3Title::folder_name)
        .collect();
    assert_eq!(listed, ["NPEB00011", "NPEB00012", "NPEB00747"]);
    assert!(
        inventory
            .skipped
            .iter()
            .any(|line| line.starts_with("NPEA00004: a link")),
        "{:?}",
        inventory.skipped
    );
    assert!(
        inventory
            .skipped
            .iter()
            .any(|line| line.starts_with("NPEB00010: its PARAM.SFO is a link")),
        "{:?}",
        inventory.skipped
    );
    for linked in ["NPEB00011", "NPEB00012"] {
        assert_eq!(
            kind_in(&inventory, linked),
            InstalledPs3Kind::NotStartable(NotStartableReason::NoProgram)
        );
        assert!(installed_ps3_entry_play_command(&native(), &hdd, linked).is_err());
    }
    assert!(installed_ps3_entry_play_command(&native(), &hdd, "NPEA00004").is_err());
    assert!(installed_ps3_entry_play_command(&native(), &hdd, "NPEB00010").is_err());
}

#[test]
fn the_listing_stops_at_the_folder_cap_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let hdd = dir.path().join("dev_hdd0");
    for number in 0..MAX_INSTALLED_PS3_FOLDERS + 3 {
        fs::create_dir_all(hdd.join("game").join(format!("FOLDER{number:05}"))).unwrap();
    }
    let inventory = installed_ps3_titles(&hdd);
    assert!(inventory.capped);
    assert!(inventory.titles.is_empty());
    assert_eq!(inventory.skipped.len(), MAX_INSTALLED_PS3_FOLDERS);
}

#[test]
fn play_starts_the_installed_program_and_rechecks_the_title_first() {
    let dir = tempfile::tempdir().unwrap();
    let hdd = dir.path().join("dev_hdd0");
    let game = install(&hdd, "NPEB00747", "NPEB00747", "A Game", "HG", true);
    let homebrew = install(&hdd, "NP00PKGI3", "NP00PKGI3", "An App", "CB", true);
    install(&hdd, "NPEE00006", "NPEE00006", "A PS1 Classic", "1P", false);
    install(&hdd, "NPEB00747_DLC", "NPEB00747", "Add-on", "GD", true);
    let command = installed_ps3_entry_play_command(&native(), &hdd, "NPEB00747").unwrap();
    assert_eq!(command.executable, PathBuf::from("/opt/rpcs3/rpcs3"));
    assert_eq!(
        command.arguments,
        vec![
            OsString::from("--no-gui"),
            game.join("USRDIR").join("EBOOT.BIN").into()
        ]
    );
    // A homebrew app's title ID is not four letters and five digits.
    let command = installed_ps3_entry_play_command(&native(), &hdd, "NP00PKGI3").unwrap();
    assert_eq!(
        command.arguments.last(),
        Some(&OsString::from(homebrew.join("USRDIR").join("EBOOT.BIN")))
    );
    // A Flatpak RPCS3 is shown nothing outside its own profile.
    let flatpak = Rpcs3LaunchBinding {
        executable: PathBuf::from("/usr/bin/flatpak"),
        installation: LaunchInstallation::flatpak("net.rpcs3.RPCS3").unwrap(),
    };
    let command = installed_ps3_entry_play_command(&flatpak, &hdd, "NPEB00747").unwrap();
    let text: Vec<String> = command
        .arguments
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    assert_eq!(text.first().map(String::as_str), Some("run"));
    assert_eq!(text[text.len() - 2], "--no-gui");
    assert!(
        !text
            .iter()
            .any(|argument| argument.starts_with("--filesystem="))
    );
    // What RPCS3 cannot start, and things that are not titles, are refused.
    let refusal = installed_ps3_entry_play_command(&native(), &hdd, "NPEE00006").unwrap_err();
    assert!(refusal.contains("PS1 Classic"), "{refusal}");
    for bad in [
        "NPUA80012",
        "../NPEB00747",
        "NPEB00747_DLC",
        "",
        "npeb00747",
    ] {
        assert!(
            installed_ps3_entry_play_command(&native(), &hdd, bad).is_err(),
            "{bad}"
        );
    }
    // The folder now holds another game's PARAM.SFO: refused by name.
    fs::write(
        game.join("PARAM.SFO"),
        sfo(&[("CATEGORY", "HG"), ("TITLE_ID", "NPUB30060")]),
    )
    .unwrap();
    let refusal = installed_ps3_entry_play_command(&native(), &hdd, "NPEB00747").unwrap_err();
    assert!(refusal.contains("NPUB30060"), "{refusal}");
    // Garbled, then the program removed, then the whole title removed.
    fs::write(game.join("PARAM.SFO"), b"not an sfo").unwrap();
    assert!(installed_ps3_entry_play_command(&native(), &hdd, "NPEB00747").is_err());
    fs::write(
        game.join("PARAM.SFO"),
        sfo(&[("CATEGORY", "HG"), ("TITLE_ID", "NPEB00747")]),
    )
    .unwrap();
    assert!(installed_ps3_entry_play_command(&native(), &hdd, "NPEB00747").is_ok());
    fs::remove_file(game.join("USRDIR").join("EBOOT.BIN")).unwrap();
    let refusal = installed_ps3_entry_play_command(&native(), &hdd, "NPEB00747").unwrap_err();
    assert!(refusal.contains("no program"), "{refusal}");
    fs::remove_dir_all(&game).unwrap();
    assert!(installed_ps3_entry_play_command(&native(), &hdd, "NPEB00747").is_err());
}

#[test]
fn a_custom_game_folder_comes_from_one_field_of_rpcs3s_own_vfs_file() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("rpcs3");
    fs::create_dir_all(&profile).unwrap();
    let default = Rpcs3HddLocation::Default(profile.join("dev_hdd0"));
    // No vfs.yml: the default folder.
    assert_eq!(rpcs3_dev_hdd0_location(&profile), default);
    let write = |text: &str| fs::write(profile.join("vfs.yml"), text).unwrap();
    // RPCS3's own defaults name the default folder.
    write(
        "$(EmulatorDir): \"\"\n/dev_hdd0/: $(EmulatorDir)dev_hdd0/\n/dev_hdd1/: $(EmulatorDir)dev_hdd1/\n",
    );
    assert_eq!(rpcs3_dev_hdd0_location(&profile), default);
    // A folder elsewhere, plain or quoted.
    write("/dev_hdd0/: /mnt/games/ps3/dev_hdd0/\n");
    assert_eq!(
        rpcs3_dev_hdd0_location(&profile),
        Rpcs3HddLocation::Custom(PathBuf::from("/mnt/games/ps3/dev_hdd0"))
    );
    write("/dev_flash/: /elsewhere/\n/dev_hdd0/: \"/mnt/my games/dev_hdd0\"\n");
    assert_eq!(
        rpcs3_dev_hdd0_location(&profile),
        Rpcs3HddLocation::Custom(PathBuf::from("/mnt/my games/dev_hdd0"))
    );
    // Relative to an emulator folder the same file names.
    write("$(EmulatorDir): /mnt/rpcs3/\n/dev_hdd0/: $(EmulatorDir)dev_hdd0/\n");
    assert_eq!(
        rpcs3_dev_hdd0_location(&profile),
        Rpcs3HddLocation::Custom(PathBuf::from("/mnt/rpcs3/dev_hdd0"))
    );
    // An empty value is RPCS3's default.
    write("/dev_hdd0/: \"\"\n");
    assert_eq!(rpcs3_dev_hdd0_location(&profile), default);
    // Anything that cannot be worked out is not guessed at.
    for text in [
        "/dev_hdd0/: $(HomeDir)dev_hdd0/\n",
        "/dev_hdd0/: games/dev_hdd0/\n",
        "/dev_hdd0/: /mnt/games/../other/dev_hdd0/\n",
        "$(EmulatorDir): relative/\n/dev_hdd0/: $(EmulatorDir)dev_hdd0/\n",
    ] {
        write(text);
        assert!(
            matches!(
                rpcs3_dev_hdd0_location(&profile),
                Rpcs3HddLocation::Unresolved(_)
            ),
            "{text}"
        );
    }
    // A vfs.yml that is a link is not read, and the default is not assumed.
    fs::remove_file(profile.join("vfs.yml")).unwrap();
    let elsewhere = dir.path().join("elsewhere.yml");
    fs::write(&elsewhere, "/dev_hdd0/: /mnt/games/ps3/dev_hdd0/\n").unwrap();
    symlink(&elsewhere, profile.join("vfs.yml")).unwrap();
    assert!(matches!(
        rpcs3_dev_hdd0_location(&profile),
        Rpcs3HddLocation::Unresolved(_)
    ));
    // The second place RPCS3 keeps the file.
    fs::remove_file(profile.join("vfs.yml")).unwrap();
    fs::create_dir_all(profile.join("config")).unwrap();
    fs::write(
        profile.join("config").join("vfs.yml"),
        "/dev_hdd0/: /mnt/games/ps3/dev_hdd0/\n",
    )
    .unwrap();
    assert_eq!(
        rpcs3_dev_hdd0_location(&profile),
        Rpcs3HddLocation::Custom(PathBuf::from("/mnt/games/ps3/dev_hdd0"))
    );
}

fn roots(home: &Path) -> Rpcs3ProfileDiscoveryRoots {
    Rpcs3ProfileDiscoveryRoots {
        home: home.to_path_buf(),
        xdg_config_home: home.join(".config"),
        xdg_data_home: home.join(".local/share"),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: BTreeMap::new(),
        appimage_directory: None,
        selected_executable: None,
        path_override: Some(vec![home.join("bin")]),
    }
}

fn executable(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"program").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn native_flatpak_and_custom_locations_are_all_found_without_writing_anything() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let app_id = crate::launch::installation_known::RPCS3.flatpak_ids[0];
    // A native RPCS3 with its profile, and games installed outside EmuWiz.
    executable(&home.join("bin/rpcs3"));
    let native_profile = home.join(".config/rpcs3");
    fs::create_dir_all(&native_profile).unwrap();
    fs::write(native_profile.join("config.yml"), b"Core:\n").unwrap();
    let native_hdd = native_profile.join("dev_hdd0");
    install(&native_hdd, "NPEB00747", "NPEB00747", "A Game", "HG", true);
    install(
        &native_hdd,
        "NPEE00006",
        "NPEE00006",
        "A Classic",
        "1P",
        false,
    );
    fs::create_dir_all(native_hdd.join("game").join("$locks")).unwrap();
    // A Flatpak RPCS3 whose own vfs.yml names a folder elsewhere.
    executable(&home.join("bin/flatpak"));
    let flatpak_profile = home.join(".var/app").join(app_id).join("config/rpcs3");
    fs::create_dir_all(&flatpak_profile).unwrap();
    fs::write(flatpak_profile.join("config.yml"), b"Core:\n").unwrap();
    let metadata = home
        .join(".local/share/flatpak/app")
        .join(app_id)
        .join("current/active/metadata");
    fs::create_dir_all(metadata.parent().unwrap()).unwrap();
    fs::write(&metadata, b"[Application]\n").unwrap();
    let custom_hdd = dir.path().join("big disk/dev_hdd0");
    install(
        &custom_hdd,
        "NPUB30196",
        "NPUB30196",
        "Elsewhere",
        "HG",
        true,
    );
    fs::write(
        flatpak_profile.join("vfs.yml"),
        format!("/dev_hdd0/: {}/\n", custom_hdd.display()),
    )
    .unwrap();
    // The default folder of that profile is NOT what RPCS3 uses.
    install(
        &flatpak_profile.join("dev_hdd0"),
        "NPEB00001",
        "NPEB00001",
        "Not Used",
        "HG",
        true,
    );

    let before = snapshot(dir.path());
    let scan = scan_rpcs3_installed(&roots(&home));
    assert_eq!(snapshot(dir.path()), before, "the scan changed a file");

    let native_found = scan
        .profiles
        .iter()
        .find(|profile| profile.dev_hdd0.as_deref() == Some(native_hdd.as_path()))
        .expect("the native profile is listed");
    assert!(!native_found.custom_location);
    assert_eq!(native_found.label(), "RPCS3");
    assert_eq!(
        native_found.binding.as_ref().unwrap().executable,
        home.join("bin/rpcs3")
    );
    assert_eq!(native_found.inventory.titles.len(), 2);
    assert_eq!(native_found.inventory.skipped.len(), 1);
    let flatpak_found = scan
        .profiles
        .iter()
        .find(|profile| profile.dev_hdd0.as_deref() == Some(custom_hdd.as_path()))
        .expect("the custom folder is listed");
    assert!(flatpak_found.custom_location);
    assert_eq!(flatpak_found.label(), "RPCS3 (Flatpak), custom game folder");
    assert!(flatpak_found.binding.is_ok(), "{:?}", flatpak_found.binding);
    assert_eq!(flatpak_found.inventory.titles.len(), 1);
    // One listing per game folder, and the unused default is not listed.
    assert_eq!(scan.profiles.len(), 2, "{:?}", scan.profiles);
    assert!(scan.startable("NPEB00001").is_none());
    // A game is found in whichever profile has it; a classic is not startable.
    let (profile, title) = scan.startable("NPUB30196").unwrap();
    assert_eq!(profile.dev_hdd0.as_deref(), Some(custom_hdd.as_path()));
    assert_eq!(title.title.as_deref(), Some("Elsewhere"));
    assert!(scan.startable("NPEB00747").is_some());
    assert!(scan.startable("NPEE00006").is_none());
}

#[test]
fn a_profile_without_a_usable_rpcs3_is_still_listed_but_offers_nothing_to_start() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let profile = home.join(".config/rpcs3");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("config.yml"), b"Core:\n").unwrap();
    install(
        &profile.join("dev_hdd0"),
        "NPEB00747",
        "NPEB00747",
        "A Game",
        "HG",
        true,
    );
    let scan = scan_rpcs3_installed(&roots(&home));
    assert_eq!(scan.profiles.len(), 1);
    assert!(scan.profiles[0].binding.is_err());
    assert_eq!(scan.profiles[0].inventory.titles.len(), 1);
    assert!(scan.startable("NPEB00747").is_none());
    // No RPCS3 profile at all: nothing, not an error.
    assert!(
        scan_rpcs3_installed(&roots(&dir.path().join("nobody")))
            .profiles
            .is_empty()
    );
}

#[test]
fn a_game_folder_whose_storage_is_not_answering_is_not_read_and_counts_as_not_listed() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let profile = home.join(".config/rpcs3");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("config.yml"), b"Core:\n").unwrap();
    install(
        &profile.join("dev_hdd0"),
        "NPEB00747",
        "NPEB00747",
        "A Game",
        "HG",
        true,
    );
    let asked = std::cell::RefCell::new(Vec::new());
    let refuse = |folder: &Path| {
        asked.borrow_mut().push(folder.to_path_buf());
        None
    };
    let scan = scan_rpcs3_installed_gated(&roots(&home), &refuse);
    assert_eq!(asked.borrow().as_slice(), [profile.join("dev_hdd0/game")]);
    assert_eq!(scan.profiles.len(), 1);
    let found = &scan.profiles[0];
    assert!(!found.inventory.listed, "a refused folder was read");
    assert!(found.inventory.titles.is_empty());
    let report = found
        .inventory
        .library_report(found.dev_hdd0.as_deref().unwrap());
    // Not listed: the Library keeps what it knew, as could not be checked.
    assert!(!report.listed);
    assert!(found.note.as_deref().unwrap().contains("not answering"));
    // Admitted, the same folder is read as before.
    let scan = scan_rpcs3_installed_gated(&roots(&home), &|_| Some(Box::new(())));
    assert!(scan.profiles[0].inventory.listed);
    assert_eq!(scan.profiles[0].inventory.titles.len(), 1);
}

/// Every path under `root` with its kind, size and modification time.
fn snapshot(root: &Path) -> Vec<(PathBuf, bool, u64, std::time::SystemTime)> {
    let mut out = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(&folder).unwrap().flatten() {
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            if metadata.is_dir() {
                pending.push(path.clone());
            }
            out.push((
                path,
                metadata.is_dir(),
                metadata.len(),
                metadata.modified().unwrap(),
            ));
        }
    }
    out.sort();
    out
}

#[test]
fn an_installed_game_and_its_library_package_are_one_entry() {
    use crate::ps3_packages::{LicenceNeed, PackageClass, PackageFact, group_packages};
    let dir = tempfile::tempdir().unwrap();
    let hdd = dir.path().join("dev_hdd0");
    install(&hdd, "NPEB00747", "NPEB00747", "A Game", "HG", true);
    install(&hdd, "NPEB00747_DLC", "NPEB00747", "Add-on", "GD", false);
    install(&hdd, "NPUB30196", "NPUB30196", "Only Installed", "HG", true);
    // Game data whose game is not installed.
    install(
        &hdd,
        "BLES00001",
        "BLES00001",
        "Disc Game Update",
        "GD",
        true,
    );
    let inventory = installed_ps3_titles(&hdd);
    // The Library has a package group for the first game (its game package
    // and an update), and one for a game that is not installed.
    let fact = |name: &str, title_id: &str, class| PackageFact {
        path: PathBuf::from("/games/ps3").join(name),
        content_id: format!("EP0101-{title_id}_00-0000000000000001"),
        title_id: Some(title_id.into()),
        class,
        licence_need: LicenceNeed::NotNeeded,
        licence: None,
        size: 1000,
        content_size: 900,
    };
    let (groups, ungrouped) = group_packages(vec![
        fact("A Game.pkg", "NPEB00747", PackageClass::Game),
        fact("A Game update.pkg", "NPEB00747", PackageClass::GameData),
        fact("Not Installed.pkg", "NPEA00004", PackageClass::Game),
    ]);
    assert!(ungrouped.is_empty());
    // One Library entry per group: its game package.
    let library: BTreeMap<String, Vec<PathBuf>> = groups
        .iter()
        .map(|group| (group.title_id.clone(), vec![group.games[0].path.clone()]))
        .collect();
    let entries = join_installed_with_library(&inventory, &library);
    let shown: Vec<(&str, usize, usize)> = entries
        .iter()
        .map(|entry| {
            (
                entry.title.title_id.as_str(),
                entry.data.len(),
                entry.library_rows.len(),
            )
        })
        .collect();
    // Three entries for four folders: the add-on is listed under its game,
    // the game the Library already has carries that Library entry, and the
    // game with no package is still listed.
    assert_eq!(
        shown,
        [
            ("BLES00001", 0, 0),
            ("NPEB00747", 1, 1),
            ("NPUB30196", 0, 0)
        ]
    );
    assert_eq!(entries[0].title.kind, InstalledPs3Kind::GameData);
    assert_eq!(entries[1].title.kind, InstalledPs3Kind::Game);
    assert_eq!(
        entries[1].library_rows,
        [PathBuf::from("/games/ps3/A Game.pkg")]
    );
    assert_eq!(entries[1].data[0].folder_name(), "NPEB00747_DLC");
    // Every title ID appears once.
    let mut ids: Vec<&str> = entries
        .iter()
        .map(|entry| entry.title.title_id.as_str())
        .collect();
    ids.dedup();
    assert_eq!(ids.len(), entries.len());
}

#[test]
fn an_io_error_part_way_through_the_listing_makes_the_inventory_incomplete() {
    let dir = tempfile::tempdir().unwrap();
    let hdd = dir.path().join("dev_hdd0");
    fs::create_dir_all(hdd.join("game").join("FOLDER00001")).unwrap();
    let listing = fs::read_dir(hdd.join("game"))
        .unwrap()
        .chain(std::iter::once(Err(std::io::Error::other("read failed"))));
    let inventory = installed_ps3_titles_from(&hdd, listing);
    assert!(inventory.listed);
    assert!(inventory.capped, "a partial listing is not a complete one");
    let report = inventory.library_report(&hdd);
    assert!(report.listed && !report.complete);
    // A complete listing is still complete.
    let whole = installed_ps3_titles(&hdd);
    assert!(whole.library_report(&hdd).complete);
}

#[test]
fn a_native_profile_plays_with_an_appimage_kept_in_a_home_folder_and_the_flatpak_coexists() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let app_id = crate::launch::installation_known::RPCS3.flatpak_ids[0];
    // The owner's layout: no native binary on PATH, the profile at ~/.config/rpcs3,
    // a versioned AppImage in ~/RPCS3-AppImage, and a Flatpak RPCS3 with its own profile.
    let appimage = home.join("RPCS3-AppImage/rpcs3-v0.0.41-19558-dc06cac0_linux64.AppImage");
    executable(&appimage);
    let native_profile = home.join(".config/rpcs3");
    fs::create_dir_all(&native_profile).unwrap();
    fs::write(native_profile.join("config.yml"), b"Core:\n").unwrap();
    install(
        &native_profile.join("dev_hdd0"),
        "NPEB00526",
        "NPEB00526",
        "Altered Beast",
        "HG",
        true,
    );
    executable(&home.join("bin/flatpak"));
    let flatpak_profile = home.join(".var/app").join(app_id).join("config/rpcs3");
    fs::create_dir_all(&flatpak_profile).unwrap();
    fs::write(flatpak_profile.join("config.yml"), b"Core:\n").unwrap();
    install(
        &flatpak_profile.join("dev_hdd0"),
        "NPEB00342",
        "NPEB00342",
        "Resident Evil 4",
        "HG",
        true,
    );
    let metadata = home
        .join(".local/share/flatpak/app")
        .join(app_id)
        .join("current/active/metadata");
    fs::create_dir_all(metadata.parent().unwrap()).unwrap();
    fs::write(&metadata, b"[Application]\n").unwrap();

    let scan = scan_rpcs3_installed(&roots(&home));
    let native = scan
        .profiles
        .iter()
        .find(|p| p.dev_hdd0.as_deref() == Some(native_profile.join("dev_hdd0").as_path()))
        .expect("native profile listed");
    let binding = native
        .binding
        .as_ref()
        .expect("the AppImage launches the native profile");
    assert_eq!(binding.executable, appimage);
    let flatpak = scan
        .profiles
        .iter()
        .find(|p| p.dev_hdd0.as_deref() == Some(flatpak_profile.join("dev_hdd0").as_path()))
        .expect("flatpak profile listed");
    assert!(
        flatpak.binding.is_ok(),
        "the Flatpak keeps working beside it"
    );
}

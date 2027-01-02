use super::*;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

/// A scratch machine: `home/` with a Flatpak Ryujinx, `store/` with the real
/// games, `library/switch/` with the library rows.
struct Machine {
    _dir: tempfile::TempDir,
    root: PathBuf,
    roots: Roots,
}

fn machine(flatpak: bool) -> Machine {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for folder in ["home", "bin", "store", "library/switch", "system"] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    if flatpak {
        let deployed = root
            .join("home/.local/share/flatpak/app")
            .join(FLATPAK_APP_ID)
            .join("current/active");
        fs::create_dir_all(&deployed).unwrap();
        fs::write(deployed.join("metadata"), "[Application]\n").unwrap();
        let program = root.join("bin/flatpak");
        fs::write(&program, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let roots = Roots {
        known: KnownInstallRoots {
            home: root.join("home"),
            user_data: root.join("home/.local/share"),
            system_data: root.join("system"),
            path_dirs: vec![root.join("bin")],
        },
        config_home: root.join("home/.config"),
    };
    Machine {
        _dir: dir,
        root,
        roots,
    }
}

impl Machine {
    fn profile(&self) -> PathBuf {
        self.root
            .join("home/.var/app")
            .join(FLATPAK_APP_ID)
            .join("config/Ryujinx")
    }

    fn install_keys(&self) -> PathBuf {
        let keys = self.profile().join(KEYS_FILE);
        fs::create_dir_all(keys.parent().unwrap()).unwrap();
        fs::write(&keys, b"not a real key").unwrap();
        keys
    }

    fn game(&self, name: &str) -> PathBuf {
        let path = self.root.join("store").join(name);
        fs::write(&path, b"a Switch game EmuWiz never looks inside").unwrap();
        path
    }
}

/// The owner's machine: Ryujinx is installed as `app.ryujinx.Ryujinx`, which
/// EmuWiz did not know, so it said Ryujinx was not installed.
#[test]
fn the_newer_flatpak_name_is_the_same_emulator_with_its_own_profile() {
    let m = machine(false);
    let deployed = m
        .root
        .join("home/.local/share/flatpak/app/app.ryujinx.Ryujinx/current/active");
    fs::create_dir_all(&deployed).unwrap();
    fs::write(deployed.join("metadata"), "[Application]\n").unwrap();
    let program = m.root.join("bin/flatpak");
    fs::write(&program, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let found = discover(&m.roots).unwrap();
    assert_eq!(
        found.installation,
        LaunchInstallation::Flatpak {
            app_id: "app.ryujinx.Ryujinx".into()
        }
    );
    assert_eq!(
        found.profile,
        m.root
            .join("home/.var/app/app.ryujinx.Ryujinx/config/Ryujinx")
    );
    assert_eq!(
        crate::emulator_lifecycle::flatpak_emulator_id("app.ryujinx.Ryujinx"),
        Some("Ryujinx")
    );
}

/// A Flatpak EmuWiz learned of later never takes the place of the Ryujinx a
/// player already plays with: that one keeps its own folder and saves.
#[test]
fn the_newer_flatpak_name_never_replaces_the_ryujinx_in_use() {
    let installs: [fn(&Machine) -> PathBuf; 2] = [
        |m| m.root.join("home/Applications/Ryujinx.AppImage"),
        |m| m.root.join("bin").join(NATIVE_NAMES[0]),
    ];
    for place in installs {
        // `machine(true)` has the Flatpak program; its Ryujinx is renamed.
        let m = machine(true);
        let apps = m.root.join("home/.local/share/flatpak/app");
        fs::rename(apps.join(FLATPAK_APP_ID), apps.join("app.ryujinx.Ryujinx")).unwrap();
        let alone = discover(&m.roots).unwrap();
        assert!(matches!(
            alone.installation,
            LaunchInstallation::Flatpak { .. }
        ));
        let in_use = place(&m);
        fs::create_dir_all(in_use.parent().unwrap()).unwrap();
        fs::write(&in_use, b"\x7fELF\x02\x01\x01\x00AI\x02 Ryujinx").unwrap();
        fs::set_permissions(&in_use, fs::Permissions::from_mode(0o755)).unwrap();
        let found = discover(&m.roots).unwrap();
        assert_eq!(found.executable, in_use);
        assert_eq!(found.profile, m.root.join("home/.config/Ryujinx"));
        // The one EmuWiz always knew stays first, as it was.
        fs::create_dir_all(apps.join(FLATPAK_APP_ID)).unwrap();
        fs::rename(
            apps.join("app.ryujinx.Ryujinx/current"),
            apps.join(FLATPAK_APP_ID).join("current"),
        )
        .unwrap();
        assert_eq!(
            discover(&m.roots).unwrap().installation,
            LaunchInstallation::Flatpak {
                app_id: FLATPAK_APP_ID.into()
            }
        );
    }
}

/// Name, size and modification time of everything in `folder`.
fn listing(folder: &Path) -> Vec<(OsString, u64, std::time::SystemTime)> {
    let mut entries: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .flatten()
        .map(|entry| {
            let metadata = fs::symlink_metadata(entry.path()).unwrap();
            (
                entry.file_name(),
                metadata.len(),
                metadata.modified().unwrap(),
            )
        })
        .collect();
    entries.sort();
    entries
}

#[test]
fn a_game_in_the_library_is_handed_to_ryujinx_where_it_is_read_only() {
    let machine = machine(true);
    machine.install_keys();
    let game = machine.game("Game.xci");
    let before = listing(&machine.root.join("store"));
    let offered = offer(&game, &machine.roots).unwrap();
    assert!(!offered.game.content.linked());
    let command = recheck(&offered, &machine.roots).unwrap();
    assert_eq!(command.executable, machine.root.join("bin/flatpak"));
    let mut grant = OsString::from("--filesystem=");
    grant.push(game.as_os_str());
    grant.push(":ro");
    assert_eq!(
        command.arguments,
        vec![
            OsString::from("run"),
            grant,
            OsString::from(FLATPAK_APP_ID),
            game.clone().into_os_string(),
        ]
    );
    assert_eq!(listing(&machine.root.join("store")), before);
}

#[test]
fn a_linked_file_and_a_game_in_a_linked_folder_are_handed_over_as_the_real_file() {
    let machine = machine(true);
    machine.install_keys();
    let real = machine.game("Real Name.nsp");
    // A link to the file itself.
    let file_link = machine.root.join("library/switch/My Game.nsp");
    symlink(&real, &file_link).unwrap();
    // A whole linked folder with the game inside it.
    let folder_link = machine.root.join("library/linked");
    symlink(machine.root.join("store"), &folder_link).unwrap();
    let before = listing(&machine.root.join("store"));
    for row in [file_link, folder_link.join("Real Name.nsp")] {
        let offered = offer(&row, &machine.roots).unwrap();
        assert!(offered.game.content.linked(), "{}", row.display());
        assert_eq!(offered.game.content.real, real);
        let command = recheck(&offered, &machine.roots).unwrap();
        // The emulator is given the real file, and a Flatpak sees only it.
        assert_eq!(command.arguments.last().unwrap(), real.as_os_str());
        let grants: Vec<_> = command
            .arguments
            .iter()
            .filter(|argument| argument.to_string_lossy().starts_with("--filesystem="))
            .collect();
        assert_eq!(grants.len(), 1);
        assert_eq!(
            grants[0].to_string_lossy(),
            format!("--filesystem={}:ro", real.display())
        );
    }
    assert_eq!(listing(&machine.root.join("store")), before);
}

#[test]
fn a_link_that_leads_nowhere_is_refused_with_a_reason_and_nothing_is_written() {
    let machine = machine(true);
    machine.install_keys();
    let link = machine.root.join("library/switch/Gone.xci");
    symlink(machine.root.join("store/not-there.xci"), &link).unwrap();
    let library = listing(&machine.root.join("library/switch"));
    let store = listing(&machine.root.join("store"));
    let Err(Refusal::Game(reason)) = offer(&link, &machine.roots) else {
        panic!("a broken link must be refused as a game problem");
    };
    assert!(!reason.trim().is_empty());
    assert_eq!(listing(&machine.root.join("library/switch")), library);
    assert_eq!(listing(&machine.root.join("store")), store);
}

#[test]
fn a_link_that_leads_elsewhere_after_the_offer_is_refused_at_the_start() {
    let machine = machine(true);
    machine.install_keys();
    let first = machine.game("First.xci");
    let second = machine.game("Second.xci");
    let link = machine.root.join("library/switch/Game.xci");
    symlink(&first, &link).unwrap();
    let offered = offer(&link, &machine.roots).unwrap();
    assert!(recheck(&offered, &machine.roots).is_ok());
    fs::remove_file(&link).unwrap();
    symlink(&second, &link).unwrap();
    let refusal = recheck(&offered, &machine.roots).unwrap_err();
    assert!(refusal.contains("leads somewhere else"), "{refusal}");
}

#[test]
fn a_game_file_replaced_after_the_offer_is_refused_at_the_start() {
    let machine = machine(true);
    machine.install_keys();
    let game = machine.game("Game.xci");
    let offered = offer(&game, &machine.roots).unwrap();
    fs::remove_file(&game).unwrap();
    fs::write(&game, b"a different file under the same name, longer").unwrap();
    let refusal = recheck(&offered, &machine.roots).unwrap_err();
    assert!(
        refusal.contains("changed after it was checked"),
        "{refusal}"
    );
}

#[test]
fn a_never_started_ryujinx_is_found_and_asks_for_keys_in_plain_words() {
    let machine = machine(true);
    let game = machine.game("Game.xci");
    // No profile folder exists at all: the ordinary state after installing.
    assert!(!machine.profile().exists());
    let Err(refusal) = offer(&game, &machine.roots) else {
        panic!("Play must not be offered without keys");
    };
    let Refusal::KeysMissing(installation) = &refusal else {
        panic!("expected the keys to be the reason: {refusal:?}");
    };
    let explanation = refusal.explanation();
    assert!(
        explanation.contains("Actions > Install Keys"),
        "{explanation}"
    );
    assert!(
        explanation.contains("never reads your keys"),
        "{explanation}"
    );
    // Ryujinx can be opened by itself to set it up: no game, no grant.
    let setup = command(installation, None).unwrap();
    assert_eq!(
        setup.arguments,
        vec![OsString::from("run"), OsString::from(FLATPAK_APP_ID)]
    );
    // EmuWiz made nothing in the profile.
    assert!(!machine.profile().exists());
}

#[test]
fn keys_are_checked_by_presence_only_and_never_opened() {
    let machine = machine(true);
    let game = machine.game("Game.xci");
    let keys = machine.install_keys();
    // Unreadable to everyone: only its existence can be established.
    fs::set_permissions(&keys, fs::Permissions::from_mode(0o000)).unwrap();
    let accessed = fs::metadata(&keys).unwrap().accessed().unwrap();
    let offered = offer(&game, &machine.roots).unwrap();
    assert!(offered.installation.keys_present());
    assert_eq!(offered.installation.keys_path(), keys);
    assert_eq!(fs::metadata(&keys).unwrap().accessed().unwrap(), accessed);
    // An empty file is not keys.
    fs::set_permissions(&keys, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&keys, b"").unwrap();
    assert!(matches!(
        offer(&game, &machine.roots),
        Err(Refusal::KeysMissing(_))
    ));
}

#[test]
fn a_machine_without_ryujinx_says_so() {
    let machine = machine(false);
    let game = machine.game("Game.xci");
    let Err(Refusal::NotInstalled(reason)) = offer(&game, &machine.roots) else {
        panic!("no Ryujinx must be the reason");
    };
    assert!(reason.contains("not installed"), "{reason}");
}

#[test]
fn a_program_on_the_path_uses_the_ordinary_profile_and_gets_the_file_directly() {
    let machine = machine(false);
    let program = machine.root.join("bin/Ryujinx");
    fs::write(&program, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let keys = machine.root.join("home/.config/Ryujinx").join(KEYS_FILE);
    fs::create_dir_all(keys.parent().unwrap()).unwrap();
    fs::write(&keys, b"not a real key").unwrap();
    let game = machine.game("Game.nsp");
    let offered = offer(&game, &machine.roots).unwrap();
    let command = recheck(&offered, &machine.roots).unwrap();
    assert_eq!(command.executable, program);
    assert_eq!(command.arguments, vec![game.into_os_string()]);
}

#[test]
fn only_game_files_are_accepted() {
    let machine = machine(true);
    machine.install_keys();
    for name in ["Game.nca", "Game.zip", "Game"] {
        let path = machine.game(name);
        assert!(
            matches!(offer(&path, &machine.roots), Err(Refusal::Game(_))),
            "{name}"
        );
    }
    let folder = machine.root.join("store/Folder.xci");
    fs::create_dir(&folder).unwrap();
    assert!(matches!(
        offer(&folder, &machine.roots),
        Err(Refusal::Game(_))
    ));
    assert!(is_game_path(Path::new("/games/A.XCI")));
    assert!(is_game_path(Path::new("/games/a.Nsp")));
}

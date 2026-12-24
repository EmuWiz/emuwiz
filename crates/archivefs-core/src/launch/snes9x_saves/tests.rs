use super::*;
use std::os::unix::fs::PermissionsExt;

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    rom: PathBuf,
    roots: Snes9xSaveRoots,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let games = root.join("games");
        fs::create_dir_all(&games).unwrap();
        let rom = games.join("Game (USA).sfc");
        fs::write(&rom, b"synthetic-snes-rom").unwrap();
        fs::create_dir_all(root.join("user-config/snes9x")).unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();
        let roots = Snes9xSaveRoots {
            data_dir: root.join("data"),
            user_config_home: Some(root.join("user-config")),
            backup_settings: root.join("emuwiz-config/save-backups.json"),
            home: Some(root.join("home")),
        };
        Self {
            _temp: temp,
            root,
            rom,
            roots,
        }
    }

    fn exe(&self, name: &str) -> PathBuf {
        self.root.join("bin").join(name)
    }

    fn games(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.rom.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

fn private_config(saves: &Snes9xSaves, name: &str) -> String {
    let (key, value) = &saves.environment[0];
    assert_eq!(key, "XDG_CONFIG_HOME");
    fs::read_to_string(PathBuf::from(value).join("snes9x").join(name)).unwrap()
}

#[test]
fn gtk_folders_all_point_at_the_games_save_folder_and_the_user_keeps_their_settings() {
    let f = Fixture::new();
    let user = f.root.join("user-config/snes9x/snes9x.conf");
    let original = "[Joypad 0]\nb0 = Keyboard x\n\n[Files]\nSRAMDirectory = \nLastDirectory = /games\n\n[Display]\nFullscreen = true\n";
    fs::write(&user, original).unwrap();

    let saves = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .expect("GTK needs a private config");

    let config = private_config(&saves, "snes9x.conf");
    let folder = saves.save_dir.to_str().unwrap();
    for key in [
        "SRAMDirectory",
        "SaveStateDirectory",
        "CheatDirectory",
        "PatchDirectory",
        "ExportDirectory",
    ] {
        assert!(
            config.contains(&format!("{key}=\"{folder}\"")),
            "{key}: {config}"
        );
    }
    assert_eq!(config.matches("[Files]").count(), 1, "{config}");
    assert!(!config.contains("LastDirectory"), "{config}");
    assert!(
        config.contains("b0 = Keyboard x"),
        "controls kept: {config}"
    );
    assert!(
        config.contains("Fullscreen = true"),
        "display kept: {config}"
    );
    assert_eq!(
        fs::read_to_string(&user).unwrap(),
        original,
        "user config untouched"
    );
    assert!(
        saves
            .save_dir
            .starts_with(f.roots.data_dir.join("snes9x-saves"))
    );
    let mode = fs::metadata(&saves.save_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
}

#[test]
fn qt_uses_custom_locations_for_every_folder() {
    let f = Fixture::new();
    fs::write(
        f.root.join("user-config/snes9x/snes9x-qt.conf"),
        "[Files]\nSRAMLocation=ROMDirectory\n[Sound]\nMute=false\n",
    )
    .unwrap();
    let saves = prepare_snes9x_saves(&f.exe("snes9x-qt"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .unwrap();
    let config = private_config(&saves, "snes9x-qt.conf");
    assert!(!config.contains("ROMDirectory"), "{config}");
    let folder = saves.save_dir.to_str().unwrap();
    for kind in ["SRAM", "State", "Cheat", "Patch", "Export"] {
        assert!(
            config.contains(&format!("{kind}Location=Custom")),
            "{config}"
        );
        assert!(
            config.contains(&format!("{kind}Folder=\"{folder}\"")),
            "{config}"
        );
    }
    assert!(config.contains("Mute=false"), "{config}");
}

#[test]
fn a_portable_qt_copy_is_refused_rather_than_writing_beside_the_game() {
    let f = Fixture::new();
    fs::write(f.exe("snes9x-qt.conf"), "").unwrap();
    let error =
        prepare_snes9x_saves(&f.exe("snes9x-qt"), &f.rom, "snes:abc", &f.roots).unwrap_err();
    assert!(error.contains("Nothing was started"), "{error}");
}

#[test]
fn the_unix_port_needs_nothing_and_nothing_is_created() {
    let f = Fixture::new();
    assert_eq!(
        prepare_snes9x_saves(&f.exe("snes9x"), &f.rom, "snes:abc", &f.roots),
        Ok(None)
    );
    assert!(!f.roots.data_dir.exists());
}

#[test]
fn each_game_has_its_own_save_folder_and_a_missing_user_config_is_fine() {
    let f = Fixture::new();
    let a = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:a", &f.roots)
        .unwrap()
        .unwrap();
    let b = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:b", &f.roots)
        .unwrap()
        .unwrap();
    assert_ne!(a.save_dir, b.save_dir);
    assert!(private_config(&a, "snes9x.conf").contains("SRAMDirectory="));
}

#[test]
fn a_save_beside_the_game_is_copied_in_once_and_never_changed() {
    let f = Fixture::new();
    let beside = f.rom.with_extension("srm");
    fs::write(&beside, b"old progress").unwrap();
    let saves = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .unwrap();
    let copy = saves.save_dir.join("Game (USA).srm");
    assert_eq!(fs::read(&copy).unwrap(), b"old progress");

    // Newer progress in EmuWiz's folder is never replaced by the old file.
    fs::write(&copy, b"new progress").unwrap();
    prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots).unwrap();
    assert_eq!(fs::read(&copy).unwrap(), b"new progress");
    assert_eq!(fs::read(&beside).unwrap(), b"old progress");
}

#[test]
fn a_symlinked_save_beside_the_game_is_not_followed() {
    let f = Fixture::new();
    let elsewhere = f.root.join("elsewhere.srm");
    fs::write(&elsewhere, b"not this").unwrap();
    std::os::unix::fs::symlink(&elsewhere, f.rom.with_extension("srm")).unwrap();
    let saves = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .unwrap();
    assert!(!saves.save_dir.join("Game (USA).srm").exists());
}

#[test]
fn an_awkward_save_folder_is_refused() {
    assert!(config_value(Path::new("/data/a,b")).is_err());
    assert!(config_value(Path::new("/data/a#b")).is_err());
    assert!(config_value(Path::new("/data/a\"b")).is_err());
    assert_eq!(
        config_value(Path::new("/data/My Saves")).unwrap(),
        "/data/My Saves"
    );
}

/// End to end: a fake snes9x-gtk that writes its battery save wherever its
/// config says leaves the game folder exactly as it was.
#[test]
fn a_launched_gtk_snes9x_writes_its_save_into_emuwiz_not_beside_the_game() {
    let f = Fixture::new();
    let exe = f.exe("snes9x-gtk");
    let body = "#!/bin/sh\n\
        dir=$(sed -n 's/^SRAMDirectory=\"\\(.*\\)\"$/\\1/p' \"$XDG_CONFIG_HOME/snes9x/snes9x.conf\")\n\
        [ -n \"$dir\" ] || dir=$(dirname \"$1\")\n\
        name=$(basename \"$1\" .sfc)\n\
        printf saved > \"$dir/$name.srm\"\n";
    // Written by a separate process so no descriptor of ours is open on it
    // when it is executed (ETXTBSY).
    let status = std::process::Command::new("sh")
        .args([
            "-c",
            "printf '%s' \"$1\" > \"$2\" && chmod 700 \"$2\"",
            "sh",
            body,
        ])
        .arg(&exe)
        .status()
        .unwrap();
    assert!(status.success());
    let before = f.games();
    let command = PreparedProcessCommand {
        executable: exe,
        arguments: vec![f.rom.clone().into_os_string()],
        working_directory: None,
    };
    let mut process =
        crate::launch::snes9x_execution::spawn_snes9x_with(&command, "snes:abc", &f.roots).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while process.poll().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "fake Snes9x never exited"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(f.games(), before, "nothing new beside the game");
    let digest: String = Sha256::digest(b"snes:abc")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let save = f
        .roots
        .data_dir
        .join("snes9x-saves")
        .join(digest)
        .join("Game (USA).srm");
    assert_eq!(fs::read(save).unwrap(), b"saved");
}

use crate::launch::process_spawn::PreparedProcessCommand;

fn seeded(f: &Fixture) -> (PathBuf, PathBuf) {
    let beside = f.rom.with_extension("srm");
    fs::write(&beside, b"v1").unwrap();
    let saves = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .unwrap();
    (beside, saves.save_dir.join("Game (USA).srm"))
}

#[test]
fn a_changed_save_beside_the_game_is_offered_never_copied_silently() {
    let f = Fixture::new();
    let (beside, inside) = seeded(&f);
    assert_eq!(outside_save_change(&f.rom, "snes:abc", &f.roots), None);

    // Snes9x played on its own: the file beside the game moves on.
    fs::write(&beside, b"v2 outside").unwrap();
    fs::write(&inside, b"v2 inside").unwrap();
    // Launching does not copy it over EmuWiz's save.
    prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots).unwrap();
    assert_eq!(fs::read(&inside).unwrap(), b"v2 inside");
    let change = outside_save_change(&f.rom, "snes:abc", &f.roots).expect("offered");
    assert_eq!(change.outside, beside);
    assert_eq!(change.inside, inside);

    // Keep EmuWiz's: not asked again until the file changes again.
    keep_emuwiz_save(&f.rom, "snes:abc", &f.roots).unwrap();
    assert_eq!(outside_save_change(&f.rom, "snes:abc", &f.roots), None);
    assert_eq!(fs::read(&inside).unwrap(), b"v2 inside");
    fs::write(&beside, b"v3 outside").unwrap();
    assert!(outside_save_change(&f.rom, "snes:abc", &f.roots).is_some());

    // While Snes9x runs, EmuWiz's save cannot be kept first: nothing changes.
    let refused =
        use_outside_save_with(&f.rom, "snes:abc", &f.roots, &snes9x_running(&f)).unwrap_err();
    assert!(
        refused.contains("nothing was changed") || refused.contains("nothing was copied in"),
        "{refused}"
    );
    assert_eq!(fs::read(&inside).unwrap(), b"v2 inside");

    // Use it: EmuWiz's copy is kept first as a save snapshot, the original
    // only read.
    let backup = use_outside_save_with(&f.rom, "snes:abc", &f.roots, &closed(&f)).unwrap();
    assert_eq!(fs::read(&inside).unwrap(), b"v3 outside");
    assert_eq!(fs::read(&beside).unwrap(), b"v3 outside");
    assert!(backup.starts_with(f.roots.data_dir.join("snapshots")));
    // The Saves page finds it for this save and this verified cartridge, and
    // offers it to restore (made for the same emulator and profile).
    let location = snapshot_location(
        "snes:abc",
        &f.roots,
        &inside,
        crate::save_snapshots::SaveArtifactType::Sram,
        &crate::save_library::storage::Guard::default(),
    )
    .unwrap();
    let listing =
        crate::save_snapshots::history::list_snapshots(&f.roots.data_dir.join("snapshots"));
    let history = crate::save_snapshots::history::history_for_location(
        &listing,
        &location,
        "LooseRomSha256:snes:abc",
    );
    assert_eq!(history.len(), 1);
    assert!(
        history[0].compatible(),
        "{:?}",
        history[0].compatibility_conflicts
    );
    assert!(
        history[0]
            .snapshot
            .manifest
            .snapshot_id
            .starts_with(SAVE_CHOICE_SNAPSHOT_PREFIX)
    );
    let kept: Vec<Vec<u8>> = walk(&backup)
        .into_iter()
        .map(|p| fs::read(p).unwrap())
        .filter(|bytes| bytes.as_slice() == b"v2 inside")
        .collect();
    assert_eq!(
        kept,
        vec![b"v2 inside".to_vec()],
        "the replaced save was kept"
    );
    assert_eq!(outside_save_change(&f.rom, "snes:abc", &f.roots), None);
}

/// A process table with no Snes9x in it.
fn closed(f: &Fixture) -> crate::memory_card_inventory::restore_guard::ProcScanQuiescence {
    processes(f, "closed", "bash", b"/bin/bash\0")
}

/// A process table where Snes9x is running.
fn snes9x_running(f: &Fixture) -> crate::memory_card_inventory::restore_guard::ProcScanQuiescence {
    processes(f, "running", "snes9x-gtk", b"/usr/bin/snes9x-gtk\0")
}

fn processes(
    f: &Fixture,
    name: &str,
    comm: &str,
    cmdline: &[u8],
) -> crate::memory_card_inventory::restore_guard::ProcScanQuiescence {
    let base = f.root.join("proc").join(name).join("10");
    fs::create_dir_all(base.join("fd")).unwrap();
    fs::write(base.join("comm"), format!("{comm}\n")).unwrap();
    fs::write(base.join("cmdline"), cmdline).unwrap();
    fs::write(base.join("status"), "State:\tS (sleeping)\n").unwrap();
    crate::memory_card_inventory::restore_guard::ProcScanQuiescence::with_root(
        f.root.join("proc").join(name),
    )
}

/// EmuWiz's Snes9x folders are listed for the Saves page only from a
/// verified key: battery save and clock as saves, slots as states, the
/// choice record left out, and each tied to the verified cartridge.
#[test]
fn emuwiz_snes9x_saves_are_listed_for_their_verified_cartridge_only() {
    use crate::persistent_state_inventory::{PersistentStateType, StateEmulator};
    let f = Fixture::new();
    let (_, inside) = seeded(&f);
    fs::write(inside.with_extension("rtc"), b"clock").unwrap();
    fs::write(inside.with_extension("003"), gz_state()).unwrap();
    fs::write(inside.parent().unwrap().join(SEEN_RECORD), b"{}").unwrap();
    assert!(state_roots(&f.roots, ["snes:other".to_string()]).is_empty());
    let roots = state_roots(&f.roots, ["snes:abc".to_string(), "snes:abc".to_string()]);
    assert_eq!(roots.len(), 1);
    let inventory = crate::persistent_state_inventory::inventory_persistent_state(&roots);
    let mut listed: Vec<(String, PersistentStateType)> = inventory
        .records
        .iter()
        .map(|r| {
            assert_eq!(r.emulator, StateEmulator::Snes9x);
            assert!(
                r.game_identity
                    .iter()
                    .any(|e| e.value.as_deref() == Some("snes:abc")
                        && e.status == crate::game_identity::IdentityStatus::Verified)
            );
            (
                r.path.file_name().unwrap().to_string_lossy().into_owned(),
                r.state_type,
            )
        })
        .collect();
    listed.sort();
    assert_eq!(
        listed,
        [
            ("Game (USA).003".to_string(), PersistentStateType::SaveState),
            (
                "Game (USA).rtc".to_string(),
                PersistentStateType::NativeSave
            ),
            (
                "Game (USA).srm".to_string(),
                PersistentStateType::NativeSave
            ),
        ]
    );
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[test]
fn settings_changed_during_the_game_are_merged_and_files_never_leak() {
    let user = "[Display]\nFullscreen = false\nScale = 2\n\n[Joypad 0]\nb0 = Keyboard x\n";
    let launched = with_files_section(user, Snes9xPort::Gtk, "/emuwiz/saves");
    assert_eq!(merged_settings(user, &launched, &launched), None);

    let exited = launched
        .replace("Fullscreen = false", "Fullscreen = true")
        .replace("b0 = Keyboard x", "b0 = Keyboard z\nb1 = Keyboard c")
        .replace(
            "SRAMDirectory=\"/emuwiz/saves\"",
            "SRAMDirectory=\"/elsewhere\"",
        )
        + "\n[Shaders]\nPath = /shaders/crt.glslp\n";
    // The person changed Scale outside EmuWiz meanwhile; that stays.
    let now = user.replace("Scale = 2", "Scale = 3");
    let merged = merged_settings(&now, &launched, &exited).unwrap();
    assert!(merged.contains("Fullscreen = true"), "{merged}");
    assert!(merged.contains("Scale = 3"), "{merged}");
    assert!(merged.contains("b0 = Keyboard z"), "{merged}");
    assert!(merged.contains("b1 = Keyboard c"), "{merged}");
    assert!(
        merged.contains("[Shaders]\nPath = /shaders/crt.glslp"),
        "{merged}"
    );
    assert!(!merged.contains("[Files]"), "{merged}");
    assert!(
        !merged.contains("/emuwiz/saves") && !merged.contains("/elsewhere"),
        "{merged}"
    );
    let joypad = merged.find("[Joypad 0]").unwrap();
    assert!(merged.find("b1 = Keyboard c").unwrap() > joypad, "{merged}");
}

#[test]
fn the_write_back_keeps_a_copy_of_the_persons_file_first() {
    let f = Fixture::new();
    let user = f.root.join("user-config/snes9x/snes9x.conf");
    fs::write(&user, "[Display]\nFullscreen = false\n").unwrap();
    let saves = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .unwrap();
    assert_eq!(
        saves.settings.apply(),
        Ok(0),
        "nothing changed, nothing written"
    );
    let private = fs::read_to_string(&saves.settings.private).unwrap();
    fs::write(
        &saves.settings.private,
        private.replace("Fullscreen = false", "Fullscreen = true"),
    )
    .unwrap();
    assert_eq!(saves.settings.apply(), Ok(1));
    let text = fs::read_to_string(&user).unwrap();
    assert!(
        text.contains("Fullscreen = true") && !text.contains("[Files]"),
        "{text}"
    );
    let backups = walk(&saves.settings.backups);
    assert_eq!(backups.len(), 1);
    assert_eq!(
        fs::read_to_string(&backups[0]).unwrap(),
        "[Display]\nFullscreen = false\n"
    );
}

#[test]
fn an_export_never_overwrites_and_never_writes_into_emuwiz_or_beside_the_game() {
    let f = Fixture::new();
    let (beside, inside) = seeded(&f);
    fs::write(inside.with_extension("003"), gz_state()).unwrap();
    let folder = f.root.join("exports");
    let first = export_save(&f.rom, "snes:abc", &f.roots, &folder).unwrap();
    assert!(first.starts_with(&folder));
    assert_eq!(fs::read(first.join("Game (USA).srm")).unwrap(), b"v1");
    assert_eq!(
        fs::read(first.join("Game (USA).003")).unwrap(),
        gz_state(),
        "a state keeps its slot number"
    );
    fs::write(&inside, b"v2").unwrap();
    let second = export_save(&f.rom, "snes:abc", &f.roots, &folder).unwrap();
    assert_ne!(first, second, "a second export never overwrites the first");
    assert_eq!(fs::read(first.join("Game (USA).srm")).unwrap(), b"v1");
    assert!(export_save(&f.rom, "snes:abc", &f.roots, inside.parent().unwrap()).is_err());
    assert!(export_save(&f.rom, "snes:abc", &f.roots, f.rom.parent().unwrap()).is_err());
    assert_eq!(fs::read(&beside).unwrap(), b"v1");
}

fn gz_state() -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(b"#!s9xsnp:0011\nNAM:000019:Game (USA).sfc\n")
        .unwrap();
    encoder.finish().unwrap()
}

#[test]
fn snes9x_states_are_recognised_plain_or_compressed_and_nothing_else_is() {
    assert_eq!(snes9x_state_level(&gz_state()), StateLevel::Unknown);
    assert_eq!(snes9x_state_level(b"#!s9xsnp:0011\n"), StateLevel::Unknown);
    for other in [
        &b"PK\x03\x04zip"[..],
        b"",
        b"#!s9x",
        &[0x1f, 0x8b, 0, 0][..],
    ] {
        assert!(matches!(
            snes9x_state_level(other),
            StateLevel::Incompatible(_)
        ));
    }
}

#[test]
fn states_beside_the_game_are_offered_by_slot_and_imported_only_when_chosen() {
    let f = Fixture::new();
    let (_beside, inside) = seeded(&f);
    let games = f.rom.parent().unwrap();
    let state = gz_state();
    fs::write(games.join("Game (USA).000"), &state).unwrap();
    fs::write(games.join("Game (USA).007"), &state).unwrap();
    fs::write(games.join("Game (USA).004"), b"not a state").unwrap();
    fs::write(games.join("Game (USA).undo"), &state).unwrap();
    fs::write(games.join("Game (USA).cht"), b"cheat\n").unwrap();
    let originals: Vec<_> = walk(games)
        .into_iter()
        .map(|p| (fs::read(&p).unwrap(), p))
        .collect();

    let items = beside_game_items(&f.rom, "snes:abc", &f.roots);
    let kinds: Vec<_> = items.iter().map(|item| item.kind).collect();
    assert_eq!(
        kinds,
        [
            BesideKind::State(0),
            BesideKind::State(4),
            BesideKind::State(7)
        ],
        "the battery save was copied in at launch; states wait"
    );
    assert!(items.iter().all(|item| !item.replaces));
    assert!(items[1].incompatible.is_some());
    assert!(
        fs::symlink_metadata(inside.with_extension("000")).is_err(),
        "nothing is imported until chosen"
    );
    let notes = beside_game_notes(&f.rom);
    assert!(notes.undo.is_some() && notes.cheats.is_some());

    // Imported into the same slot; an incompatible one is refused.
    assert_eq!(
        use_beside_item_with(
            &f.rom,
            "snes:abc",
            &f.roots,
            &f.rom.with_extension("000"),
            &closed(&f),
            None
        ),
        Ok(None)
    );
    assert_eq!(fs::read(inside.with_extension("000")).unwrap(), state);
    assert!(use_beside_item(&f.rom, "snes:abc", &f.roots, &f.rom.with_extension("004")).is_err());
    assert!(fs::symlink_metadata(inside.with_extension("004")).is_err());
    // Left out: not asked again until it changes.
    keep_emuwiz_item(&f.rom, "snes:abc", &f.roots, &f.rom.with_extension("007")).unwrap();
    keep_emuwiz_item(&f.rom, "snes:abc", &f.roots, &f.rom.with_extension("004")).unwrap();
    assert!(beside_game_items(&f.rom, "snes:abc", &f.roots).is_empty());
    // Only this game's save names are accepted.
    assert!(use_beside_item(&f.rom, "snes:abc", &f.roots, Path::new("../x.000")).is_err());
    assert!(
        keep_emuwiz_item(
            &f.rom,
            "snes:abc",
            &f.roots,
            &f.rom.with_file_name("Other.srm")
        )
        .is_err()
    );

    // A changed slot that EmuWiz also has: a conflict, EmuWiz's kept first.
    fs::write(inside.with_extension("007"), b"#!s9xsnp:emuwiz").unwrap();
    fs::write(games.join("Game (USA).007"), b"#!s9xsnp:outside newer").unwrap();
    let items = beside_game_items(&f.rom, "snes:abc", &f.roots);
    assert_eq!(items.len(), 1);
    assert!(items[0].replaces && items[0].inside_modified_unix.is_some());
    let kept = use_beside_item_with(
        &f.rom,
        "snes:abc",
        &f.roots,
        &f.rom.with_extension("007"),
        &closed(&f),
        None,
    )
    .unwrap()
    .expect("EmuWiz's state was kept first");
    assert!(
        walk(&kept)
            .iter()
            .any(|p| fs::read(p).unwrap() == b"#!s9xsnp:emuwiz")
    );
    assert_eq!(
        fs::read(inside.with_extension("007")).unwrap(),
        b"#!s9xsnp:outside newer"
    );
    for (bytes, path) in originals {
        if path.extension().is_some_and(|e| e == "007") {
            continue;
        }
        assert_eq!(
            fs::read(&path).unwrap(),
            bytes,
            "{} unchanged",
            path.display()
        );
    }
}

#[test]
fn a_linked_state_beside_the_game_is_not_followed() {
    let f = Fixture::new();
    seeded(&f);
    let elsewhere = f.root.join("elsewhere.000");
    fs::write(&elsewhere, gz_state()).unwrap();
    std::os::unix::fs::symlink(&elsewhere, f.rom.parent().unwrap().join("Game (USA).002")).unwrap();
    assert!(beside_game_items(&f.rom, "snes:abc", &f.roots).is_empty());
    assert!(use_beside_item(&f.rom, "snes:abc", &f.roots, &f.rom.with_extension("002")).is_err());
}

/// The unix port keeps its own saves in ~/.snes9x: nothing beside the game is
/// offered to it or blocks it. gtk and qt get EmuWiz's folder.
#[test]
fn only_snes9x_gtk_and_qt_keep_private_saves() {
    assert!(keeps_private_saves(Path::new("/usr/bin/snes9x-gtk")));
    assert!(keeps_private_saves(Path::new("/opt/snes9x-qt")));
    assert!(!keeps_private_saves(Path::new("/usr/bin/snes9x")));
}

/// A Snes9x state with the real on-disk shape (gzip, `#!s9xsnp:` header).
fn state_bytes(progress: &str) -> Vec<u8> {
    use std::io::Write;
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(format!("#!s9xsnp:0011\nNAM:000013:Game (USA)\n{progress}").as_bytes())
        .unwrap();
    gz.finish().unwrap()
}

/// Owner 2026-12-03: replace a state slot from beside the game, then put
/// EmuWiz's state back through CHRONOS's guarded single-file restore, then
/// Undo that restore. Refused while Snes9x runs; a snapshot without the
/// Snes9x state header is never restored.
#[test]
fn a_replaced_snes9x_state_is_restored_and_undone_through_the_saves_route() {
    use crate::persistent_state_inventory::StateEmulator;
    use crate::save_snapshots::{
        SaveRestoreApplyOptions, SaveRestoreError, SaveRestoreRefusal, SaveTargetBinding,
        build_single_file_restore_preflight, history, list_single_file_restore_receipts,
        single_file_guard::{restore_single_file_guarded, undo_single_file_guarded},
    };
    let f = Fixture::new();
    let (_, inside) = seeded(&f);
    let slot = inside.with_extension("003");
    let emuwiz = state_bytes("level 5, 3 lives");
    let outside = state_bytes("level 2, 9 lives");
    fs::write(&slot, &emuwiz).unwrap();
    fs::write(f.rom.with_extension("003"), &outside).unwrap();

    // Replace: EmuWiz's state is kept as a snapshot first.
    use_beside_item_with(
        &f.rom,
        "snes:abc",
        &f.roots,
        &f.rom.with_extension("003"),
        &closed(&f),
        None,
    )
    .unwrap()
    .expect("EmuWiz's state was kept first");
    assert_eq!(fs::read(&slot).unwrap(), outside);

    // The Saves page finds it for this slot and verified cartridge.
    let snapshots = f.roots.data_dir.join("snapshots");
    let location = snapshot_location(
        "snes:abc",
        &f.roots,
        &slot,
        crate::save_snapshots::SaveArtifactType::SaveState,
        &crate::save_library::storage::Guard::default(),
    )
    .unwrap();
    let history = history::history_for_location(
        &history::list_snapshots(&snapshots),
        &location,
        "LooseRomSha256:snes:abc",
    );
    assert_eq!(history.len(), 1);
    let snapshot = history[0].snapshot.clone();
    let binding = SaveTargetBinding::from_snapshot(&snapshot);
    let options = SaveRestoreApplyOptions {
        backup_root: f.root.join("restore-backups"),
        receipt_root: f.root.join("restore-receipts"),
        now_unix_seconds: 1,
    };
    let preview =
        |observer: &dyn crate::save_snapshots::tree_restore::safety::QuiescenceProvider| {
            build_single_file_restore_preflight(
                &snapshot,
                &binding,
                crate::save_snapshots::history::restore_quiescence(
                    StateEmulator::Snes9x,
                    &slot,
                    observer,
                ),
            )
        };

    // Refused while Snes9x runs; nothing changes.
    let running = preview(&snes9x_running(&f));
    assert!(
        running
            .refusals
            .contains(&SaveRestoreRefusal::EmulatorRunning)
    );
    assert!(matches!(
        restore_single_file_guarded(
            &snapshot,
            &running,
            StateEmulator::Snes9x,
            &snes9x_running(&f),
            &options
        ),
        Err(SaveRestoreError::Refused(_))
    ));
    assert_eq!(fs::read(&slot).unwrap(), outside);

    // Only to its own slot and its own game: another slot number or another
    // game's identity is an association mismatch, never restored.
    for wrong in [
        SaveTargetBinding {
            target_path: inside.with_extension("004"),
            ..binding.clone()
        },
        SaveTargetBinding {
            game_identity: Some("LooseRomSha256:snes:other".into()),
            ..binding.clone()
        },
    ] {
        let refused = build_single_file_restore_preflight(
            &snapshot,
            &wrong,
            crate::save_snapshots::SaveQuiescenceRequirement::ConfirmedClosed,
        );
        assert!(
            refused
                .refusals
                .contains(&SaveRestoreRefusal::SnapshotAssociationMismatch),
            "{wrong:?}"
        );
    }

    // Restore: EmuWiz's state is back in slot 3; the replaced one is kept.
    let ready = preview(&closed(&f));
    assert!(ready.ready(), "{:?}", ready.refusals);
    restore_single_file_guarded(
        &snapshot,
        &ready,
        StateEmulator::Snes9x,
        &closed(&f),
        &options,
    )
    .unwrap();
    assert_eq!(fs::read(&slot).unwrap(), emuwiz);

    // Undo is offered for it, and puts the state from beside the game back.
    let receipts = list_single_file_restore_receipts(&options.receipt_root, &options.backup_root);
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].target_binding.target_path, slot);
    undo_single_file_guarded(&receipts[0], StateEmulator::Snes9x, &closed(&f)).unwrap();
    assert_eq!(fs::read(&slot).unwrap(), outside);

    // A snapshot of a file that is not a Snes9x state is never restored.
    let other = inside.with_extension("004");
    fs::write(&other, b"not a state").unwrap();
    let request = crate::save_snapshots::SaveSnapshotRequest {
        location: snapshot_location(
            "snes:abc",
            &f.roots,
            &other,
            crate::save_snapshots::SaveArtifactType::SaveState,
            &crate::save_library::storage::Guard::default(),
        )
        .unwrap(),
        game_identity: Some("LooseRomSha256:snes:abc".into()),
        platform: Some("SNES".into()),
        storage_root: snapshots.clone(),
        available_space_bytes: None,
        snapshot_id: Some("test-not-a-state".into()),
        now_unix_seconds: Some(2),
        emulator_use: crate::save_snapshots::EmulatorUseStatus::Unknown,
    };
    let junk =
        history::create_snapshot_observed(StateEmulator::Snes9x, request, &closed(&f)).unwrap();
    let refused = build_single_file_restore_preflight(
        &junk,
        &SaveTargetBinding::from_snapshot(&junk),
        crate::save_snapshots::SaveQuiescenceRequirement::ConfirmedClosed,
    );
    assert!(
        refused
            .refusals
            .contains(&SaveRestoreRefusal::SaveStateRestoreNotSupported)
    );
}

/// Codex on #628: a game's real-time clock (`.rtc`) belongs with its
/// battery save. It is copied in with the `.srm`, never on its own over a
/// save EmuWiz already keeps, and it is exported.
#[test]
fn a_games_clock_file_moves_and_exports_with_its_battery_save() {
    let f = Fixture::new();
    let srm = f.rom.with_extension("srm");
    let rtc = f.rom.with_extension("rtc");
    fs::write(&srm, b"battery").unwrap();
    fs::write(&rtc, b"clock").unwrap();
    let saves = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .unwrap();
    let inside_srm = saves.save_dir.join("Game (USA).srm");
    let inside_rtc = saves.save_dir.join("Game (USA).rtc");
    assert_eq!(fs::read(&inside_srm).unwrap(), b"battery");
    assert_eq!(fs::read(&inside_rtc).unwrap(), b"clock");

    // Newer clock and save in EmuWiz's folder are never replaced.
    fs::write(&inside_rtc, b"clock later").unwrap();
    fs::write(&rtc, b"clock beside changed").unwrap();
    prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots).unwrap();
    assert_eq!(fs::read(&inside_rtc).unwrap(), b"clock later");
    assert_eq!(fs::read(&rtc).unwrap(), b"clock beside changed");

    let export = export_save(&f.rom, "snes:abc", &f.roots, &f.root.join("exports")).unwrap();
    assert_eq!(fs::read(export.join("Game (USA).srm")).unwrap(), b"battery");
    assert_eq!(
        fs::read(export.join("Game (USA).rtc")).unwrap(),
        b"clock later"
    );

    // A clock beside the game never joins a battery save EmuWiz already has.
    let g = Fixture::new();
    fs::write(g.rom.with_extension("srm"), b"first").unwrap();
    let saves = prepare_snes9x_saves(&g.exe("snes9x-gtk"), &g.rom, "snes:abc", &g.roots)
        .unwrap()
        .unwrap();
    fs::write(g.rom.with_extension("rtc"), b"stranger's clock").unwrap();
    prepare_snes9x_saves(&g.exe("snes9x-gtk"), &g.rom, "snes:abc", &g.roots).unwrap();
    assert!(!saves.save_dir.join("Game (USA).rtc").exists());
}

/// Codex on #628: a settings file that is a link (a dotfile manager's)
/// is never replaced by a plain file. The link and its target stay exactly
/// as they were; the session's settings are kept and the reason is given.
#[test]
fn a_linked_settings_file_is_left_alone_and_the_sessions_settings_are_kept() {
    let f = Fixture::new();
    let real = f.root.join("dotfiles/snes9x.conf");
    fs::create_dir_all(real.parent().unwrap()).unwrap();
    fs::write(&real, "[Display]\nFullscreen = false\n").unwrap();
    let user = f.root.join("user-config/snes9x/snes9x.conf");
    assert_eq!(linked_settings_file(&f.exe("snes9x-gtk"), &f.roots), None);
    std::os::unix::fs::symlink(&real, &user).unwrap();
    assert_eq!(
        linked_settings_file(&f.exe("snes9x-gtk"), &f.roots),
        Some(user.clone()),
        "Play says so before launch"
    );
    assert_eq!(linked_settings_file(&f.exe("snes9x"), &f.roots), None);
    let saves = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .unwrap();
    let private = fs::read_to_string(&saves.settings.private).unwrap();
    assert!(private.contains("Fullscreen = false"), "the link was read");
    let changed = private.replace("Fullscreen = false", "Fullscreen = true");
    fs::write(&saves.settings.private, &changed).unwrap();

    let error = saves.settings.apply().unwrap_err();
    assert!(error.contains("is a link"), "{error}");
    assert!(fs::symlink_metadata(&user).unwrap().is_symlink());
    assert_eq!(fs::read_link(&user).unwrap(), real);
    assert_eq!(
        fs::read_to_string(&real).unwrap(),
        "[Display]\nFullscreen = false\n"
    );
    let kept = walk(&saves.settings.backups);
    assert_eq!(kept.len(), 1);
    assert_eq!(fs::read_to_string(&kept[0]).unwrap(), changed);
    assert!(error.contains(&kept[0].display().to_string()), "{error}");

    // The exit watcher's report reaches the GUI's Activity collector.
    report_settings_not_kept(error.clone());
    assert!(take_settings_notices().contains(&error));
    assert!(!take_settings_notices().contains(&error), "taken once");
}

/// Codex on #628: a GTK Snes9x set to keep saves outside the game's folder.
/// Its progress is copied in (battery save with its clock) or offered
/// (states) from where it really is; the person's files never change and an
/// export never writes into those folders.
#[test]
fn saves_where_the_persons_gtk_snes9x_keeps_them_are_copied_in_and_offered() {
    let f = Fixture::new();
    let sram = f.root.join("my-saves/sram");
    let states = f.root.join("my-saves/states");
    fs::create_dir_all(&sram).unwrap();
    fs::create_dir_all(&states).unwrap();
    fs::write(
        f.root.join("user-config/snes9x/snes9x.conf"),
        format!(
            "[Display]\nFullscreen = false\n\n[Files]\nSRAMDirectory = \"{}\"\nSaveStateDirectory={}\n",
            sram.display(),
            states.display()
        ),
    )
    .unwrap();
    fs::write(sram.join("Game (USA).srm"), b"battery").unwrap();
    fs::write(sram.join("Game (USA).rtc"), b"clock").unwrap();
    let state = states.join("Game (USA).002");
    fs::write(&state, state_bytes("castle")).unwrap();

    // The battery save is copied in at launch, not asked about; the state is.
    let items = beside_game_items(&f.rom, "snes:abc", &f.roots);
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].outside, state);
    let saves = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .unwrap();
    assert_eq!(
        fs::read(saves.save_dir.join("Game (USA).srm")).unwrap(),
        b"battery"
    );
    assert_eq!(
        fs::read(saves.save_dir.join("Game (USA).rtc")).unwrap(),
        b"clock"
    );
    assert_eq!(beside_game_items(&f.rom, "snes:abc", &f.roots).len(), 1);

    use_beside_item_with(&f.rom, "snes:abc", &f.roots, &state, &closed(&f), None).unwrap();
    assert_eq!(
        fs::read(saves.save_dir.join("Game (USA).002")).unwrap(),
        state_bytes("castle")
    );
    assert!(beside_game_items(&f.rom, "snes:abc", &f.roots).is_empty());
    assert_eq!(fs::read(sram.join("Game (USA).srm")).unwrap(), b"battery");
    assert_eq!(fs::read(&state).unwrap(), state_bytes("castle"));
    assert!(export_save(&f.rom, "snes:abc", &f.roots, &sram).is_err());
    assert!(export_save(&f.rom, "snes:abc", &f.roots, &states).is_err());
    // A file of that name outside the person's folders is never taken.
    let stray = f.root.join("stray");
    fs::create_dir_all(&stray).unwrap();
    fs::write(stray.join("Game (USA).003"), state_bytes("stray")).unwrap();
    assert!(use_beside_item(&f.rom, "snes:abc", &f.roots, &stray.join("Game (USA).003")).is_err());
}

/// Codex on #628: the Qt port's custom folder and its config-folder option
/// (`<config>/snes9x/state`).
#[test]
fn saves_where_the_persons_qt_snes9x_keeps_them_are_copied_in_and_offered() {
    let f = Fixture::new();
    let sram = f.root.join("qt-sram");
    let config_states = f.root.join("user-config/snes9x/state");
    fs::create_dir_all(&sram).unwrap();
    fs::create_dir_all(&config_states).unwrap();
    fs::write(
        f.root.join("user-config/snes9x/snes9x-qt.conf"),
        format!(
            "[Files]\nSRAMLocation=Custom\nSRAMFolder={}\nStateLocation=ConfigDirectory\nStateFolder=/ignored\n",
            sram.display()
        ),
    )
    .unwrap();
    fs::write(sram.join("Game (USA).srm"), b"qt battery").unwrap();
    let state = config_states.join("Game (USA).005");
    fs::write(&state, state_bytes("qt slot 5")).unwrap();

    let saves = prepare_snes9x_saves(&f.exe("snes9x-qt"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .unwrap();
    assert_eq!(
        fs::read(saves.save_dir.join("Game (USA).srm")).unwrap(),
        b"qt battery"
    );
    let items = beside_game_items(&f.rom, "snes:abc", &f.roots);
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].outside, state);
    assert_eq!(items[0].kind, BesideKind::State(5));
}

/// Differing copies of the person's battery save are all offered; EmuWiz
/// never picks one, and copies nothing in until the person does.
#[test]
fn differing_battery_saves_of_the_persons_are_all_offered_never_chosen() {
    let f = Fixture::new();
    let sram = f.root.join("my-sram");
    fs::create_dir_all(&sram).unwrap();
    fs::write(
        f.root.join("user-config/snes9x/snes9x.conf"),
        format!("[Files]\nSRAMDirectory={}\n", sram.display()),
    )
    .unwrap();
    fs::write(sram.join("Game (USA).srm"), b"from the folder").unwrap();
    fs::write(f.rom.with_extension("srm"), b"beside the game").unwrap();
    let saves = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .unwrap();
    assert!(
        !saves.save_dir.join("Game (USA).srm").exists(),
        "not chosen"
    );
    let items = beside_game_items(&f.rom, "snes:abc", &f.roots);
    assert_eq!(items.len(), 2, "{items:?}");
    assert!(
        items
            .iter()
            .all(|i| i.kind == BesideKind::BatterySave && !i.replaces)
    );

    use_beside_item_with(
        &f.rom,
        "snes:abc",
        &f.roots,
        &sram.join("Game (USA).srm"),
        &closed(&f),
        None,
    )
    .unwrap();
    assert_eq!(
        fs::read(saves.save_dir.join("Game (USA).srm")).unwrap(),
        b"from the folder"
    );
    // The other copy is still offered until the person answers it.
    let items = beside_game_items(&f.rom, "snes:abc", &f.roots);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].outside, f.rom.with_extension("srm"));
    keep_emuwiz_item(&f.rom, "snes:abc", &f.roots, &f.rom.with_extension("srm")).unwrap();
    assert!(beside_game_items(&f.rom, "snes:abc", &f.roots).is_empty());
}

/// Codex on #628: choosing the person's battery save brings its clock, and
/// EmuWiz's save and clock are both kept (verified snapshots) first. A clock
/// the person's folder lacks is kept, then taken out. Refused, unchanged,
/// while Snes9x runs.
#[test]
fn a_chosen_battery_save_and_its_clock_are_kept_and_imported_together() {
    let f = Fixture::new();
    let srm = f.rom.with_extension("srm");
    let rtc = f.rom.with_extension("rtc");
    fs::write(&srm, b"v1").unwrap();
    fs::write(&rtc, b"c1").unwrap();
    let saves = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .unwrap();
    let inside_srm = saves.save_dir.join("Game (USA).srm");
    let inside_rtc = saves.save_dir.join("Game (USA).rtc");
    fs::write(&srm, b"v2").unwrap();
    fs::write(&rtc, b"c2").unwrap();

    assert!(use_outside_save_with(&f.rom, "snes:abc", &f.roots, &snes9x_running(&f)).is_err());
    assert_eq!(fs::read(&inside_srm).unwrap(), b"v1");
    assert_eq!(fs::read(&inside_rtc).unwrap(), b"c1");

    use_outside_save_with(&f.rom, "snes:abc", &f.roots, &closed(&f)).unwrap();
    assert_eq!(fs::read(&inside_srm).unwrap(), b"v2");
    assert_eq!(fs::read(&inside_rtc).unwrap(), b"c2");
    let snapshots = f.roots.data_dir.join("snapshots");
    let kept = crate::save_snapshots::history::list_snapshots(&snapshots).snapshots;
    assert_eq!(kept.len(), 2, "EmuWiz's save and clock were both kept");

    // The person's folder now has no clock: EmuWiz's is kept, then taken out.
    fs::write(&srm, b"v3").unwrap();
    fs::remove_file(&rtc).unwrap();
    use_beside_item_with(&f.rom, "snes:abc", &f.roots, &srm, &closed(&f), None).unwrap();
    assert_eq!(fs::read(&inside_srm).unwrap(), b"v3");
    assert!(!inside_rtc.exists());
    assert_eq!(
        crate::save_snapshots::history::list_snapshots(&snapshots)
            .snapshots
            .len(),
        4
    );
    assert_eq!(
        fs::read(&srm).unwrap(),
        b"v3",
        "the person's file is only read"
    );
}

/// Codex on #628 (batch #730): copies agree only when the battery save and
/// its clock both match; a different or missing `.rtc` is offered as a
/// choice, never imported unasked.
#[test]
fn copies_whose_clocks_differ_are_offered_never_chosen() {
    for clock_in_folder in [Some(&b"clock B"[..]), None] {
        let f = Fixture::new();
        let sram = f.root.join("my-sram");
        fs::create_dir_all(&sram).unwrap();
        fs::write(
            f.root.join("user-config/snes9x/snes9x.conf"),
            format!("[Files]\nSRAMDirectory={}\n", sram.display()),
        )
        .unwrap();
        fs::write(f.rom.with_extension("srm"), b"same battery").unwrap();
        fs::write(f.rom.with_extension("rtc"), b"clock A").unwrap();
        fs::write(sram.join("Game (USA).srm"), b"same battery").unwrap();
        if let Some(clock) = clock_in_folder {
            fs::write(sram.join("Game (USA).rtc"), clock).unwrap();
        }
        let saves = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots)
            .unwrap()
            .unwrap();
        assert!(
            !saves.save_dir.join("Game (USA).srm").exists(),
            "not chosen"
        );
        assert!(
            !saves.save_dir.join("Game (USA).rtc").exists(),
            "not chosen"
        );
        let items = beside_game_items(&f.rom, "snes:abc", &f.roots);
        assert_eq!(items.len(), 2, "{items:?}");

        use_beside_item_with(
            &f.rom,
            "snes:abc",
            &f.roots,
            &sram.join("Game (USA).srm"),
            &closed(&f),
            None,
        )
        .unwrap();
        assert_eq!(
            fs::read(saves.save_dir.join("Game (USA).rtc"))
                .ok()
                .as_deref(),
            clock_in_folder,
            "the chosen folder's clock, or none"
        );
    }
    // Matching save and clock in both places: copied in, nothing asked.
    let f = Fixture::new();
    let sram = f.root.join("my-sram");
    fs::create_dir_all(&sram).unwrap();
    fs::write(
        f.root.join("user-config/snes9x/snes9x.conf"),
        format!("[Files]\nSRAMDirectory={}\n", sram.display()),
    )
    .unwrap();
    for folder in [f.rom.parent().unwrap(), sram.as_path()] {
        fs::write(folder.join("Game (USA).srm"), b"same battery").unwrap();
        fs::write(folder.join("Game (USA).rtc"), b"same clock").unwrap();
    }
    let saves = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .unwrap();
    assert_eq!(
        fs::read(saves.save_dir.join("Game (USA).rtc")).unwrap(),
        b"same clock"
    );
    assert!(beside_game_items(&f.rom, "snes:abc", &f.roots).is_empty());
}

/// Codex on #732: after an import, a clock that changed, appeared or went
/// away beside the person's save is a new choice, even when the battery save
/// itself did not change.
#[test]
fn a_clock_only_change_beside_the_persons_save_is_offered() {
    let f = Fixture::new();
    let srm = f.rom.with_extension("srm");
    let rtc = f.rom.with_extension("rtc");
    fs::write(&srm, b"battery").unwrap();
    fs::write(&rtc, b"clock 1").unwrap();
    prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .unwrap();
    assert!(beside_game_items(&f.rom, "snes:abc", &f.roots).is_empty());
    fs::write(&rtc, b"clock 2").unwrap();
    assert_eq!(beside_game_items(&f.rom, "snes:abc", &f.roots).len(), 1);
    keep_emuwiz_item(&f.rom, "snes:abc", &f.roots, &srm).unwrap();
    assert!(beside_game_items(&f.rom, "snes:abc", &f.roots).is_empty());
    fs::remove_file(&rtc).unwrap();
    assert_eq!(
        beside_game_items(&f.rom, "snes:abc", &f.roots).len(),
        1,
        "a clock that went away is a change too"
    );
}

/// Codex on #732: importing into a slot EmuWiz does not have yet still needs
/// Snes9x proved closed, and a slot that appears meanwhile is never replaced.
#[test]
fn an_import_into_an_empty_slot_needs_snes9x_closed_and_never_replaces() {
    let f = Fixture::new();
    let (_, inside) = seeded(&f);
    let state = f.rom.with_extension("006");
    fs::write(&state, state_bytes("person's")).unwrap();
    let slot = inside.with_extension("006");
    assert!(
        use_beside_item_with(
            &f.rom,
            "snes:abc",
            &f.roots,
            &state,
            &snes9x_running(&f),
            None
        )
        .is_err()
    );
    assert!(!slot.exists(), "nothing written while Snes9x runs");

    // A state that appears between the check and publication is kept.
    let written = state_bytes("written by Snes9x meanwhile");
    let observer = AppearsOnSecondLook {
        inner: closed(&f),
        slot: slot.clone(),
        bytes: written.clone(),
        looks: std::cell::Cell::new(0),
    };
    assert!(use_beside_item_with(&f.rom, "snes:abc", &f.roots, &state, &observer, None).is_err());
    assert_eq!(fs::read(&slot).unwrap(), written);
}

/// Closed, but a state lands in the slot just after the first look.
struct AppearsOnSecondLook {
    inner: crate::memory_card_inventory::restore_guard::ProcScanQuiescence,
    slot: PathBuf,
    bytes: Vec<u8>,
    looks: std::cell::Cell<u32>,
}

impl QuiescenceProvider for AppearsOnSecondLook {
    fn observe(
        &self,
        binding: &crate::save_snapshots::tree_restore::safety::DirectorySaveBinding,
    ) -> crate::save_snapshots::tree_restore::safety::EmulatorQuiescence {
        let looks = self.looks.get() + 1;
        self.looks.set(looks);
        if looks == 2 {
            fs::write(&self.slot, &self.bytes).unwrap();
        }
        self.inner.observe(binding)
    }
}

/// Codex on #732: a Snes9x clock EmuWiz kept and then took out has no live
/// file, yet it is listed for the verified cartridge, where it can be put
/// back.
#[test]
fn a_clock_kept_and_taken_out_is_listed_for_its_cartridge() {
    let f = Fixture::new();
    let srm = f.rom.with_extension("srm");
    let rtc = f.rom.with_extension("rtc");
    fs::write(&srm, b"v1").unwrap();
    fs::write(&rtc, b"c1").unwrap();
    let saves = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, "snes:abc", &f.roots)
        .unwrap()
        .unwrap();
    fs::write(&srm, b"v2").unwrap();
    fs::remove_file(&rtc).unwrap();
    use_beside_item_with(&f.rom, "snes:abc", &f.roots, &srm, &closed(&f), None).unwrap();
    let inside_rtc = saves.save_dir.join("Game (USA).rtc");
    assert!(!inside_rtc.exists());

    let root = f.roots.data_dir.join("snapshots");
    let game = |sha: &str| crate::save_library::pre_cheat::CataloguedGame {
        content: f.rom.clone(),
        platform: Some("SNES".into()),
        verified_sha256: Some(sha.into()),
    };
    let listed =
        crate::save_library::pre_cheat::backups_for_catalogued_game(&root, &game("snes:abc"));
    assert!(
        listed
            .iter()
            .any(|(s, _)| s.manifest.original_save_path == inside_rtc),
        "{listed:?}"
    );
    assert!(
        crate::save_library::pre_cheat::backups_for_catalogued_game(&root, &game("other"))
            .is_empty(),
        "never for another cartridge"
    );
}

/// Codex on #738: EmuWiz's clock that cannot be read (here a link) is never
/// taken for "no clock": the import is refused before anything is written.
#[test]
fn an_unreadable_clock_of_emuwizs_refuses_the_import() {
    let f = Fixture::new();
    let (srm, inside) = seeded(&f);
    let elsewhere = f.root.join("elsewhere.rtc");
    fs::write(&elsewhere, b"clock").unwrap();
    let inside_rtc = inside.with_extension("rtc");
    std::os::unix::fs::symlink(&elsewhere, &inside_rtc).unwrap();
    fs::write(&srm, b"v2").unwrap();

    let error =
        use_beside_item_with(&f.rom, "snes:abc", &f.roots, &srm, &closed(&f), None).unwrap_err();
    assert!(error.contains("could not read"), "{error}");
    assert_eq!(fs::read(&inside).unwrap(), b"v1", "nothing written");
    assert!(fs::symlink_metadata(&inside_rtc).unwrap().is_symlink());
    assert_eq!(fs::read(&elsewhere).unwrap(), b"clock");
}

/// Keeps EmuWiz's current battery save as a save-choice snapshot.
fn kept_save_choice(f: &Fixture, beside: &Path, inside: &Path) -> PathBuf {
    let pair = Pair {
        name: "Game (USA).srm".into(),
        outside: beside.to_path_buf(),
        inside: inside.to_path_buf(),
        save_dir: inside.parent().unwrap().to_path_buf(),
    };
    let made = keep_a_copy(&pair, "snes:abc", &f.roots, &closed(f), None).unwrap();
    prune_save_choices(
        &f.roots,
        &f.roots.data_dir.join("snapshots"),
        std::slice::from_ref(&made),
    );
    made.storage_path
}

/// Overwrites the kept save inside a snapshot, so it no longer verifies.
fn damage(snapshot: &Path, kept: &[u8]) {
    let file = walk(snapshot)
        .into_iter()
        .find(|p| fs::read(p).unwrap() == kept)
        .unwrap();
    fs::write(file, b"damaged").unwrap();
}

#[test]
fn a_kept_save_that_no_longer_verifies_is_not_offered() {
    use crate::save_library::pre_cheat::{CataloguedGame, backups_for_catalogued_game};
    let f = Fixture::new();
    let (beside, inside) = seeded(&f);
    let snapshot = kept_save_choice(&f, &beside, &inside);
    let game = CataloguedGame {
        content: f.rom.clone(),
        platform: Some("SNES".into()),
        verified_sha256: Some("snes:abc".into()),
    };
    let listed = || backups_for_catalogued_game(&f.roots.data_dir.join("snapshots"), &game);
    assert_eq!(listed().len(), 1, "a whole one is offered");
    damage(&snapshot, b"v1");
    assert!(listed().is_empty(), "a damaged one is never offered");
    assert!(snapshot.exists(), "nor removed");
}

#[test]
fn only_the_newest_save_choice_backups_of_a_game_are_kept_as_the_person_chose() {
    use crate::save_snapshots::destination::{self, DEFAULT_SAVE_CHOICE_KEEP};
    use crate::save_snapshots::history::list_snapshots;
    let f = Fixture::new();
    let (beside, inside) = seeded(&f);
    let whole = || {
        list_snapshots(&f.roots.data_dir.join("snapshots"))
            .snapshots
            .into_iter()
            .filter(|s| crate::save_snapshots::verify_snapshot(s).is_ok())
            .count()
    };
    let damaged = kept_save_choice(&f, &beside, &inside);
    damage(&damaged, b"v1");
    // One a restore used: its receipt names it.
    fs::write(&inside, b"restored one").unwrap();
    let restored = kept_save_choice(&f, &beside, &inside);
    let receipts = f.roots.data_dir.join("restore-receipts");
    fs::create_dir_all(&receipts).unwrap();
    let id = restored.file_name().unwrap().to_str().unwrap();
    fs::write(
        receipts.join("t1.json"),
        format!(r#"{{"snapshot_id": "{id}"}}"#),
    )
    .unwrap();
    let mut newest = restored.clone();
    for n in 0..DEFAULT_SAVE_CHOICE_KEEP + 2 {
        fs::write(&inside, format!("v{n}")).unwrap();
        newest = kept_save_choice(&f, &beside, &inside);
    }
    assert_eq!(
        whole(),
        DEFAULT_SAVE_CHOICE_KEEP + 1,
        "the newest 10, and the one a restore used"
    );
    assert!(newest.exists(), "the one just made stays");
    assert!(restored.exists(), "one a restore used stays");
    assert!(damaged.exists(), "a damaged one is left alone");

    // Unlimited: nothing more is removed.
    let unlimited = destination::Settings {
        save_choice_keep: None,
        ..destination::Settings::default()
    };
    destination::store(&f.roots.backup_settings, &unlimited).unwrap();
    for n in 0..3 {
        fs::write(&inside, format!("more {n}")).unwrap();
        kept_save_choice(&f, &beside, &inside);
    }
    assert_eq!(whole(), DEFAULT_SAVE_CHOICE_KEEP + 4);
}

#[test]
fn a_save_and_its_clock_are_one_restore_point_kept_or_removed_together() {
    use crate::save_snapshots::destination;
    use crate::save_snapshots::history::list_snapshots;
    let f = Fixture::new();
    let (beside, inside) = seeded(&f);
    let two = destination::Settings {
        save_choice_keep: Some(2),
        ..destination::Settings::default()
    };
    destination::store(&f.roots.backup_settings, &two).unwrap();
    let clock = inside.with_extension("rtc");
    let pair = |inside: &Path| Pair {
        name: inside.file_name().unwrap().to_os_string(),
        outside: beside.with_extension(inside.extension().unwrap()),
        inside: inside.to_path_buf(),
        save_dir: inside.parent().unwrap().to_path_buf(),
    };
    // One save choice: the battery save, then its clock, then one pruning.
    let choice = |n: usize| {
        fs::write(&inside, format!("save {n}")).unwrap();
        fs::write(&clock, format!("clock {n}")).unwrap();
        let save = keep_a_copy(&pair(&inside), "snes:abc", &f.roots, &closed(&f), None).unwrap();
        let kept_clock = keep_a_copy(
            &pair(&clock),
            "snes:abc",
            &f.roots,
            &closed(&f),
            Some(&save),
        )
        .unwrap();
        let made = [save.clone(), kept_clock.clone()];
        prune_save_choices(&f.roots, &f.roots.data_dir.join("snapshots"), &made);
        (save.storage_path, kept_clock.storage_path)
    };
    let first = choice(1);
    let second = choice(2);
    let third = choice(3);
    let left = list_snapshots(&f.roots.data_dir.join("snapshots")).snapshots;
    assert_eq!(
        left.len(),
        4,
        "two restore points, each a save and its clock"
    );
    assert!(!first.0.exists() && !first.1.exists(), "removed together");
    for kept in [second, third] {
        assert!(kept.0.exists() && kept.1.exists(), "kept together");
    }

    // Retention 1: the current choice is the one restore point, whole.
    let one = destination::Settings {
        save_choice_keep: Some(1),
        ..destination::Settings::default()
    };
    destination::store(&f.roots.backup_settings, &one).unwrap();
    let fourth = choice(4);
    assert!(fourth.0.exists() && fourth.1.exists());
    assert_eq!(
        list_snapshots(&f.roots.data_dir.join("snapshots"))
            .snapshots
            .len(),
        2
    );
}

/// A fixture for retention: a limit of one restore point, and a way to keep
/// a save choice (battery save and clock) for a game without pruning.
fn keep_choice(f: &Fixture, game: &str, n: usize) -> [crate::save_snapshots::SaveSnapshot; 2] {
    let beside = f.rom.with_extension("srm");
    let saves = prepare_snes9x_saves(&f.exe("snes9x-gtk"), &f.rom, game, &f.roots)
        .unwrap()
        .unwrap();
    let inside = saves.save_dir.join("Game (USA).srm");
    let clock = inside.with_extension("rtc");
    let pair = |inside: &Path| Pair {
        name: inside.file_name().unwrap().to_os_string(),
        outside: beside.with_extension(inside.extension().unwrap()),
        inside: inside.to_path_buf(),
        save_dir: inside.parent().unwrap().to_path_buf(),
    };
    fs::write(&inside, format!("save {game} {n}")).unwrap();
    fs::write(&clock, format!("clock {game} {n}")).unwrap();
    let save = keep_a_copy(&pair(&inside), game, &f.roots, &closed(f), None).unwrap();
    let kept_clock = keep_a_copy(&pair(&clock), game, &f.roots, &closed(f), Some(&save)).unwrap();
    [save, kept_clock]
}

fn keep_one_restore_point(f: &Fixture) {
    use crate::save_snapshots::destination;
    let one = destination::Settings {
        save_choice_keep: Some(1),
        ..destination::Settings::default()
    };
    destination::store(&f.roots.backup_settings, &one).unwrap();
}

/// Codex P1 on #754: a restore point whose other half cannot be listed is
/// never thinned out. Owner 2026-12-04: only that game is paused.
#[test]
fn an_unreadable_kept_save_pauses_retention_for_its_own_game_only() {
    use crate::save_snapshots::history::list_snapshots;
    let f = Fixture::new();
    keep_one_restore_point(&f);
    let snapshots = f.roots.data_dir.join("snapshots");
    let older = keep_choice(&f, "snes:abc", 1);
    // The older restore point's clock half can no longer be listed.
    let manifest = older[1].storage_path.join("manifest.json");
    let whole = fs::read(&manifest).unwrap();
    fs::write(&manifest, b"{ not a manifest").unwrap();
    let newer = keep_choice(&f, "snes:abc", 2);
    let other_older = keep_choice(&f, "snes:other", 1);
    let other_newer = keep_choice(&f, "snes:other", 2);

    let paused = try_prune_save_choices(&f.roots, &snapshots, &newer).unwrap_err();
    assert_eq!(
        paused.game.as_deref(),
        older[0].storage_path.parent(),
        "this game only"
    );
    let notice = paused.notice();
    assert!(
        notice.contains(older[1].storage_path.to_str().unwrap()),
        "the unreadable one is named: {notice}"
    );
    assert!(notice.contains("Other games are cleared as usual"));
    assert_eq!(prune_save_choices(&f.roots, &snapshots, &newer), 0);
    for half in older.iter().chain(&newer) {
        assert!(half.storage_path.exists(), "nothing was removed");
    }
    assert_eq!(
        fs::read(&manifest).unwrap(),
        b"{ not a manifest",
        "nor repaired"
    );

    // Another game is thinned as usual meanwhile.
    assert_eq!(
        try_prune_save_choices(&f.roots, &snapshots, &other_newer),
        Ok(2)
    );
    assert!(other_older.iter().all(|half| !half.storage_path.exists()));
    assert!(other_newer.iter().all(|half| half.storage_path.exists()));
    assert!(older.iter().all(|half| half.storage_path.exists()));

    // Readable again, this game's older restore point goes, whole.
    fs::write(&manifest, whole).unwrap();
    assert_eq!(try_prune_save_choices(&f.roots, &snapshots, &newer), Ok(2));
    assert!(older.iter().all(|half| !half.storage_path.exists()));
    assert!(newer.iter().all(|half| half.storage_path.exists()));
    assert!(list_snapshots(&snapshots).warnings.is_empty());
}

#[test]
fn an_unreadable_part_no_game_can_be_given_pauses_retention_for_every_game() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    keep_one_restore_point(&f);
    let snapshots = f.roots.data_dir.join("snapshots");
    let older = keep_choice(&f, "snes:abc", 1);
    let newer = keep_choice(&f, "snes:abc", 2);
    // A whole game folder that cannot be read is still one game's: this game
    // is not paused by it.
    let other = keep_choice(&f, "snes:other", 1);
    let other_dir = other[0].storage_path.parent().unwrap().to_path_buf();
    fs::set_permissions(&other_dir, fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable = fs::read_dir(&other_dir).is_err();
    let pruned = try_prune_save_choices(&f.roots, &snapshots, &newer);
    fs::set_permissions(&other_dir, fs::Permissions::from_mode(0o700)).unwrap();
    if unreadable {
        assert_eq!(pruned, Ok(2), "the other game's folder is the other game's");
        assert!(older.iter().all(|half| !half.storage_path.exists()));
    }
    assert!(other.iter().all(|half| half.storage_path.exists()));

    // The kept saves are not directly under the folder being cleared, so no
    // game folder can be told apart: nothing is removed anywhere.
    let older = keep_choice(&f, "snes:abc", 3);
    let newest = keep_choice(&f, "snes:abc", 4);
    fs::write(older[1].storage_path.join("manifest.json"), b"{").unwrap();
    let paused = try_prune_save_choices(&f.roots, &f.roots.data_dir, &newest).unwrap_err();
    assert_eq!(paused.game, None);
    assert!(paused.notice().contains("for every game"));
    for half in older.iter().chain(&newest).chain(&newer) {
        assert!(half.storage_path.exists(), "nothing was removed");
    }
}

#[test]
fn a_retention_pause_is_told_once_and_again_only_after_it_changes() {
    let f = Fixture::new();
    keep_one_restore_point(&f);
    let snapshots = f.roots.data_dir.join("snapshots");
    let older = keep_choice(&f, "snes:abc", 1);
    let manifest = older[1].storage_path.join("manifest.json");
    let whole = fs::read(&manifest).unwrap();
    fs::write(&manifest, b"{ not a manifest").unwrap();
    let newer = keep_choice(&f, "snes:abc", 2);
    let told = |made: &[crate::save_snapshots::SaveSnapshot]| {
        try_prune_save_choices(&f.roots, &snapshots, made)
            .err()
            .and_then(|paused| paused.new_notice(&f.roots))
    };
    let first = told(&newer).expect("told the first time");
    assert!(first.contains("Nothing was deleted"), "{first}");
    assert_eq!(told(&newer), None, "not told again for the same pause");
    let newest = keep_choice(&f, "snes:abc", 3);
    assert_eq!(told(&newest), None, "nor at the next save choice");

    // The same pause through the launch path reaches Blue's queue never.
    let me = older[1].storage_path.to_str().unwrap();
    assert_eq!(prune_save_choices(&f.roots, &snapshots, &newest), 0);
    assert!(!take_retention_notices().iter().any(|n| n.contains(me)));

    // Cleared up and then broken again: that is a new pause, told once more,
    // this time through the queue Blue reads.
    fs::write(&manifest, &whole).unwrap();
    assert_eq!(told(&newest), None);
    assert!(!older[0].storage_path.exists(), "clearing resumed");
    let again = keep_choice(&f, "snes:abc", 4);
    fs::write(newest[1].storage_path.join("manifest.json"), b"{").unwrap();
    assert_eq!(prune_save_choices(&f.roots, &snapshots, &again), 0);
    let other = newest[1].storage_path.to_str().unwrap();
    assert!(take_retention_notices().iter().any(|n| n.contains(other)));
}

#[test]
fn snes9x_on_its_own_reads_saves_and_states_where_its_own_settings_say() {
    let f = Fixture::new();
    let games = f.rom.parent().unwrap().to_path_buf();
    let folders = |exe: &str| standalone_save_folders(&f.exe(exe), &f.rom, &f.roots).unwrap();
    assert_eq!(
        folders("snes9x-gtk"),
        StandaloneFolders {
            battery: games.clone(),
            states: games.clone()
        },
        "no settings: beside the game"
    );
    fs::write(
        f.root.join("user-config/snes9x/snes9x.conf"),
        "[Files]\nSRAMDirectory = \"/saves/snes\"\nSaveStateDirectory=/states/snes\n",
    )
    .unwrap();
    assert_eq!(
        folders("snes9x-gtk"),
        StandaloneFolders {
            battery: "/saves/snes".into(),
            states: "/states/snes".into()
        }
    );
    let qt = f.root.join("user-config/snes9x/snes9x-qt.conf");
    fs::write(
        &qt,
        "[Files]\nSRAMLocation=ConfigDirectory\nStateLocation=Custom\nStateFolder=/qt/state\n",
    )
    .unwrap();
    assert_eq!(
        folders("snes9x-qt"),
        StandaloneFolders {
            battery: f.root.join("user-config/snes9x/sram"),
            states: "/qt/state".into()
        }
    );
    assert_eq!(
        folders("snes9x"),
        StandaloneFolders {
            battery: f.root.join("home/.snes9x/sram"),
            states: f.root.join("home/.snes9x/savestate")
        }
    );
}

#[test]
fn an_export_to_a_folder_asks_before_replacing_and_before_writing_beside_the_game() {
    use crate::launch::standalone_save_export::{ExportDone, ExportStopped};
    let f = Fixture::new();
    let (beside, inside) = seeded(&f);
    fs::write(inside.with_extension("002"), gz_state()).unwrap();
    let chosen = f.root.join("chosen");
    let one = StandaloneFolders {
        battery: chosen.join("sram"),
        states: chosen.join("states"),
    };
    let export = |folders: &StandaloneFolders, allow: bool, replace: bool| {
        export_saves_to_with(
            &f.rom,
            "snes:abc",
            &f.roots,
            folders,
            allow,
            replace,
            &closed(&f),
        )
    };
    let done = export(&one, false, false).unwrap();
    assert_eq!(
        done,
        [
            ExportDone::Written(chosen.join("sram/Game (USA).srm")),
            ExportDone::Written(chosen.join("states/Game (USA).002")),
        ],
        "exact Snes9x names, each in its own folder"
    );

    // Already there: nothing at all is written until Replace is chosen.
    fs::write(chosen.join("sram/Game (USA).srm"), b"standalone progress").unwrap();
    fs::remove_file(chosen.join("states/Game (USA).002")).unwrap();
    assert_eq!(
        export(&one, false, false),
        Err(ExportStopped::Exists(chosen.join("sram/Game (USA).srm")))
    );
    assert_eq!(
        fs::read(chosen.join("sram/Game (USA).srm")).unwrap(),
        b"standalone progress"
    );
    assert!(fs::symlink_metadata(chosen.join("states/Game (USA).002")).is_err());
    // Replace keeps the earlier file first.
    let done = export(&one, false, true).unwrap();
    let ExportDone::Replaced { backup, .. } = &done[0] else {
        panic!("replaced")
    };
    assert!(
        walk(backup)
            .iter()
            .any(|p| fs::read(p).unwrap() == b"standalone progress")
    );
    assert_eq!(fs::read(chosen.join("sram/Game (USA).srm")).unwrap(), b"v1");

    // Beside the game only with permission, and still never silently.
    let games = f.rom.parent().unwrap().to_path_buf();
    let beside_game = StandaloneFolders {
        battery: games.clone(),
        states: games.clone(),
    };
    assert_eq!(
        export(&beside_game, false, false),
        Err(ExportStopped::GameFolder(games.clone()))
    );
    assert_eq!(
        export(&beside_game, false, true),
        Err(ExportStopped::GameFolder(games.clone())),
        "Replace alone is not permission to write beside the game"
    );
    assert_eq!(
        export(&beside_game, true, false),
        Err(ExportStopped::Exists(beside.clone()))
    );
    assert_eq!(fs::read(&beside).unwrap(), b"v1");
    assert!(fs::symlink_metadata(games.join("Game (USA).002")).is_err());
    // EmuWiz's own save folder is never a destination.
    let own = StandaloneFolders {
        battery: inside.parent().unwrap().to_path_buf(),
        states: inside.parent().unwrap().to_path_buf(),
    };
    for (allow, replace) in [(false, false), (true, true)] {
        assert!(matches!(
            export(&own, allow, replace),
            Err(ExportStopped::Refused(_))
        ));
    }
}

#[test]
fn an_export_to_a_folder_keeps_the_clock_beside_the_battery_save() {
    use crate::launch::standalone_save_export::ExportDone;
    let f = Fixture::new();
    let (_, inside) = seeded(&f);
    fs::write(inside.with_extension("rtc"), b"clock").unwrap();
    let chosen = f.root.join("chosen");
    let folders = StandaloneFolders {
        battery: chosen.join("sram"),
        states: chosen.join("states"),
    };
    let done = export_saves_to_with(
        &f.rom,
        "snes:abc",
        &f.roots,
        &folders,
        false,
        false,
        &closed(&f),
    )
    .unwrap();
    assert_eq!(
        done,
        [
            ExportDone::Written(chosen.join("sram/Game (USA).srm")),
            ExportDone::Written(chosen.join("sram/Game (USA).rtc")),
        ]
    );
    assert_eq!(
        fs::read(chosen.join("sram/Game (USA).rtc")).unwrap(),
        b"clock"
    );
}

#[test]
fn on_a_drive_emuwiz_cannot_watch_a_save_choice_keeps_no_checked_copy() {
    // Owner 2026-12-22 (reviewer A, B1): an uncertain copy must never take
    // a save choice's place or let an older safe one be pruned.
    use crate::save_snapshots::tree_restore::safety::{
        DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider,
    };
    struct CannotTell;
    impl QuiescenceProvider for CannotTell {
        fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
            EmulatorQuiescence::Unknown
        }
        fn observe_missing_target(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
            EmulatorQuiescence::Unknown
        }
    }
    struct Unwatchable;
    impl Drop for Unwatchable {
        fn drop(&mut self) {
            crate::memory_card_inventory::restore_guard::LEASES_DISABLED.with(|off| off.set(false));
            crate::save_storage_guard::PRETEND_UNWATCHABLE.with(|on| on.set(false));
        }
    }
    crate::memory_card_inventory::restore_guard::LEASES_DISABLED.with(|off| off.set(true));
    crate::save_storage_guard::PRETEND_UNWATCHABLE.with(|on| on.set(true));
    let _drive = Unwatchable;

    let f = Fixture::new();
    let saves = f.root.join("saves");
    fs::create_dir_all(&saves).unwrap();
    let inside = saves.join("Game (USA).srm");
    fs::write(&inside, b"v1").unwrap();
    let pair = Pair {
        name: "Game (USA).srm".into(),
        outside: f.rom.with_extension("srm"),
        inside: inside.clone(),
        save_dir: saves.clone(),
    };
    assert!(keep_a_copy(&pair, "snes:abc", &f.roots, &CannotTell, None).is_err());
    let snapshots = f.roots.data_dir.join("snapshots");
    assert!(
        crate::save_snapshots::history::list_snapshots(&snapshots)
            .snapshots
            .is_empty()
    );
    assert!(!crate::save_snapshots::checked_copy_root_beside(&snapshots).exists());
    assert_eq!(fs::read(&inside).unwrap(), b"v1");
}

#[test]
fn a_stopped_export_leaves_every_file_whole_or_untouched() {
    use crate::launch::standalone_save_export::ExportStopped;
    use std::cell::Cell;
    let f = Fixture::new();
    let (_, inside) = seeded(&f);
    fs::write(inside.with_extension("002"), gz_state()).unwrap();
    let chosen = f.root.join("chosen");
    let folders = StandaloneFolders {
        battery: chosen.join("sram"),
        states: chosen.join("states"),
    };
    // Stop before the second file.
    let asked = Cell::new(0);
    let stopped = export_saves_to_cancellable(
        &f.rom,
        "snes:abc",
        &f.roots,
        &folders,
        false,
        false,
        &closed(&f),
        &|| {
            asked.set(asked.get() + 1);
            asked.get() > 1
        },
    );
    let Err(ExportStopped::Refused(why)) = stopped else {
        panic!("a stop is reported as a refusal: {stopped:?}");
    };
    assert!(why.contains("1 of 2 files"), "{why}");
    assert_eq!(
        fs::read(chosen.join("sram/Game (USA).srm")).unwrap(),
        fs::read(&inside).unwrap(),
        "the file done before the stop is complete"
    );
    assert!(!chosen.join("states/Game (USA).002").exists());
    for dir in [chosen.join("sram"), chosen.join("states")] {
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .map(|d| d.flatten().map(|e| e.file_name()).collect())
            .unwrap_or_default();
        assert!(
            leftovers
                .iter()
                .all(|n| !n.to_string_lossy().contains("tmp")),
            "no half-written file is left: {leftovers:?}"
        );
    }
    // A stop before anything is written writes nothing.
    let other = f.root.join("other");
    let folders = StandaloneFolders {
        battery: other.join("sram"),
        states: other.join("states"),
    };
    let stopped = export_saves_to_cancellable(
        &f.rom,
        "snes:abc",
        &f.roots,
        &folders,
        false,
        false,
        &closed(&f),
        &|| true,
    );
    assert!(matches!(stopped, Err(ExportStopped::Refused(_))));
    assert!(!other.join("sram/Game (USA).srm").exists());
}

fn offered_item(f: &Fixture) -> (PathBuf, PathBuf, BesideItem) {
    let (beside, inside) = seeded(f);
    fs::write(&beside, b"v2 outside").unwrap();
    fs::write(&inside, b"v2 inside").unwrap();
    let item = beside_game_items(&f.rom, "snes:abc", &f.roots)
        .into_iter()
        .find(|item| item.outside == beside)
        .expect("offered");
    (beside, inside, item)
}

#[test]
fn use_yours_is_refused_when_either_save_changed_since_it_was_offered() {
    for change_outside in [true, false] {
        let f = Fixture::new();
        let (beside, inside, item) = offered_item(&f);
        fs::write(
            if change_outside { &beside } else { &inside },
            b"changed later",
        )
        .unwrap();
        let result = use_beside_item_with(
            &f.rom,
            "snes:abc",
            &f.roots,
            &item.outside,
            &closed(&f),
            Some(&item),
        );
        let why = result.expect_err("refused");
        assert!(why.contains("changed since you were asked"), "{why}");
        // Nothing was copied, kept or recorded.
        assert_eq!(
            fs::read(&inside).unwrap(),
            if change_outside {
                &b"v2 inside"[..]
            } else {
                b"changed later"
            }
        );
        assert!(
            beside_game_items(&f.rom, "snes:abc", &f.roots)
                .iter()
                .any(|i| i.outside == beside)
        );
    }
}

#[test]
fn keeping_emuwizs_is_refused_for_a_newer_save_and_records_nothing() {
    let f = Fixture::new();
    let (beside, _, item) = offered_item(&f);
    fs::write(&beside, b"a newer save the person never saw").unwrap();
    let why = keep_offered_item(&f.rom, "snes:abc", &f.roots, &item).expect_err("refused");
    assert!(why.contains("changed since you were asked"), "{why}");
    // The newer save is still waiting for a choice: it was not recorded as seen.
    assert!(
        beside_game_items(&f.rom, "snes:abc", &f.roots)
            .iter()
            .any(|i| i.outside == beside)
    );
    // Unchanged files: the same answer is accepted and the question goes away.
    let (_, _, again) = {
        let item = beside_game_items(&f.rom, "snes:abc", &f.roots)
            .into_iter()
            .find(|i| i.outside == beside)
            .unwrap();
        (0, 0, item)
    };
    keep_offered_item(&f.rom, "snes:abc", &f.roots, &again).unwrap();
    assert!(
        !beside_game_items(&f.rom, "snes:abc", &f.roots)
            .iter()
            .any(|i| i.outside == beside)
    );
}

#[test]
fn a_failure_on_a_later_file_says_how_many_were_exported() {
    use crate::launch::standalone_save_export::ExportStopped;
    let f = Fixture::new();
    let (_, inside) = seeded(&f);
    fs::write(inside.with_extension("002"), gz_state()).unwrap();
    let chosen = f.root.join("chosen");
    let blocked = f.root.join("not-a-folder");
    fs::write(&blocked, b"a file where the states folder should be").unwrap();
    let folders = StandaloneFolders {
        battery: chosen.join("sram"),
        states: blocked,
    };
    let Err(ExportStopped::Refused(why)) = export_saves_to_with(
        &f.rom,
        "snes:abc",
        &f.roots,
        &folders,
        false,
        false,
        &closed(&f),
    ) else {
        panic!("the second file cannot be written");
    };
    assert!(why.contains("1 of 2 files were exported"), "{why}");
    assert!(!why.contains("Nothing was changed"), "{why}");
    assert!(chosen.join("sram/Game (USA).srm").is_file());
}

#[test]
fn two_differing_saves_can_be_answered_one_after_the_other() {
    let f = Fixture::new();
    let (beside, inside) = seeded(&f);
    // A second save of the same name, in the folder the person's own Snes9x uses.
    let own = f.root.join("their-sram");
    fs::create_dir_all(&own).unwrap();
    fs::write(
        f.root.join("user-config/snes9x/snes9x.conf"),
        format!("[Files]\nSRAMDirectory = {}\n", own.display()),
    )
    .unwrap();
    let second = own.join(beside.file_name().unwrap());
    fs::write(&beside, b"beside the game").unwrap();
    fs::write(&second, b"in their snes9x folder").unwrap();
    fs::write(&inside, b"emuwiz own").unwrap();
    let rows = beside_game_items(&f.rom, "snes:abc", &f.roots);
    let first = rows
        .iter()
        .find(|r| r.outside == beside)
        .expect("first row")
        .clone();
    let other = rows
        .iter()
        .find(|r| r.outside == second)
        .expect("second row")
        .clone();
    let used = |item: &BesideItem| {
        use_beside_item_with(
            &f.rom,
            "snes:abc",
            &f.roots,
            &item.outside,
            &closed(&f),
            Some(item),
        )
    };
    used(&first).expect("the first answer is carried out");
    assert_eq!(fs::read(&inside).unwrap(), b"beside the game");
    // The second row, as it was shown before the first answer, is stale: refused.
    let why = used(&other).expect_err("refused");
    assert!(why.contains("changed since you were asked"), "{why}");
    // After every answer the waiting saves are read again: the fresh row is
    // answerable, in the same window.
    let fresh = beside_game_items(&f.rom, "snes:abc", &f.roots)
        .into_iter()
        .find(|r| r.outside == second)
        .expect("still waiting, with the new fingerprints");
    used(&fresh).expect("the fresh row is carried out");
    assert_eq!(fs::read(&inside).unwrap(), b"in their snes9x folder");
}

/// Two of the person's saves of one game (one beside the game, one in their own
/// Snes9x folder) and no save of EmuWiz's yet, with dates two years apart.
fn old_beside_new_elsewhere(f: &Fixture) -> (PathBuf, PathBuf) {
    let own = f.root.join("their-sram");
    fs::create_dir_all(&own).unwrap();
    fs::write(
        f.root.join("user-config/snes9x/snes9x.conf"),
        format!("[Files]\nSRAMDirectory = {}\n", own.display()),
    )
    .unwrap();
    let old = f.rom.with_extension("srm");
    let new = own.join(old.file_name().unwrap());
    fs::write(&old, b"progress from 2023").unwrap();
    fs::write(&new, b"progress from 2025").unwrap();
    set_time(&old, 1_700_000_000); // 14 Nov 2023
    set_time(&new, 1_766_000_000); // 17 Dec 2025
    (old, new)
}

fn set_time(path: &Path, unix: u64) {
    let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(unix);
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(at)
        .unwrap();
}

fn import(f: &Fixture, row: &BesideItem) {
    use_beside_item_with(
        &f.rom,
        "snes:abc",
        &f.roots,
        &row.outside,
        &closed(f),
        Some(row),
    )
    .expect("the answer is carried out");
}

fn row_for(f: &Fixture, outside: &Path) -> BesideItem {
    beside_game_items(&f.rom, "snes:abc", &f.roots)
        .into_iter()
        .find(|row| row.outside == outside)
        .expect("a row for it")
}

#[test]
fn an_imported_old_save_keeps_the_date_of_its_progress_so_the_newer_one_is_the_newer() {
    let f = Fixture::new();
    let (old, new) = old_beside_new_elsewhere(&f);
    import(&f, &row_for(&f, &old));
    let row = row_for(&f, &new);
    // EmuWiz's copy was made just now, but its progress is from 2023.
    assert!(row.inside_is_copy);
    assert_eq!(row.inside_progress_unix, Some(1_700_000_000));
    assert!(row.outside_modified_unix > row.inside_progress_unix);
    // The copy's own file time is the moment of copying, and is left alone.
    assert!(row.inside_modified_unix > Some(1_766_000_000));
}

#[test]
fn once_the_game_has_been_played_since_its_own_date_counts_again() {
    let f = Fixture::new();
    let (old, new) = old_beside_new_elsewhere(&f);
    import(&f, &row_for(&f, &old));
    let inside = row_for(&f, &new).inside;
    // The game saves new progress into EmuWiz's file.
    fs::write(&inside, b"played on since").unwrap();
    set_time(&inside, 1_800_000_000);
    let row = row_for(&f, &new);
    assert!(!row.inside_is_copy);
    assert_eq!(row.inside_progress_unix, Some(1_800_000_000));
    assert!(row.inside_progress_unix > row.outside_modified_unix);
}

#[test]
fn a_copy_whose_source_date_was_not_recorded_has_no_date_and_so_no_mark() {
    let f = Fixture::new();
    let (old, new) = old_beside_new_elsewhere(&f);
    import(&f, &row_for(&f, &old));
    // As if it was copied in by an earlier version, which recorded no date.
    let save_dir = row_for(&f, &new).inside.parent().unwrap().to_path_buf();
    fs::remove_file(save_dir.join(COPIED_RECORD)).unwrap();
    let row = row_for(&f, &new);
    assert!(row.inside_is_copy);
    assert_eq!(row.inside_progress_unix, None);
}

#[test]
fn the_first_automatic_copy_records_where_it_came_from() {
    let f = Fixture::new();
    let (_, inside) = seeded(&f);
    let copied = copied_from(inside.parent().unwrap());
    let from = copied
        .get(&hex(&Sha256::digest(b"v1")))
        .expect("recorded at the copy");
    assert!(from.is_some());
}

#[test]
fn an_old_copy_put_back_keeps_its_true_date_but_a_save_a_restore_wrote_has_none() {
    let f = Fixture::new();
    let (old, new) = old_beside_new_elsewhere(&f);
    import(&f, &row_for(&f, &old));
    let inside = row_for(&f, &new).inside;
    // The game plays on: its own write, in 2025.
    fs::write(&inside, b"played by the game").unwrap();
    set_time(&inside, 1_740_000_000);
    // Taking over the newer save keeps the played one first (a snapshot).
    import(&f, &row_for(&f, &new));
    // The person's newer save moves on, so a question is open again.
    fs::write(&new, b"even newer").unwrap();
    set_time(&new, 1_770_000_000);

    // Restore of the first copy: its bytes are back with the time of the restore.
    fs::write(&inside, b"progress from 2023").unwrap();
    let row = row_for(&f, &new);
    assert!(row.inside_is_copy);
    assert_eq!(row.inside_progress_unix, Some(1_700_000_000)); // not the restore's time

    // The game-written save, put back by a restore: the receipt says so.
    fs::write(&inside, b"played by the game").unwrap();
    let receipts = f.roots.data_dir.join("restore-receipts");
    fs::create_dir_all(&receipts).unwrap();
    let receipt = receipts.join("restore-1.json");
    fs::write(
        &receipt,
        serde_json::json!({
            "target_binding": { "target_path": inside },
            "post_restore_actual_sha256": hex(&Sha256::digest(b"played by the game")),
        })
        .to_string(),
    )
    .unwrap();
    let row = row_for(&f, &new);
    assert!(!row.inside_is_copy);
    assert_eq!(row.inside_progress_unix, None, "no date, so no newest mark");

    // A snapshot of bytes already there is no write: with no receipt the game's
    // own time counts, although a snapshot of these bytes exists.
    fs::remove_file(&receipt).unwrap();
    set_time(&inside, 1_780_000_000);
    let row = row_for(&f, &new);
    assert_eq!(row.inside_progress_unix, Some(1_780_000_000));
}

#[test]
fn a_receipt_made_under_a_linked_folder_is_still_recognised() {
    let f = Fixture::new();
    let (old, new) = old_beside_new_elsewhere(&f);
    import(&f, &row_for(&f, &old));
    let inside = row_for(&f, &new).inside;
    fs::write(&inside, b"played by the game").unwrap();
    set_time(&inside, 1_740_000_000);
    fs::write(&new, b"even newer").unwrap();
    set_time(&new, 1_770_000_000);
    // The receipt names the save through a link to EmuWiz's data folder.
    let link = f.root.join("data-link");
    std::os::unix::fs::symlink(&f.roots.data_dir, &link).unwrap();
    let through_link = link.join(inside.strip_prefix(&f.roots.data_dir).unwrap());
    assert_ne!(through_link, inside);
    let receipts = f.roots.data_dir.join("restore-receipts");
    fs::create_dir_all(&receipts).unwrap();
    fs::write(
        receipts.join("restore-1.json"),
        serde_json::json!({
            "target_binding": { "target_path": through_link },
            "post_restore_actual_sha256": hex(&Sha256::digest(b"played by the game")),
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(row_for(&f, &new).inside_progress_unix, None);
}

#[test]
fn a_receipt_whose_place_cannot_be_resolved_but_whose_file_name_is_the_same_means_no_date() {
    let f = Fixture::new();
    let (old, new) = old_beside_new_elsewhere(&f);
    import(&f, &row_for(&f, &old));
    let inside = row_for(&f, &new).inside;
    fs::write(&inside, b"played by the game").unwrap();
    set_time(&inside, 1_740_000_000);
    fs::write(&new, b"even newer").unwrap();
    set_time(&new, 1_770_000_000);
    let gone = Path::new("/no/longer/here").join(inside.file_name().unwrap());
    let receipts = f.roots.data_dir.join("restore-receipts");
    fs::create_dir_all(&receipts).unwrap();
    fs::write(
        receipts.join("restore-1.json"),
        serde_json::json!({
            "target_binding": { "target_path": gone },
            "post_restore_actual_sha256": hex(&Sha256::digest(b"played by the game")),
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(row_for(&f, &new).inside_progress_unix, None);
    // A receipt for a different file name is no business of this save.
    fs::write(
        receipts.join("restore-1.json"),
        serde_json::json!({
            "target_binding": { "target_path": "/no/longer/here/Other.srm" },
            "post_restore_actual_sha256": hex(&Sha256::digest(b"played by the game")),
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(row_for(&f, &new).inside_progress_unix, Some(1_740_000_000));
}

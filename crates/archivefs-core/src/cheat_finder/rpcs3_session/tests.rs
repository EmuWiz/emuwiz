use super::*;

fn emulator(output: Output) -> Rpcs3Emulator {
    Rpcs3Emulator::new(
        Rpcs3Flatpak {
            flatpak: "/usr/bin/flatpak".into(),
            user_dir: "/home/x/.local/share/flatpak".into(),
            commit: "0".repeat(64),
            devices: Devices::Hidden,
            protect: Vec::new(),
            extra_options: Vec::new(),
        },
        Rpcs3Files {
            dev_flash: "/nowhere/dev_flash".into(),
            exdata: None,
            savedata: None,
            update_installed: false,
        },
        "NPEB00526",
        output,
    )
}

#[test]
fn settings_name_the_socket_in_the_session_and_nothing_else_of_the_players() {
    let e = emulator(Output::AsPlayed);
    let text = e.settings(Path::new("/run/s/gdb.sock")).unwrap();
    assert!(text.contains("GDB Server: \"/run/s/gdb.sock\""));
    assert!(text.contains("Automatically start games after boot: true"));
    assert!(!text.contains("Renderer"));
}

#[test]
fn a_test_session_draws_nothing_and_a_graphics_test_uses_the_card() {
    let silent = emulator(Output::Silent)
        .settings(Path::new("/s/g"))
        .unwrap();
    assert!(silent.contains("Video:\n  Renderer: \"Null\""));
    let card = emulator(Output::Graphics)
        .settings(Path::new("/s/g"))
        .unwrap();
    assert!(card.contains("Renderer: \"Vulkan\"") && card.contains("Audio:\n  Renderer: \"Null\""));
}

#[test]
fn a_path_the_settings_cannot_hold_is_refused() {
    assert!(quoted(Path::new("/a\"b")).is_err());
    assert!(quoted(Path::new("/a\nb")).is_err());
}

#[test]
fn without_saves_of_the_players_only_a_fresh_start_is_offered() {
    let mut e = emulator(Output::Silent);
    assert_eq!(e.save_choices(), vec![SaveChoice::Fresh]);
    let r = e.prepare(
        Path::new("/tmp/none"),
        Path::new("/g"),
        SaveChoice::PlayersCopies,
    );
    assert!(r.is_err());
}

#[test]
fn only_this_games_saves_are_copied_and_the_originals_are_untouched() {
    let root = std::env::temp_dir().join(format!("rpcs3-saves-{}", std::process::id()));
    let own = root.join("savedata");
    std::fs::create_dir_all(own.join("NPEB00526-AUTO/x")).unwrap();
    std::fs::write(own.join("NPEB00526-AUTO/x/data"), b"progress").unwrap();
    std::fs::create_dir_all(own.join("NPEH00050-OTHER")).unwrap();
    let mut e = emulator(Output::Silent);
    e.files.savedata = Some(own.clone());
    assert_eq!(
        e.save_choices(),
        vec![SaveChoice::PlayersCopies, SaveChoice::Fresh]
    );
    let into = root.join("session/savedata");
    e.bring_saves(&into).unwrap();
    assert_eq!(
        std::fs::read(into.join("NPEB00526-AUTO/x/data")).unwrap(),
        b"progress"
    );
    assert!(!into.join("NPEH00050-OTHER").exists());
    assert_eq!(
        std::fs::read(own.join("NPEB00526-AUTO/x/data")).unwrap(),
        b"progress"
    );
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_title_id_must_be_plain() {
    assert!(plain_title("NPEB00526"));
    assert!(!plain_title("../x"));
    assert!(!plain_title(""));
}

#[test]
fn copying_a_tree_refuses_a_link() {
    let root = std::env::temp_dir().join(format!("rpcs3-copy-{}", std::process::id()));
    let from = root.join("from");
    std::fs::create_dir_all(from.join("d")).unwrap();
    std::fs::write(from.join("d/a"), b"x").unwrap();
    copy_tree(&from, &root.join("ok")).unwrap();
    assert_eq!(std::fs::read(root.join("ok/d/a")).unwrap(), b"x");
    std::os::unix::fs::symlink("/etc", from.join("link")).unwrap();
    assert!(copy_tree(&from, &root.join("bad")).is_err());
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_disc_or_folder_game_shares_its_own_folder_and_a_lone_program_only_itself() {
    let game = |p: &str| game_root(Path::new(p));
    assert_eq!(
        game("/mnt/games/ps3/NPEB00526/PS3_GAME/USRDIR/EBOOT.BIN"),
        Path::new("/mnt/games/ps3/NPEB00526")
    );
    assert_eq!(
        game("/mnt/games/ps3/NPEB00526/USRDIR/EBOOT.BIN"),
        Path::new("/mnt/games/ps3/NPEB00526")
    );
    // A lone program, or a place too short to be a game's folder: itself.
    assert_eq!(
        game("/mnt/games/ps3/EBOOT.BIN"),
        Path::new("/mnt/games/ps3/EBOOT.BIN")
    );
    assert_eq!(
        game("/a/PS3_GAME/USRDIR/EBOOT.BIN"),
        Path::new("/a/PS3_GAME/USRDIR/EBOOT.BIN")
    );
    assert_eq!(
        game("/home/me/USRDIR/EBOOT.BIN"),
        Path::new("/home/me/USRDIR/EBOOT.BIN")
    );
}

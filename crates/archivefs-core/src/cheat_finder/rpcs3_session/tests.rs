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

fn tree(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("rpcs3-share-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::canonicalize(&d).unwrap()
}

fn game_at(root: &Path, with_sfo: bool, with_ps3_game: bool) -> PathBuf {
    let game = if with_ps3_game {
        root.join("PS3_GAME")
    } else {
        root.to_path_buf()
    };
    std::fs::create_dir_all(game.join("USRDIR")).unwrap();
    std::fs::write(game.join("USRDIR/EBOOT.BIN"), b"x").unwrap();
    if with_sfo {
        std::fs::write(game.join("PARAM.SFO"), b"x").unwrap();
    }
    game.join("USRDIR/EBOOT.BIN")
}

#[test]
fn only_the_games_own_folder_is_shared() {
    let d = tree("own");
    // A disc layout inside a big library folder: PS3_GAME only, never Games.
    let eboot = game_at(&d.join("Games/Disc"), true, true);
    let (program, share) = game_share(&eboot).unwrap();
    assert_eq!(
        (program, share),
        (eboot.clone(), d.join("Games/Disc/PS3_GAME"))
    );
    // Without the game's own PARAM.SFO nothing wider than the program.
    let bare = game_at(&d.join("Games/NoSfo"), false, true);
    assert_eq!(game_share(&bare).unwrap().1, bare);
    // A PSN-style folder with its own PARAM.SFO.
    let psn = game_at(&d.join("Games/Psn"), true, false);
    assert_eq!(game_share(&psn).unwrap().1, d.join("Games/Psn"));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_symlinked_game_is_judged_by_where_it_really_is() {
    let d = tree("link");
    let real = game_at(&d.join("elsewhere/Real"), true, true);
    std::os::unix::fs::symlink(d.join("elsewhere/Real"), d.join("shortcut")).unwrap();
    let (program, share) = game_share(&d.join("shortcut/PS3_GAME/USRDIR/EBOOT.BIN")).unwrap();
    assert_eq!(program, real);
    assert_eq!(share, d.join("elsewhere/Real/PS3_GAME"));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn the_home_folder_and_what_holds_it_are_never_shared() {
    let d = tree("home");
    let home = d.join("home/x");
    let eboot = game_at(&home, true, false);
    // A game folder that is the home folder: the program alone.
    assert_eq!(game_share_with(&eboot, Some(&home)).unwrap().1, eboot);
    // A game folder that holds the home folder: the program alone.
    let held = game_at(&d.join("lib/Holder"), true, false);
    let inside = d.join("lib/Holder/me");
    std::fs::create_dir_all(&inside).unwrap();
    assert_eq!(game_share_with(&held, Some(&inside)).unwrap().1, held);
    // Another home: the game's folder.
    assert_eq!(
        game_share_with(&held, Some(&d.join("home/x"))).unwrap().1,
        d.join("lib/Holder")
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_missing_program_is_refused() {
    assert!(game_share(Path::new("/nonexistent/PS3_GAME/USRDIR/EBOOT.BIN")).is_err());
}

#[test]
fn the_welcome_window_is_switched_off_in_the_sessions_own_profile_only() {
    let d = tree("gui");
    write_gui_settings(&d).unwrap();
    let ini = std::fs::read_to_string(d.join("GuiConfigs/CurrentSettings.ini")).unwrap();
    assert_eq!(ini, "[main_window]\ninfoBoxEnabledWelcome=false\n");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn only_this_games_licences_are_copied_and_none_found_is_said() {
    let root = tree("licences");
    let exdata = root.join("exdata");
    std::fs::create_dir_all(&exdata).unwrap();
    std::fs::write(exdata.join("EP0001-NPEB00526_00-AAAA.rap"), b"mine").unwrap();
    std::fs::write(exdata.join("EP0002-NPEH00050_00-BBBB.rap"), b"other").unwrap();
    let mut e = emulator(Output::Silent);
    e.files.exdata = Some(exdata.clone());
    let into = root.join("session/exdata");
    std::fs::create_dir_all(&into).unwrap();
    assert_eq!(e.bring_licences(&into).unwrap(), 1);
    assert!(into.join("EP0001-NPEB00526_00-AAAA.rap").exists());
    assert!(!into.join("EP0002-NPEH00050_00-BBBB.rap").exists());
    // None for this game: nothing copied, and the count says so.
    std::fs::remove_file(exdata.join("EP0001-NPEB00526_00-AAAA.rap")).unwrap();
    let empty_into = root.join("session/exdata2");
    std::fs::create_dir_all(&empty_into).unwrap();
    assert_eq!(e.bring_licences(&empty_into).unwrap(), 0);
    assert!(NO_LICENCE.contains("no licence file for this game"));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn the_wait_says_what_it_waits_for_the_question_hint_from_the_first_try_and_the_licence() {
    let scratch = tree("waiting");
    // No socket yet: plain words, the clock has started with this first try.
    let mut e = emulator(Output::AsPlayed);
    e.no_licence = true;
    let first = e.connect(&scratch, Instant::now()).err().unwrap();
    assert!(first.contains("has not opened its debugger yet"), "{first}");
    assert!(first.contains(NO_LICENCE), "{first}");
    assert!(!first.contains(QUESTION_HINT), "not yet: {first}");
    // Ten seconds on, before any game is loaded: the question hint comes.
    e.waiting_since = Some(Instant::now() - QUESTION_AFTER - Duration::from_secs(1));
    let later = e.connect(&scratch, Instant::now()).err().unwrap();
    assert!(later.contains(QUESTION_HINT), "{later}");
    // A session with no window is never told to look for one.
    let mut silent = emulator(Output::Silent);
    silent.waiting_since = Some(Instant::now() - QUESTION_AFTER - Duration::from_secs(1));
    let said = silent.connect(&scratch, Instant::now()).err().unwrap();
    assert!(
        !said.contains(QUESTION_HINT) && !said.contains(NO_LICENCE),
        "{said}"
    );
    // A start that fails for another reason still says the licence.
    assert_eq!(e.failure_note().as_deref(), Some(NO_LICENCE));
    assert_eq!(silent.failure_note(), None);
    std::fs::remove_dir_all(&scratch).unwrap();
}

#[test]
fn a_socket_that_exists_but_never_answers_still_says_the_licence_and_the_hint() {
    let scratch = tree("silent-socket");
    // RPCS3's debugger socket is there, but nothing answers on it.
    let listener = std::os::unix::net::UnixListener::bind(scratch.join(DEBUGGER)).unwrap();
    let mut e = emulator(Output::AsPlayed);
    e.no_licence = true;
    e.waiting_since = Some(Instant::now() - QUESTION_AFTER - Duration::from_secs(1));
    let said = e.connect(&scratch, Instant::now()).err().unwrap();
    assert!(said.contains("has not answered yet"), "{said}");
    assert!(
        said.contains(NO_LICENCE) && said.contains(QUESTION_HINT),
        "{said}"
    );
    drop(listener);
    std::fs::remove_dir_all(&scratch).unwrap();
}

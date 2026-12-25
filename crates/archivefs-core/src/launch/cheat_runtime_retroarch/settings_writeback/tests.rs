use super::*;

const REAL: &str = "video_fullscreen = \"false\"\naudio_volume = \"0.000000\"\n\
input_player1_a = \"x\"\ncheat_database_path = \"/home/p/cheats\"\n";

struct Case {
    _d: tempfile::TempDir,
    w: SettingsWriteback,
}

fn case() -> Case {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("launch");
    fs::create_dir_all(root.join("profile")).unwrap();
    let real = d.path().join("retroarch.cfg");
    fs::write(&real, REAL).unwrap();
    let launched = "video_fullscreen = \"false\"\naudio_volume = \"0.000000\"\n\
input_player1_a = \"x\"\n# --- generated ---\ncheat_database_path = \"LAUNCH/cheats\"\n\
config_save_on_exit = \"true\"\n"
        .replace("LAUNCH", &root.to_string_lossy());
    let copy = root.join("profile/retroarch.cfg");
    fs::write(&copy, &launched).unwrap();
    Case {
        w: SettingsWriteback {
            copy,
            real,
            launched,
            real_sha256: sha256(REAL.as_bytes()),
            owned: vec!["cheat_database_path".into(), "config_save_on_exit".into()],
            launch_root: root,
            backup_dir: d.path().join("backups"),
            home: Some(d.path().join("home")),
            kept_dir: d.path().join("kept"),
            game: "Contra (USA)".into(),
            override_paths: None,
            absent_at_launch: false,
            template: String::new(),
        },
        _d: d,
    }
}

/// What RetroArch would save on exit after the person changed settings.
fn played(c: &Case, edits: &[(&str, &str)]) {
    let mut text = c.w.launched.clone();
    for (k, v) in edits {
        let mut out = String::new();
        let mut found = false;
        for line in text.lines() {
            if line.starts_with(&format!("{k} ")) {
                out.push_str(&format!("{k} = \"{v}\"\n"));
                found = true;
            } else {
                out.push_str(line);
                out.push('\n');
            }
        }
        if !found {
            out.push_str(&format!("{k} = \"{v}\"\n"));
        }
        text = out;
    }
    fs::write(&c.w.copy, text).unwrap();
}

#[test]
fn settings_changed_during_play_reach_the_players_file_with_a_backup() {
    let c = case();
    played(
        &c,
        &[
            ("video_fullscreen", "true"),
            ("audio_volume", "-3.000000"),
            // Never written back: owned by the launch.
            ("cheat_database_path", "/elsewhere"),
            ("config_save_on_exit", "false"),
            // A setting the file does not have: added at the end.
            ("menu_driver", "ozone"),
        ],
    );
    let r = write_back(&c.w);
    let Writeback::Saved { keys, backup } = &r else {
        panic!("{r:?}");
    };
    assert_eq!(keys, &["video_fullscreen", "audio_volume", "menu_driver"]);
    assert_eq!(fs::read_to_string(backup).unwrap(), REAL);
    assert_eq!(
        fs::metadata(backup).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let now = fs::read_to_string(&c.w.real).unwrap();
    assert_eq!(
        now,
        "video_fullscreen = \"true\"\naudio_volume = \"-3.000000\"\ninput_player1_a = \"x\"\n\
cheat_database_path = \"/home/p/cheats\"\nmenu_driver = \"ozone\"\n"
    );
    assert!(r.words().contains("video_fullscreen"));
}

#[test]
fn nothing_is_written_when_nothing_changed_or_only_launch_keys_did() {
    let c = case();
    assert_eq!(write_back(&c.w), Writeback::NothingChanged);
    played(
        &c,
        &[
            ("cheat_database_path", "/x"),
            ("config_save_on_exit", "false"),
        ],
    );
    assert_eq!(write_back(&c.w), Writeback::NothingChanged);
    assert_eq!(fs::read_to_string(&c.w.real).unwrap(), REAL);
    assert!(!c.w.backup_dir.exists());
}

/// Decided per setting (ORACLE 2026-12-23): RetroArch rewrites its whole
/// file at every exit, so another change to the file says nothing about
/// this setting. Only the setting itself, changed meanwhile, keeps its newer
/// value; the one from play is kept aside, never lost.
#[test]
fn a_file_changed_meanwhile_keeps_only_a_newer_value_and_a_link_is_never_written() {
    let c = case();
    played(
        &c,
        &[("video_fullscreen", "true"), ("audio_volume", "-3.000000")],
    );
    // Elsewhere meanwhile: another setting added, and the volume changed.
    let other = format!("{REAL}menu_driver = \"rgui\"\n").replace(
        "audio_volume = \"0.000000\"",
        "audio_volume = \"-9.000000\"",
    );
    fs::write(&c.w.real, &other).unwrap();
    let r = write_back(&c.w);
    let Writeback::KeptAside {
        saved, kept, file, ..
    } = &r
    else {
        panic!("{r:?}");
    };
    assert_eq!(saved, &["video_fullscreen"]);
    assert_eq!(kept, &["audio_volume"]);
    let now = fs::read_to_string(&c.w.real).unwrap();
    assert!(now.contains("video_fullscreen = \"true\""), "{now}");
    assert!(
        now.contains("audio_volume = \"-9.000000\""),
        "the newer value stays: {now}"
    );
    assert!(now.contains("menu_driver = \"rgui\""), "{now}");
    assert_eq!(
        fs::metadata(file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&c.w.kept_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    // The words name settings, never a value.
    assert!(!r.words().contains("-3.000000") && !r.words().contains("-9.000000"));
    // Again: nothing more is written and nothing more is kept.
    let before = fs::read_to_string(&c.w.real).unwrap();
    let again = write_back(&c.w);
    assert!(
        matches!(again, Writeback::KeptAside { ref saved, .. } if saved.is_empty())
            || again == Writeback::NothingChanged,
        "{again:?}"
    );
    assert_eq!(fs::read_to_string(&c.w.real).unwrap(), before);
    assert_eq!(fs::read_dir(&c.w.kept_dir).unwrap().count(), 1, "kept once");
    // A link in place of the file: never followed.
    fs::remove_file(&c.w.real).unwrap();
    let target = c.w.backup_dir.with_file_name("target.cfg");
    fs::write(&target, REAL).unwrap();
    std::os::unix::fs::symlink(&target, &c.w.real).unwrap();
    assert!(matches!(write_back(&c.w), Writeback::NotSaved(_)));
    assert_eq!(fs::read_to_string(&target).unwrap(), REAL);
}

#[test]
fn cheat_memory_access_and_launch_settings_are_never_written_back() {
    let c = case();
    let mut launched = c.w.launched.clone();
    launched.push_str("stdin_cmd_enable = \"false\"\nnetwork_cmd_enable = \"false\"\n");
    let real = format!("{REAL}stdin_cmd_enable = \"false\"\nnetwork_cmd_enable = \"false\"\n");
    fs::write(&c.w.real, &real).unwrap();
    let w = SettingsWriteback {
        launched: launched.clone(),
        real_sha256: sha256(real.as_bytes()),
        owned: Vec::new(),
        ..c.w.clone()
    };
    fs::write(
        &w.copy,
        launched
            .replace(
                "stdin_cmd_enable = \"false\"",
                "stdin_cmd_enable = \"true\"",
            )
            .replace(
                "network_cmd_enable = \"false\"",
                "network_cmd_enable = \"true\"",
            )
            .replace(
                "config_save_on_exit = \"true\"",
                "config_save_on_exit = \"false\"",
            ),
    )
    .unwrap();
    assert_eq!(write_back(&w), Writeback::NothingChanged);
    assert_eq!(fs::read_to_string(&w.real).unwrap(), real);
}

#[test]
fn save_on_exit_follows_the_players_own_setting() {
    use super::super::saves_settings_on_exit as on;
    assert!(on(None), "RetroArch's default");
    assert!(on(Some("video_driver = \"gl\"\n")));
    assert!(on(Some("config_save_on_exit = \"true\"\n")));
    assert!(!on(Some("config_save_on_exit = \"false\"\n")));
    assert!(!on(Some(
        "config_save_on_exit = \"true\"\nconfig_save_on_exit = false\n"
    )));
    assert!(on(Some("# config_save_on_exit = \"false\"\n")));
}

#[test]
fn global_core_options_stay_the_players_own() {
    use super::super::beside_the_settings as beside;
    let real = Path::new("/home/p/.config/retroarch/retroarch.cfg");
    let want = vec![(
        "core_options_path",
        "/home/p/.config/retroarch/retroarch-core-options.cfg".to_string(),
    )];
    assert_eq!(beside(None, real), want);
    assert_eq!(beside(Some("video_driver = \"gl\"\n"), real), want);
    assert_eq!(beside(Some("core_options_path = \"\"\n"), real), want);
    assert!(beside(Some("core_options_path = \"/x/all.opt\"\n"), real).is_empty());
}

/// Gambatte gate 3bf4796a (2026-12-03): RetroArch 1.21 rewrites the whole copy
/// on exit: keys sorted, comments and EmuWiz's marker gone, paths under HOME
/// as `~/…`, playlist paths moved to the copy's folder, `log_verbosity` from
/// `--verbose`. Only the person's genuine change reaches their file.
#[test]
fn a_real_retroarch_rewrite_writes_back_only_the_genuine_change() {
    let c = case();
    let home = c.w.home.clone().unwrap();
    let shaders = home.join("shaders");
    let real = format!(
        "{REAL}video_shader_dir = \"{}\"\ncontent_history_path = \"{}\"\nlog_verbosity = \"false\"\n",
        shaders.display(),
        home.join("history.lpl").display()
    );
    fs::write(&c.w.real, &real).unwrap();
    let launched = format!(
        "{real}# --- generated ---\ncheat_database_path = \"{}\"\nconfig_save_on_exit = \"true\"\n",
        c.w.launch_root.join("cheats").display()
    );
    let w = SettingsWriteback {
        launched,
        real_sha256: sha256(real.as_bytes()),
        ..c.w.clone()
    };
    // Sorted, no comments, `~/` for HOME, history moved to the copy's folder,
    // verbose logging on, and one real change: the audio volume.
    let rewritten = format!(
        "audio_volume = \"-6.000000\"\ncheat_database_path = \"{}\"\nconfig_save_on_exit = \"true\"\n\
content_history_path = \"{}\"\ninput_player1_a = \"x\"\nlog_verbosity = \"true\"\n\
video_fullscreen = \"false\"\nvideo_shader_dir = \"~/shaders\"\n",
        w.launch_root.join("cheats").display(),
        w.launch_root.join("profile/content_history.lpl").display()
    );
    fs::write(&w.copy, &rewritten).unwrap();
    assert_eq!(
        changed(&w, &rewritten, &real),
        vec![("audio_volume".to_string(), "-6.000000".to_string())]
    );
    let Writeback::Saved { keys, .. } = write_back(&w) else {
        panic!("the volume change is saved")
    };
    assert_eq!(keys, vec!["audio_volume".to_string()]);
    let now = fs::read_to_string(&w.real).unwrap();
    assert!(now.contains("audio_volume = \"-6.000000\""), "{now}");
    for kept in [
        format!("video_shader_dir = \"{}\"", shaders.display()),
        format!(
            "content_history_path = \"{}\"",
            home.join("history.lpl").display()
        ),
        "log_verbosity = \"false\"".to_string(),
        "cheat_database_path = \"/home/p/cheats\"".to_string(),
    ] {
        assert!(now.contains(&kept), "{kept} kept in {now}");
    }
    assert!(!now.contains(&*w.launch_root.to_string_lossy()), "{now}");
}

#[test]
fn a_home_path_is_the_same_folder_however_it_is_spelled() {
    let home = Path::new("/h/u");
    assert_eq!(expanded("~/ra/saves", Some(home)), "/h/u/ra/saves");
    assert_eq!(expanded("~", Some(home)), "/h/u");
    assert_eq!(expanded("~other/x", Some(home)), "~other/x");
    assert_eq!(expanded("~/x", None), "~/x");
    assert_eq!(expanded("/abs", Some(home)), "/abs");
}

/// Owner 2026-12-03 (Option B): temporary cheat settings never reach the
/// person's own file, even when their file has the key and play changed it,
/// and even when the launch did not list the key as its own.
#[test]
fn no_cheat_setting_ever_reaches_the_players_file() {
    let c = case();
    let keys = [
        "cheat_database_path",
        "apply_cheats_after_load",
        "apply_cheats_after_toggle",
        "auto_overrides_enable",
    ];
    let mut real = REAL.replace("cheat_database_path = \"/home/p/cheats\"\n", "");
    for k in keys {
        real.push_str(&format!("{k} = \"false\"\n"));
    }
    fs::write(&c.w.real, &real).unwrap();
    let w = SettingsWriteback {
        launched: real.clone(),
        real_sha256: sha256(real.as_bytes()),
        owned: Vec::new(),
        ..c.w.clone()
    };
    let mut now = real.clone();
    for k in keys {
        now = now.replace(&format!("{k} = \"false\""), &format!("{k} = \"true\""));
    }
    fs::write(&w.copy, &now).unwrap();
    assert_eq!(changed(&w, &now, &real), Vec::new());
    assert_eq!(write_back(&w), Writeback::NothingChanged);
    assert_eq!(fs::read_to_string(&w.real).unwrap(), real);
}

/// Review of Option B (2026-12-03): a `~/` path into the launch's own folder is
/// that folder and is never written; with the home unknown, no `~` value is.
#[test]
fn a_tilde_path_into_the_launch_folder_or_with_no_known_home_is_never_written() {
    let c = case();
    let real = format!("{REAL}video_shader_dir = \"/elsewhere/shaders\"\n");
    fs::write(&c.w.real, &real).unwrap();
    let parent = c.w.launch_root.parent().unwrap().to_path_buf();
    for (home, value) in [
        (Some(parent), "~/launch/profile/shaders"),
        (None, "~/shaders"),
    ] {
        let w = SettingsWriteback {
            launched: real.clone(),
            real_sha256: sha256(real.as_bytes()),
            home,
            ..c.w.clone()
        };
        let now = real.replace("/elsewhere/shaders", value);
        fs::write(&w.copy, &now).unwrap();
        assert_eq!(changed(&w, &now, &real), Vec::new(), "{value}");
        assert_eq!(write_back(&w), Writeback::NothingChanged, "{value}");
        assert_eq!(fs::read_to_string(&w.real).unwrap(), real);
    }
}

/// A short hand-written file: RetroArch saves all its settings into the copy,
/// so a setting the person switched on that their file lacks (the frame
/// counter) must reach their file, after their own lines and comments.
#[test]
fn a_setting_missing_from_a_short_file_is_added_at_the_end() {
    let c = case();
    let real = format!("# my settings\n{REAL}").trim_end().to_string(); // no final newline
    fs::write(&c.w.real, &real).unwrap();
    let w = SettingsWriteback {
        launched: c.w.launched.clone(),
        real_sha256: sha256(real.as_bytes()),
        ..c.w.clone()
    };
    played(&c, &[("fps_show", "true"), ("video_vsync", "true")]);
    assert!(!unchanged_since_launch(&w), "a new setting is a change");
    let r = write_back(&w);
    let Writeback::Saved { keys, .. } = &r else {
        panic!("{r:?}");
    };
    assert_eq!(keys, &["fps_show", "video_vsync"]);
    let now = fs::read_to_string(&w.real).unwrap();
    assert!(now.starts_with("# my settings\nvideo_fullscreen"), "{now}");
    assert!(
        now.ends_with("cheat_database_path = \"/home/p/cheats\"\nfps_show = \"true\"\nvideo_vsync = \"true\"\n"),
        "{now}"
    );
    // Again: nothing more.
    assert_eq!(write_back(&w), Writeback::NothingChanged);
}

/// A file that already has everything is not "changed" by a play that
/// changed nothing, and the launch does not wait for it.
#[test]
fn a_complete_file_and_an_unchanged_play_is_nothing_changed() {
    let c = case();
    played(&c, &[]);
    assert!(unchanged_since_launch(&c.w));
    assert_eq!(write_back(&c.w), Writeback::NothingChanged);
}

/// Excluded settings are never added: the launch's own and the ones naming
/// the launch's folder (also as `~/`).
#[test]
fn excluded_settings_are_never_added_to_a_short_file() {
    let c = case();
    let root = c.w.launch_root.to_string_lossy().into_owned();
    played(
        &c,
        &[
            ("screenshot_directory", &format!("{root}/shots")),
            ("log_dir", &format!("{root}/logs")),
            ("stdin_cmd_enable", "true"),
            ("libretro_directory", "/x"),
            ("fps_show", "true"),
        ],
    );
    let r = write_back(&c.w);
    let Writeback::Saved { keys, .. } = &r else {
        panic!("{r:?}");
    };
    assert_eq!(keys, &["fps_show"]);
    let now = fs::read_to_string(&c.w.real).unwrap();
    for never in [&root, "stdin_cmd_enable", "libretro_directory"] {
        assert!(!now.contains(never), "{never} reached the file: {now}");
    }
}

/// A file that pulls in another one may have the setting there: nothing is
/// added, and what it has is still kept up to date.
#[test]
fn a_file_with_an_include_gets_no_added_settings() {
    let c = case();
    let real = format!("#include \"more.cfg\"\n{REAL}");
    fs::write(&c.w.real, &real).unwrap();
    let w = SettingsWriteback {
        real_sha256: sha256(real.as_bytes()),
        ..c.w.clone()
    };
    played(&c, &[("fps_show", "true"), ("video_fullscreen", "true")]);
    let r = write_back(&w);
    let Writeback::Partly { done, left } = &r else {
        panic!("{r:?}");
    };
    assert!(left.include_held_back);
    assert!(matches!(&**done, Writeback::Saved { keys, .. } if keys == &["video_fullscreen"]));
    assert!(!fs::read_to_string(&w.real).unwrap().contains("fps_show"));
    assert!(r.words().contains("#include"), "{}", r.words());
    // Said once per file: the next play with nothing else to save is plain
    // "nothing changed", not the same sentence again.
    played(&c, &[("fps_show", "true")]);
    fs::write(&w.real, &real).unwrap();
    assert_eq!(write_back(&w), Writeback::NothingChanged);
}

/// The first time nothing else changed, the sentence is the whole answer, not
/// "nothing changed".
#[test]
fn an_include_file_with_nothing_else_to_save_is_told_once() {
    let c = case();
    let real = format!("#include \"more.cfg\"\n{REAL}");
    fs::write(&c.w.real, &real).unwrap();
    let w = SettingsWriteback {
        real_sha256: sha256(real.as_bytes()),
        ..c.w.clone()
    };
    played(&c, &[("fps_show", "true")]);
    let r = write_back(&w);
    assert!(
        matches!(&r, Writeback::Partly { done, .. } if **done == Writeback::NothingChanged),
        "{r:?}"
    );
    assert!(!r.words().contains("No RetroArch settings were changed"));
    assert_eq!(write_back(&w), Writeback::NothingChanged);
}

/// A setting the file got meanwhile (by hand or from RetroArch elsewhere)
/// with another value: the newer value stays and the one from play is kept.
#[test]
fn an_added_setting_that_appeared_meanwhile_keeps_the_newer_value() {
    let c = case();
    played(&c, &[("fps_show", "true")]);
    fs::write(&c.w.real, format!("{REAL}fps_show = \"false\"\n")).unwrap();
    let r = write_back(&c.w);
    let Writeback::KeptAside { saved, kept, .. } = &r else {
        panic!("{r:?}");
    };
    assert!(saved.is_empty());
    assert_eq!(kept, &["fps_show"]);
    assert!(
        fs::read_to_string(&c.w.real)
            .unwrap()
            .contains("fps_show = \"false\"")
    );
}

/// The words never list hundreds of names.
#[test]
fn a_long_list_of_saved_settings_is_counted_not_listed() {
    let keys: Vec<String> = (0..40).map(|n| format!("setting_{n}")).collect();
    let said = Writeback::Saved {
        keys,
        backup: PathBuf::from("/b/retroarch.cfg"),
    }
    .words();
    assert!(
        said.starts_with("Your RetroArch settings were saved"),
        "{said}"
    );
    assert!(
        said.contains("and 34 more") && !said.contains("setting_20"),
        "{said}"
    );
}

/// RetroArch writes many settings with no value: nothing to add, and a play
/// that changed nothing is still "nothing changed" with them in the copy.
#[test]
fn settings_without_a_value_are_nothing_to_add() {
    let c = case();
    played(
        &c,
        &[
            ("netplay_nickname", ""),
            ("cheevos_enable", ""),
            ("menu_driver", ""),
        ],
    );
    assert!(unchanged_since_launch(&c.w));
    assert_eq!(write_back(&c.w), Writeback::NothingChanged);
    assert_eq!(fs::read_to_string(&c.w.real).unwrap(), REAL);
    // After a first save, the same copy again is nothing changed.
    played(&c, &[("fps_show", "true"), ("netplay_nickname", "")]);
    assert!(matches!(write_back(&c.w), Writeback::Saved { .. }));
    let saved = fs::read_to_string(&c.w.real).unwrap();
    let w = SettingsWriteback {
        launched: saved.clone(),
        real_sha256: sha256(saved.as_bytes()),
        ..c.w.clone()
    };
    assert!(unchanged_since_launch(&w));
}

/// An account value changed during play is never copied into the person's
/// file and never kept aside; only its name is said, once, in words.
#[test]
fn an_account_setting_changed_in_play_is_named_and_never_copied_or_kept_aside() {
    let c = case();
    played(&c, &[("cheevos_token", "tok-from-play")]);
    let r = write_back(&c.w);
    let Writeback::Partly { done, left } = &r else {
        panic!("{r:?}");
    };
    assert!(matches!(&**done, Writeback::NothingChanged));
    assert_eq!(left.not_carried, &["cheevos_token"]);
    assert_eq!(fs::read_to_string(&c.w.real).unwrap(), REAL);
    assert!(!r.words().contains("tok-from-play"), "{}", r.words());
    assert!(r.words().contains("cheevos_token"), "{}", r.words());
    // Other settings changed in the same play are still saved.
    let c = case();
    played(
        &c,
        &[("cheevos_token", "tok-from-play"), ("fps_show", "true")],
    );
    fs::write(&c.w.real, format!("{REAL}cheevos_token = \"tok-newer\"\n")).unwrap();
    let r = write_back(&c.w);
    let Writeback::Partly { done, left } = &r else {
        panic!("{r:?}");
    };
    assert!(matches!(&**done, Writeback::Saved { keys, .. } if keys == &["fps_show"]));
    assert_eq!(left.not_carried, &["cheevos_token"]);
    let now = fs::read_to_string(&c.w.real).unwrap();
    assert!(
        now.contains("tok-newer") && !now.contains("tok-from-play"),
        "{now}"
    );
    assert!(!r.words().contains("tok-"), "{}", r.words());
    assert!(
        !c.w.kept_dir.exists() || fs::read_dir(&c.w.kept_dir).unwrap().count() == 0,
        "no value is kept aside"
    );
}

/// Addresses that can carry a key or an account count as account settings.
#[test]
fn addresses_and_access_keys_are_account_settings() {
    for key in [
        "cheevos_password",
        "netplay_password",
        "video_stream_url",
        "ai_service_url",
        "cloud_sync_access_key_id",
        "cloud_sync_secret_access_key",
        "youtube_stream_key",
    ] {
        assert!(account_like(key), "{key}");
    }
    for key in ["video_fullscreen", "input_player1_a", "menu_driver"] {
        assert!(!account_like(key), "{key}");
    }
}

/// An override file in the configuration folder next to the player's file.
fn override_file(c: &Case, core: &str, name: &str, text: &str) {
    let dir = c.w.real.parent().unwrap().join("config").join(core);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(name), text).unwrap();
}

/// A value that came from a game, core or folder override (or a remap) is not
/// the player's: with a short file it is never added to the main file, and
/// nothing is said about it; the player's own change is still kept.
#[test]
fn an_override_value_is_never_added_to_a_short_file() {
    for (core, name, line) in [
        (
            "Genesis Plus GX",
            "Batman Returns (World).cfg",
            "video_font_size",
        ),
        ("Genesis Plus GX", "Genesis Plus GX.cfg", "video_font_size"),
        ("Genesis Plus GX", "Folder Name.cfg", "video_font_size"),
        (
            "Genesis Plus GX",
            "Batman Returns (World).rmp",
            "video_font_size",
        ),
    ] {
        let c = case();
        override_file(&c, core, name, &format!("{line} = \"61.000000\"\n"));
        played(&c, &[(line, "61.000000"), ("fps_show", "true")]);
        let r = write_back(&c.w);
        // Said short and first: a long debug text is cut in a CI report, and
        // the reason is what is needed. Names and reasons only, never values.
        let Writeback::Saved { keys, .. } = &r else {
            let kind = format!("{r:?}");
            let kind = kind.split(['{', '(']).next().unwrap_or("");
            panic!("{name}: not Saved but {kind}: {}", r.words());
        };
        assert_eq!(keys, &["fps_show"], "{name}");
        let now = fs::read_to_string(&c.w.real).unwrap();
        assert!(!now.contains(line), "{name}: {now}");
        // The value itself, never the bare digits: the words name the backup
        // (a clock-made name inside a random temporary folder), and "61" can
        // appear there by chance (found in a CI run).
        assert!(!r.words().contains("61.000000"), "{name}");
    }
}

/// A long file that lists the setting: RetroArch writes the override's value
/// on exit, which looks like a change; it is not written, and nothing said.
#[test]
fn an_override_value_is_not_written_over_a_listed_setting() {
    let c = case();
    override_file(&c, "Core", "Game.cfg", "audio_volume = \"-12.000000\"\n");
    played(&c, &[("audio_volume", "-12.000000")]);
    assert_eq!(write_back(&c.w), Writeback::NothingChanged);
    assert_eq!(fs::read_to_string(&c.w.real).unwrap(), REAL);
}

/// Changed during play and listed in an override: not guessed. The main file
/// stays as it is and the name is said (never a value).
#[test]
fn a_setting_the_player_changed_that_an_override_lists_is_left_and_named() {
    let c = case();
    override_file(&c, "Core", "Game.cfg", "audio_volume = \"-12.000000\"\n");
    played(
        &c,
        &[("audio_volume", "-3.000000"), ("video_fullscreen", "true")],
    );
    let r = write_back(&c.w);
    let Writeback::Partly { done, left } = &r else {
        panic!("{r:?}");
    };
    assert!(matches!(&**done, Writeback::Saved { keys, .. } if keys == &["video_fullscreen"]));
    assert_eq!(left.overridden, &["audio_volume"]);
    let now = fs::read_to_string(&c.w.real).unwrap();
    assert!(now.contains("audio_volume = \"0.000000\""), "{now}");
    assert!(r.words().contains("audio_volume"));
    assert!(!r.words().contains("-3.0") && !r.words().contains("-12.0"));
}

/// An override that exists but cannot be read: nothing it might cover is
/// added, and it is said; settings the file already lists are still kept.
#[test]
fn an_unreadable_override_stops_additions_and_is_said() {
    let c = case();
    let dir = c.w.real.parent().unwrap().join("config/Core");
    fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(&c.w.real, dir.join("Game.cfg")).unwrap();
    played(&c, &[("fps_show", "true"), ("video_fullscreen", "true")]);
    let r = write_back(&c.w);
    let Writeback::Partly { done, left } = &r else {
        panic!("{r:?}");
    };
    assert!(matches!(&**done, Writeback::Saved { keys, .. } if keys == &["video_fullscreen"]));
    assert!(left.override_unreadable);
    assert!(!fs::read_to_string(&c.w.real).unwrap().contains("fps_show"));
    assert!(r.words().contains("override"), "{}", r.words());
}

/// This start's own override files (this core, folder and game).
fn this_start(c: &Case) -> SettingsWriteback {
    SettingsWriteback {
        override_paths: override_paths_for(
            &c.w.real,
            &c.w.launched,
            "Core",
            Path::new("/games/Folder Name/This Game (World).zip"),
            None,
        ),
        ..c.w.clone()
    }
}

/// Another game's override lists the setting; the player changes it here:
/// it IS saved. This game's override lists it: it is not, and said by name.
#[test]
fn only_this_starts_overrides_keep_a_setting_out_of_the_main_file() {
    let c = case();
    override_file(
        &c,
        "Core",
        "Other Game (World).cfg",
        "audio_volume = \"-12.000000\"\n",
    );
    let w = this_start(&c);
    assert_eq!(
        w.override_paths.as_ref().map(Vec::len),
        Some(6),
        "core, folder and game, for settings and for remaps"
    );
    played(&c, &[("audio_volume", "-3.000000")]);
    let r = write_back(&w);
    assert!(
        matches!(&r, Writeback::Saved { keys, .. } if keys == &["audio_volume"]),
        "{r:?}"
    );
    // The same, with this game's own override listing it.
    let c = case();
    override_file(
        &c,
        "Core",
        "This Game (World).cfg",
        "audio_volume = \"-12.000000\"\n",
    );
    let w = this_start(&c);
    played(&c, &[("audio_volume", "-3.000000")]);
    let r = write_back(&w);
    let Writeback::Partly { left, .. } = &r else {
        panic!("{r:?}");
    };
    assert_eq!(left.overridden, &["audio_volume"]);
    assert_eq!(fs::read_to_string(&w.real).unwrap(), REAL);
}

/// The player saves a new override from RetroArch's menu during play: the
/// file did not exist at launch, and is at one of this start's paths.
#[test]
fn an_override_created_during_play_is_found() {
    let c = case();
    let w = this_start(&c);
    played(
        &c,
        &[("video_font_size", "61.000000"), ("fps_show", "true")],
    );
    override_file(
        &c,
        "Core",
        "This Game (World).cfg",
        "video_font_size = \"61.000000\"\n",
    );
    let r = write_back(&w);
    assert!(
        matches!(&r, Writeback::Saved { keys, .. } if keys == &["fps_show"]),
        "{r:?}"
    );
    assert!(
        !fs::read_to_string(&w.real)
            .unwrap()
            .contains("video_font_size")
    );
}

/// A kind the launch switches off is not applied, so it is not looked at.
#[test]
fn overrides_the_launch_switches_off_are_not_looked_at() {
    let c = case();
    let launched = format!("{}auto_overrides_enable = \"false\"\n", c.w.launched);
    let paths = override_paths_for(
        &c.w.real,
        &launched,
        "Core",
        Path::new("/games/F/G.zip"),
        None,
    )
    .unwrap();
    assert!(
        paths.iter().all(|p| p.extension().unwrap() == "rmp"),
        "{paths:?}"
    );
    assert!(override_paths_for(&c.w.real, "", "", Path::new("/g/G.zip"), None).is_none());
}

/// A journal from an earlier build has no list: every override is looked at
/// (the careful rule), and it still reads.
#[test]
fn a_journal_without_override_paths_falls_back_to_every_override() {
    let part = r#"{"game":"G","copy":"/c","real":"/r","owned":[],"launch_root":"/l",
        "backup_dir":"/b","kept_dir":"/k","home":null,"boot_id":null,"launched_at_ms":null,
        "program":null,"state":"waiting"}"#;
    let parsed: pending::SettingsWaiting = serde_json::from_str(part).unwrap();
    assert_eq!(parsed.override_paths, None);
    let c = case();
    override_file(
        &c,
        "Core",
        "Other Game (World).cfg",
        "audio_volume = \"-12.000000\"\n",
    );
    played(&c, &[("audio_volume", "-3.000000")]);
    let r = write_back(&c.w);
    assert!(
        matches!(&r, Writeback::Partly { left, .. } if left.overridden == ["audio_volume"]),
        "{r:?}"
    );
}

/// A folder setting that is set but cannot be resolved is never guessed: the
/// careful rule over every override applies. Missing, empty or "default" is the
/// standard folder.
#[test]
fn an_unresolvable_override_folder_falls_back_and_a_default_one_does_not() {
    let c = case();
    let paths = |extra: &str| {
        override_paths_for(
            &c.w.real,
            &format!("{}{extra}", c.w.launched),
            "Core",
            Path::new("/games/F/G.zip"),
            None,
        )
    };
    assert!(paths("").is_some());
    assert!(paths("rgui_config_directory = \"default\"\n").is_some());
    assert!(paths("rgui_config_directory = \"\"\n").is_some());
    for bad in [":/config", "~someone/config", "relative/config"] {
        assert!(
            paths(&format!("rgui_config_directory = \"{bad}\"\n")).is_none(),
            "{bad}"
        );
        assert!(
            paths(&format!("input_remapping_directory = \"{bad}\"\n")).is_none(),
            "{bad}"
        );
    }
    assert!(
        paths("rgui_config_directory = \"/other/config\"\n")
            .unwrap()
            .iter()
            .any(|p| p.starts_with("/other/config/Core"))
    );
}

/// A picture-style start pins the configuration folder to the folder the
/// player's settings file is in: that file is not an override of itself, so
/// a setting the player changed in the menu is saved.
#[test]
fn the_players_own_file_is_not_an_override_of_itself() {
    let c = case();
    let folder = c.w.real.parent().unwrap().to_str().unwrap().to_string();
    let launched = format!("{}rgui_config_directory = \"{folder}\"\n", c.w.launched);
    let w = SettingsWriteback {
        launched: launched.clone(),
        ..c.w.clone()
    };
    let copy = fs::read_to_string(&w.copy).unwrap();
    fs::write(
        &w.copy,
        format!("{copy}rgui_config_directory = \"{folder}\"\n"),
    )
    .unwrap();
    // A full copy of the settings file lying beside the original lists every
    // setting, and is not an override either: overrides are in the core's
    // folder, never loose in the configuration folder.
    fs::copy(&w.real, w.real.parent().unwrap().join("retroarch-old.cfg")).unwrap();
    played(&c, &[("audio_volume", "-3.000000")]);
    let r = write_back(&w);
    assert!(
        matches!(&r, Writeback::Saved { keys, .. } if keys == &["audio_volume"]),
        "{r:?}"
    );
}

/// The configuration folder a picture-style start pins can be a folder above
/// EmuWiz's own (the launch's copy, the backups): their full copies of the
/// settings are not overrides.
#[test]
fn emuwizs_own_folders_below_the_pinned_folder_are_not_overrides() {
    let c = case();
    let root = c.w.real.parent().unwrap().to_path_buf();
    let launched = format!(
        "{}rgui_config_directory = \"{}\"\n",
        c.w.launched,
        root.display()
    );
    let w = SettingsWriteback {
        launched,
        ..c.w.clone()
    };
    // Where they are: the launch folder, the backups, the kept-aside values.
    for dir in [&w.backup_dir, &w.kept_dir] {
        fs::create_dir_all(dir.join("old")).unwrap();
        fs::copy(&w.real, dir.join("old/retroarch.cfg")).unwrap();
    }
    played(&c, &[("audio_volume", "-3.000000")]);
    fs::write(
        &w.copy,
        format!(
            "{}rgui_config_directory = \"{}\"\n",
            fs::read_to_string(&w.copy).unwrap(),
            root.display()
        ),
    )
    .unwrap();
    let r = write_back(&w);
    assert!(
        matches!(&r, Writeback::Saved { keys, .. } if keys == &["audio_volume"]),
        "{r:?}"
    );
}

/// A start where the person had no settings file yet: RetroArch writes its
/// settings into the launch's copy as it closes.
fn absent_case() -> Case {
    let mut c = case();
    fs::remove_file(&c.w.real).unwrap();
    c.w.absent_at_launch = true;
    c.w.launched = "# --- generated ---\nconfig_save_on_exit = \"true\"\n".into();
    c.w.owned = vec!["config_save_on_exit".into()];
    fs::write(&c.w.copy, &c.w.launched).unwrap();
    c
}

#[test]
fn a_settings_file_that_did_not_exist_is_created_with_what_changed() {
    let c = absent_case();
    played(
        &c,
        &[("video_fullscreen", "true"), ("audio_volume", "-3.000000")],
    );
    let r = write_back(&c.w);
    let Writeback::Saved { keys, backup } = &r else {
        panic!("{r:?}");
    };
    assert!(keys.contains(&"video_fullscreen".to_string()), "{keys:?}");
    let made = fs::read_to_string(&c.w.real).unwrap();
    assert!(made.contains("video_fullscreen = \"true\""), "{made}");
    assert!(made.contains("audio_volume = \"-3.000000\""), "{made}");
    // What the launch set itself is not kept.
    assert!(!made.contains("config_save_on_exit"), "{made}");
    // There was nothing to back up: the way back is an empty file.
    assert_eq!(fs::read(backup).unwrap(), Vec::<u8>::new());
}

/// A file somebody made while the game ran is a file like any other: what it
/// says is newer, and only what it lacks is added.
#[test]
fn a_settings_file_that_appeared_during_play_is_not_replaced() {
    let c = absent_case();
    played(
        &c,
        &[("video_fullscreen", "true"), ("audio_volume", "-6.000000")],
    );
    fs::write(&c.w.real, "audio_volume = \"3.000000\"\n").unwrap();
    let r = write_back(&c.w);
    assert!(matches!(&r, Writeback::KeptAside { .. }), "{r:?}");
    let now = fs::read_to_string(&c.w.real).unwrap();
    assert!(now.contains("audio_volume = \"3.000000\""), "{now}");
    assert!(now.contains("video_fullscreen = \"true\""), "{now}");
}

/// A file that was there at launch and is gone is not made again: that is
/// not "no file yet".
#[test]
fn a_file_that_was_there_and_is_gone_is_not_made_again() {
    let c = case();
    played(&c, &[("video_fullscreen", "true")]);
    fs::remove_file(&c.w.real).unwrap();
    let r = write_back(&c.w);
    assert!(matches!(&r, Writeback::NotSaved(_)), "{r:?}");
    assert!(!c.w.real.exists());
}

/// Creating never replaces a file that is there.
#[test]
fn create_new_never_replaces_a_file() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("retroarch.cfg");
    create_new(&path, b"a = \"1\"\n").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"a = \"1\"\n");
    assert!(create_new(&path, b"b = \"2\"\n").is_err());
    assert_eq!(fs::read(&path).unwrap(), b"a = \"1\"\n");
    // No half-made file is left beside it.
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
}

/// A value the player cleared in the menu is saved as empty (it is a change
/// of a setting the file has); a setting with no value that the file lacks is
/// still nothing to add.
#[test]
fn a_value_the_player_cleared_is_saved_as_empty() {
    let c = case();
    played(
        &c,
        &[("audio_volume", ""), ("a_new_setting_with_no_value", "")],
    );
    let r = write_back(&c.w);
    assert!(
        matches!(&r, Writeback::Saved { keys, .. } if keys == &["audio_volume"]),
        "{r:?}"
    );
    let now = fs::read_to_string(&c.w.real).unwrap();
    assert!(now.contains("audio_volume = \"\""), "{now}");
    assert!(!now.contains("a_new_setting_with_no_value"), "{now}");
}

/// A value that was not valid text is skipped, never written garbled; the
/// valid ones beside it are saved.
#[test]
fn a_value_that_was_not_text_is_skipped_and_the_rest_is_saved() {
    let c = case();
    played(&c, &[("video_fullscreen", "true")]);
    let mut bytes = fs::read(&c.w.copy).unwrap();
    bytes.extend_from_slice(b"video_font_path = \"/fonts/\xff\xfe.ttf\"\n");
    fs::write(&c.w.copy, bytes).unwrap();
    let r = write_back(&c.w);
    assert!(
        matches!(&r, Writeback::Saved { keys, .. } if keys == &["video_fullscreen"]),
        "{r:?}"
    );
    let now = fs::read_to_string(&c.w.real).unwrap();
    assert!(!now.contains("video_font_path"), "{now}");
}

/// RetroArch starts a new settings file from the packaged one: the file made
/// here begins with it, and a setting changed during play is on top.
#[test]
fn a_new_settings_file_begins_with_the_packaged_settings() {
    let mut c = absent_case();
    c.w.template = "# packaged\nassets_directory = \"/usr/share/retroarch/assets\"\n\
video_fullscreen = \"false\"\n"
        .into();
    c.w.launched = format!("{}{}", c.w.template, c.w.launched);
    fs::write(&c.w.copy, &c.w.launched).unwrap();
    played(&c, &[("video_fullscreen", "true")]);
    let r = write_back(&c.w);
    let Writeback::Saved { backup, .. } = &r else {
        panic!("{r:?}");
    };
    let made = fs::read_to_string(&c.w.real).unwrap();
    assert!(made.starts_with("# packaged\n"), "{made}");
    assert!(
        made.contains("assets_directory = \"/usr/share/retroarch/assets\""),
        "{made}"
    );
    assert!(made.contains("video_fullscreen = \"true\""), "{made}");
    assert!(!made.contains("video_fullscreen = \"false\""), "{made}");
    // Still nothing to back up: the way back is an empty file.
    assert_eq!(fs::read(backup).unwrap(), Vec::<u8>::new());
}

/// Walks `dir` and returns every file's bytes.
fn every_file(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            every_file(&path, out);
        } else {
            out.push((path.clone(), fs::read(&path).unwrap()));
        }
    }
}

#[test]
fn no_sign_in_value_is_ever_kept_in_a_backup() {
    // Made-up values, none of them a real account.
    let secrets = [
        "made-up-cheevos-pass-1",
        "made-up-cheevos-tok-2",
        "made-up-netplay-pass-3",
        "made-up-stream-key-4",
        "made-up-cloud-secret-5",
        "made-up-user-6",
    ];
    let mut c = case();
    let real = format!(
        "{REAL}cheevos_password = \"{}\"\ncheevos_token = \"{}\"\nnetplay_password = \"{}\"\n\
twitch_stream_key = \"{}\"\ncloud_sync_secret_access_key = \"{}\"\ncheevos_username = \"{}\"\n",
        secrets[0], secrets[1], secrets[2], secrets[3], secrets[4], secrets[5]
    );
    fs::write(&c.w.real, &real).unwrap();
    c.w.real_sha256 = sha256(real.as_bytes());
    played(&c, &[("video_fullscreen", "true")]);
    let r = write_back(&c.w);
    let Writeback::Saved { backup, .. } = &r else {
        panic!("{r:?}");
    };
    // The backup names the left-out lines and holds none of their values.
    let kept = fs::read_to_string(backup).unwrap();
    assert!(kept.contains("# cheevos_password: left out of this backup"));
    assert!(kept.contains("audio_volume = \"0.000000\""));
    // The player's own file still has their sign-in.
    let live = fs::read_to_string(&c.w.real).unwrap();
    for secret in secrets {
        assert!(live.contains(secret), "the live file keeps its values");
    }
    // No file EmuWiz wrote outside the player's own settings file holds one.
    let mut files = Vec::new();
    every_file(c._d.path(), &mut files);
    for (path, bytes) in files {
        if path == c.w.real || path == c.w.copy || path == c.w.launch_root.join("at-launch.cfg") {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        for secret in secrets {
            assert!(!text.contains(secret), "{} holds a value", path.display());
        }
    }
}

#[test]
fn a_write_protected_settings_file_is_never_replaced() {
    let c = case();
    fs::set_permissions(&c.w.real, fs::Permissions::from_mode(0o444)).unwrap();
    let before = fs::read(&c.w.real).unwrap();
    played(&c, &[("video_fullscreen", "true")]);
    let r = write_back(&c.w);
    let Writeback::NotSaved(why) = &r else {
        panic!("{r:?}");
    };
    assert!(why.contains("write-protected"));
    assert_eq!(fs::read(&c.w.real).unwrap(), before);
    assert!(!c.w.backup_dir.exists() || fs::read_dir(&c.w.backup_dir).unwrap().count() == 0);
    // Once the person allows it again, the same change is saved.
    fs::set_permissions(&c.w.real, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(write_back(&c.w), Writeback::Saved { .. }));
}

#[test]
fn only_the_folder_beside_the_players_own_file_is_looked_at_never_another_installations() {
    let c = case();
    let home = Path::new("/home/someone");
    let paths = override_paths_for(
        &c.w.real,
        &c.w.launched,
        "Core",
        Path::new("/games/F/G.zip"),
        Some(home),
    )
    .unwrap();
    assert!(paths.contains(&c.w.real.parent().unwrap().join("config/Core/Core.cfg")));
    assert!(paths.iter().all(|p| !p.starts_with(home.join(".config"))));
}

#[test]
fn putting_a_backup_back_keeps_the_live_sign_in_and_never_signs_anyone_out() {
    let before =
        "audio_volume = \"1.0\"\ncheevos_password = \"old-made-up-1\"\nvideo_vsync = \"true\"\n";
    let kept = without_accounts(before.as_bytes());
    assert!(!String::from_utf8_lossy(&kept).contains("old-made-up-1"));
    // The live file has a newer value and one more account line.
    let live = "audio_volume = \"0.5\"\ncheevos_password = \"new-made-up-2\"\nnetplay_password = \"made-up-3\"\n";
    let back = String::from_utf8(with_live_accounts(&kept, live.as_bytes())).unwrap();
    assert!(back.contains("audio_volume = \"1.0\""), "{back}");
    assert!(back.contains("video_vsync = \"true\""), "{back}");
    assert!(
        back.contains("cheevos_password = \"new-made-up-2\""),
        "{back}"
    );
    assert!(back.contains("netplay_password = \"made-up-3\""), "{back}");
    assert!(
        !back.contains("old-made-up-1") && !back.contains("left out"),
        "{back}"
    );
    // A live file with no sign-in leaves none in the restored file.
    let bare = String::from_utf8(with_live_accounts(&kept, b"audio_volume = \"0.5\"\n")).unwrap();
    assert!(!bare.contains("cheevos_password"), "{bare}");
}

#[test]
fn old_backups_lose_their_sign_in_once_and_nothing_else() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("retroarch-settings-backups");
    fs::create_dir_all(&dir).unwrap();
    let secret = "made-up-old-backup-pass-1";
    let old = format!(
        "audio_volume = \"0.5\"\ncheevos_password = \"{secret}\"\n# my note\nvideo_vsync = \"true\"\n"
    );
    let ours = dir.join("retroarch-1700000000-0.cfg");
    fs::write(&ours, &old).unwrap();
    fs::set_permissions(&ours, fs::Permissions::from_mode(0o600)).unwrap();
    let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    fs::File::options()
        .write(true)
        .open(&ours)
        .unwrap()
        .set_modified(when)
        .unwrap();
    // Not ours by name, a link, and a folder with our kind of name.
    let other = dir.join("notes.cfg");
    fs::write(&other, &old).unwrap();
    let target = d.path().join("target.cfg");
    fs::write(&target, &old).unwrap();
    std::os::unix::fs::symlink(&target, dir.join("retroarch-1700000001-0.cfg")).unwrap();
    fs::create_dir(dir.join("retroarch-1700000002-0.cfg")).unwrap();
    // A cut-off earlier run left its temp file; the original is untouched.
    fs::write(dir.join(".retroarch-1700000000-0.cfg.cleaning"), "partial").unwrap();

    let first = clean_old_backups(&dir);
    assert_eq!(first.cleaned, 1);
    // The link is left as it is and named; so is the folder.
    assert_eq!(
        first.left,
        ["retroarch-1700000001-0.cfg", "retroarch-1700000002-0.cfg"]
    );
    let now = fs::read_to_string(&ours).unwrap();
    assert!(!now.contains(secret), "{now}");
    assert!(now.contains("audio_volume = \"0.5\"\n"));
    assert!(now.contains("# my note\nvideo_vsync = \"true\"\n"));
    assert!(now.contains("# cheevos_password: left out"));
    let meta = fs::metadata(&ours).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(meta.modified().unwrap(), when);
    assert!(!dir.join(".retroarch-1700000000-0.cfg.cleaning").exists());
    // Not ours / not regular: untouched.
    assert_eq!(fs::read_to_string(&other).unwrap(), old);
    assert_eq!(fs::read_to_string(&target).unwrap(), old);
    // A second run changes nothing.
    let before = fs::read(&ours).unwrap();
    let second = clean_old_backups(&dir);
    assert_eq!(second.cleaned, 0);
    assert_eq!(fs::read(&ours).unwrap(), before);
    // No file the pass wrote holds the value.
    for entry in fs::read_dir(&dir).unwrap().flatten() {
        if entry.path() != other
            && fs::symlink_metadata(entry.path()).is_ok_and(|m| m.file_type().is_file())
        {
            assert!(
                !fs::read_to_string(entry.path())
                    .unwrap_or_default()
                    .contains(secret)
            );
        }
    }
}

#[test]
fn a_young_backup_waits_for_the_next_start_and_a_linked_folder_is_left_alone() {
    let secret = "made-up-sign-in-value";
    let old = format!("cheevos_password = \"{secret}\"\naudio_volume = \"0.5\"\n");
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("backups");
    fs::create_dir(&dir).unwrap();
    let young = dir.join("retroarch-1900000000-0.cfg");
    fs::write(&young, &old).unwrap();
    // Just written: left for the next start, byte for byte.
    let report = clean_old_backups(&dir);
    assert_eq!((report.cleaned, report.postponed), (0, 1));
    assert_eq!(fs::read_to_string(&young).unwrap(), old);
    // With no minimum age the same file is cleaned.
    let report = clean_old_backups_older_than(&dir, std::time::Duration::ZERO);
    assert_eq!(report.cleaned, 1);
    assert!(!fs::read_to_string(&young).unwrap().contains(secret));
    // The backups folder itself a link: nothing is done, nothing named.
    let real = d.path().join("real");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("retroarch-1700000000-0.cfg"), &old).unwrap();
    let link = d.path().join("linked");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let report = clean_old_backups_older_than(&link, std::time::Duration::ZERO);
    assert_eq!(report, BackupClean::default());
    assert_eq!(
        fs::read_to_string(real.join("retroarch-1700000000-0.cfg")).unwrap(),
        old
    );
}

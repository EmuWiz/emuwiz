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
            // Never written back: owned, naming the launch, or new.
            ("cheat_database_path", "/elsewhere"),
            ("config_save_on_exit", "false"),
            ("menu_driver", "ozone"),
        ],
    );
    let r = write_back(&c.w);
    let Writeback::Saved { keys, backup } = &r else {
        panic!("{r:?}");
    };
    assert_eq!(keys, &["video_fullscreen", "audio_volume"]);
    assert_eq!(fs::read_to_string(backup).unwrap(), REAL);
    assert_eq!(
        fs::metadata(backup).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let now = fs::read_to_string(&c.w.real).unwrap();
    assert_eq!(
        now,
        "video_fullscreen = \"true\"\naudio_volume = \"-3.000000\"\ninput_player1_a = \"x\"\n\
cheat_database_path = \"/home/p/cheats\"\n"
    );
    assert!(r.words().contains("video_fullscreen"));
}

#[test]
fn nothing_is_written_when_nothing_changed_or_only_launch_keys_did() {
    let c = case();
    assert_eq!(write_back(&c.w), Writeback::NothingChanged);
    played(
        &c,
        &[("cheat_database_path", "/x"), ("menu_driver", "ozone")],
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
    let other = before;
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

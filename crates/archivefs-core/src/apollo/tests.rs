use std::collections::BTreeSet;
use std::io::Write;

use super::fsuae::*;
use super::store::*;
use super::{FSUAE_EMULATOR_ID as FSUAE, VisualPreset};

fn all_shaders() -> FsUaeDisplayCapabilities {
    FsUaeDisplayCapabilities {
        shaders: ["sharp-bilinear", "super-xbr-3p", "xbrz4x", "crt", "hq2x"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        source: None,
    }
}

fn args(list: Vec<std::ffi::OsString>) -> Vec<String> {
    list.into_iter().map(|a| a.into_string().unwrap()).collect()
}

#[test]
fn every_style_maps_to_real_fsuae_options_and_keeps_the_amiga_shape() {
    let caps = all_shaders();
    for preset in VisualPreset::ALL {
        let options = args(fsuae_preset_arguments(preset, &caps).unwrap());
        assert!(
            options.contains(&"--keep_aspect=1".to_string()),
            "{preset:?}"
        );
        assert!(
            options.iter().any(|o| o.starts_with("--shader=")),
            "{preset:?}"
        );
        assert!(
            options.iter().any(|o| o.starts_with("--scanlines=")),
            "{preset:?}"
        );
    }
    assert_eq!(
        args(fsuae_preset_arguments(VisualPreset::ClassicCrt, &caps).unwrap()),
        [
            "--keep_aspect=1",
            "--texture_filter=linear",
            "--shader=crt",
            "--scanlines=0",
            "--zoom=auto"
        ]
    );
    // Original switches off any shader or scanlines the person's own
    // configuration may have set.
    assert_eq!(
        args(fsuae_preset_arguments(VisualPreset::Original, &caps).unwrap()),
        [
            "--keep_aspect=1",
            "--texture_filter=nearest",
            "--shader=none",
            "--scanlines=0",
            "--zoom=auto"
        ]
    );
}

#[test]
fn a_style_whose_shader_is_not_installed_is_never_offered() {
    let none = FsUaeDisplayCapabilities::default();
    let offered: Vec<_> = fsuae_supported_presets(&none)
        .into_iter()
        .filter(|(_, ok)| ok.is_ok())
        .map(|(p, _)| p)
        .collect();
    assert_eq!(offered, [VisualPreset::Original, VisualPreset::ModernRetro]);
    let refused = fsuae_preset_options(VisualPreset::ClassicCrt, &none).unwrap_err();
    assert_eq!(refused.missing_shader, "crt");
}

#[test]
fn shaders_are_read_from_the_installed_fs_uae_dat() {
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("usr/bin");
    let share = root.path().join("usr/share/fs-uae");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&share).unwrap();
    std::fs::write(bin.join("fs-uae"), b"").unwrap();
    let mut zip = zip::ZipWriter::new(std::fs::File::create(share.join("fs-uae.dat")).unwrap());
    for name in [
        "share/fs-uae/shaders/crt.shader",
        "share/fs-uae/shaders/sharp-bilinear.shader",
        "share/fs-uae/shaders/nested/ignored.shader",
        "share/fs-uae/themes/x.png",
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"x").unwrap();
    }
    zip.finish().unwrap();
    let caps = detect_fsuae_capabilities(&bin.join("fs-uae"));
    assert_eq!(
        caps.shaders,
        BTreeSet::from(["crt".to_string(), "sharp-bilinear".to_string()])
    );
    assert!(fsuae_preset_options(VisualPreset::ClassicCrt, &caps).is_ok());
    assert!(fsuae_preset_options(VisualPreset::SmoothHd, &caps).is_err());
}

#[test]
fn an_unreadable_installation_offers_only_styles_without_shaders() {
    let caps = detect_fsuae_capabilities(std::path::Path::new("/nonexistent/apollo/bin/fs-uae"));
    assert!(caps.shaders.is_empty());
    assert!(caps.source.is_none());
}

#[test]
fn a_game_choice_beats_the_system_default_and_undo_restores_each_step() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display_presets.json");
    let file = load_display_presets_at(&path).unwrap();
    assert!(effective_display_choice(&file, FSUAE, "Amiga", Some("dizzy")).is_none());

    set_display_choice_at(
        &path,
        &DisplayChoice::system(FSUAE, "Amiga", Some(VisualPreset::Balanced)),
    )
    .unwrap();
    set_display_choice_at(
        &path,
        &DisplayChoice::game(FSUAE, "Amiga", "dizzy", Some(VisualPreset::ClassicCrt)),
    )
    .unwrap();
    let file = load_display_presets_at(&path).unwrap();
    let (choice, source) = effective_display_choice(&file, FSUAE, "Amiga", Some("dizzy")).unwrap();
    assert_eq!(choice.preset, Some(VisualPreset::ClassicCrt));
    assert_eq!(source, DisplayChoiceSource::Game);
    let (other, source) = effective_display_choice(&file, FSUAE, "Amiga", Some("other")).unwrap();
    assert_eq!(other.preset, Some(VisualPreset::Balanced));
    assert_eq!(source, DisplayChoiceSource::System);
    // A different emulator or system never sees these choices.
    assert!(effective_display_choice(&file, "amiberry", "Amiga", Some("dizzy")).is_none());
    assert!(effective_display_choice(&file, FSUAE, "Amiga CD32", Some("dizzy")).is_none());

    // Change the game's style, then restore its defaults.
    set_display_choice_at(
        &path,
        &DisplayChoice::game(FSUAE, "Amiga", "dizzy", Some(VisualPreset::SmoothHd)),
    )
    .unwrap();
    let game_slot = Slot::new(DisplayChoiceScope::Game, FSUAE, "Amiga", Some("dizzy"));
    clear_display_choice_at(&path, &game_slot).unwrap();
    let file = load_display_presets_at(&path).unwrap();
    let (choice, source) = effective_display_choice(&file, FSUAE, "Amiga", Some("dizzy")).unwrap();
    assert_eq!(
        (choice.preset, source),
        (Some(VisualPreset::Balanced), DisplayChoiceSource::System)
    );

    // Undo walks back: restore -> Smooth HD -> Classic CRT -> none -> no system default.
    let expect = [
        Some(VisualPreset::SmoothHd),
        Some(VisualPreset::ClassicCrt),
        Some(VisualPreset::Balanced),
    ];
    for preset in expect {
        assert_eq!(
            undo_display_change_at(&path).unwrap(),
            Some(game_slot.clone())
        );
        let file = load_display_presets_at(&path).unwrap();
        let effective = effective_display_choice(&file, FSUAE, "Amiga", Some("dizzy"))
            .and_then(|(c, _)| c.preset);
        assert_eq!(effective, preset);
    }
    let system_slot = Slot::new(DisplayChoiceScope::System, FSUAE, "Amiga", None);
    assert_eq!(undo_display_change_at(&path).unwrap(), Some(system_slot));
    let file = load_display_presets_at(&path).unwrap();
    assert!(file.choices.is_empty());
    assert_eq!(undo_display_change_at(&path).unwrap(), None);
}

#[test]
fn own_settings_for_one_game_overrides_a_system_style() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display_presets.json");
    set_display_choice_at(
        &path,
        &DisplayChoice::system(FSUAE, "Amiga", Some(VisualPreset::ClassicCrt)),
    )
    .unwrap();
    set_display_choice_at(&path, &DisplayChoice::game(FSUAE, "Amiga", "dizzy", None)).unwrap();
    let exe = std::path::Path::new("/nonexistent/fs-uae");
    assert!(fsuae_launch_display_arguments(&path, "Amiga", Some("dizzy"), exe).is_empty());
}

#[test]
fn launch_arguments_follow_the_choice_and_skip_an_unsupported_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display_presets.json");
    let exe = std::path::Path::new("/nonexistent/fs-uae");
    assert!(fsuae_launch_display_arguments(&path, "Amiga", Some("g"), exe).is_empty());
    set_display_choice_at(
        &path,
        &DisplayChoice::system(FSUAE, "Amiga", Some(VisualPreset::ModernRetro)),
    )
    .unwrap();
    let got = args(fsuae_launch_display_arguments(
        &path,
        "Amiga",
        Some("g"),
        exe,
    ));
    assert!(got.contains(&"--scanlines=1".to_string()));
    // Classic CRT needs a shader this (unreadable) installation lacks: the
    // launch goes ahead with the emulator's own settings.
    set_display_choice_at(
        &path,
        &DisplayChoice::system(FSUAE, "Amiga", Some(VisualPreset::ClassicCrt)),
    )
    .unwrap();
    assert!(fsuae_launch_display_arguments(&path, "Amiga", Some("g"), exe).is_empty());
}

#[test]
fn an_unreadable_file_is_an_error_and_is_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display_presets.json");
    std::fs::write(&path, b"{ not json").unwrap();
    assert!(load_display_presets_at(&path).is_err());
    let result = set_display_choice_at(
        &path,
        &DisplayChoice::system(FSUAE, "Amiga", Some(VisualPreset::Original)),
    );
    assert!(result.is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"{ not json");
    // Launch still goes ahead, with no style.
    let exe = std::path::Path::new("/nonexistent/fs-uae");
    assert!(fsuae_launch_display_arguments(&path, "Amiga", None, exe).is_empty());
}

#[test]
fn undo_history_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display_presets.json");
    for i in 0..(MAX_UNDO_STEPS + 10) {
        let preset = VisualPreset::ALL[i % VisualPreset::ALL.len()];
        set_display_choice_at(&path, &DisplayChoice::system(FSUAE, "Amiga", Some(preset))).unwrap();
    }
    assert_eq!(
        load_display_presets_at(&path).unwrap().history.len(),
        MAX_UNDO_STEPS
    );
}

#[test]
fn an_unidentified_game_keeps_its_style_by_contents() {
    // Same rule as launch preferences: the unverified key's file name part
    // is dropped, so a rename keeps the choice.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display_presets.json");
    let digest = "0123456789abcdef";
    let before = format!("unverified:Dizzy.hdf:{digest}");
    let after = format!("unverified:Dizzy (renamed).hdf:{digest}");
    set_display_choice_at(
        &path,
        &DisplayChoice::game(FSUAE, "Amiga", &before, Some(VisualPreset::CartoonHd)),
    )
    .unwrap();
    let file = load_display_presets_at(&path).unwrap();
    let found = effective_display_choice(&file, FSUAE, "Amiga", Some(&after));
    assert_eq!(found.unwrap().0.preset, Some(VisualPreset::CartoonHd));
}

// ---------------------------------------------------------------------
// RetroArch
// ---------------------------------------------------------------------

mod retroarch {
    use std::ffi::OsString;
    use std::path::Path;

    use super::super::RETROARCH_EMULATOR_ID as RA;
    use super::super::VisualPreset;
    use super::super::retroarch::*;
    use super::super::store::*;

    /// A RetroArch settings file and a shader folder holding `presets`.
    fn install(dir: &Path, driver: Option<&str>, presets: &[&str]) -> std::path::PathBuf {
        install_with(dir, driver, presets, "true", "")
    }

    fn install_with(
        dir: &Path,
        driver: Option<&str>,
        presets: &[&str],
        save_on_exit: &str,
        extra: &str,
    ) -> std::path::PathBuf {
        let config = dir.join("retroarch.cfg");
        let mut text = format!("config_save_on_exit = \"{save_on_exit}\"\n{extra}");
        if let Some(driver) = driver {
            text.push_str(&format!("video_driver = \"{driver}\"\n"));
        }
        std::fs::write(&config, text).unwrap();
        for preset in presets {
            let path = dir.join("shaders").join(preset);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "shaders = 1\n").unwrap();
        }
        config
    }

    const SLANG_ALL: &[&str] = &[
        "shaders_slang/nearest.slangp",
        "shaders_slang/pixel-art-scaling/sharp-bilinear-simple.slangp",
        "shaders_slang/edge-smoothing/xbr/super-xbr.slangp",
        "shaders_slang/edge-smoothing/xbrz/xbrz-freescale.slangp",
        "shaders_slang/crt/crt-geom.slangp",
        "shaders_slang/pixel-art-scaling/sharp-bilinear-scanlines.slangp",
    ];

    #[test]
    fn a_vulkan_retroarch_offers_every_style_from_its_own_slang_presets() {
        let temp = tempfile::tempdir().unwrap();
        let config = install(temp.path(), Some("vulkan"), SLANG_ALL);
        let caps = detect_retroarch_capabilities(&config, Some(&temp.path().join("shaders")));
        assert_eq!(caps.language, Some(ShaderLanguage::Slang));
        for preset in VisualPreset::ALL {
            let path = caps.support(preset).unwrap();
            assert!(path.starts_with(temp.path()), "{preset:?}: {path:?}");
        }
        assert!(
            caps.support(VisualPreset::ClassicCrt)
                .unwrap()
                .ends_with("crt/crt-geom.slangp")
        );
    }

    #[test]
    fn a_missing_preset_or_a_driver_without_shaders_is_never_offered() {
        let temp = tempfile::tempdir().unwrap();
        let config = install(temp.path(), Some("vulkan"), &SLANG_ALL[..1]);
        let caps = detect_retroarch_capabilities(&config, Some(&temp.path().join("shaders")));
        assert!(caps.support(VisualPreset::Original).is_ok());
        assert!(matches!(
            caps.support(VisualPreset::ClassicCrt),
            Err(RetroArchUnsupported::MissingPreset { .. })
        ));

        let other = tempfile::tempdir().unwrap();
        let config = install(other.path(), Some("sdl2"), SLANG_ALL);
        let caps = detect_retroarch_capabilities(&config, Some(&other.path().join("shaders")));
        assert!(caps.presets.is_empty());
        assert!(matches!(
            caps.support(VisualPreset::Original),
            Err(RetroArchUnsupported::NoShaderDriver { .. })
        ));
    }

    #[test]
    fn the_gl_driver_uses_glsl_presets_not_slang_ones() {
        let temp = tempfile::tempdir().unwrap();
        // No video_driver line: RetroArch's Linux default, "gl".
        let config = install(
            temp.path(),
            None,
            &[SLANG_ALL[4], "shaders_glsl/crt/crt-geom.glslp"],
        );
        let caps = detect_retroarch_capabilities(&config, Some(&temp.path().join("shaders")));
        assert_eq!(caps.language, Some(ShaderLanguage::Glsl));
        assert!(
            caps.support(VisualPreset::ClassicCrt)
                .unwrap()
                .ends_with("shaders_glsl/crt/crt-geom.glslp")
        );
    }

    #[test]
    fn launch_settings_keep_the_real_file_unchanged_and_the_amiga_shape() {
        let text = appended_settings();
        assert_eq!(config_value(&text, "config_save_on_exit"), Some("false"));
        assert_eq!(
            config_value(&text, "aspect_ratio_index"),
            Some(CORE_PROVIDED_ASPECT_INDEX)
        );
    }

    #[test]
    fn arguments_join_an_existing_append_file_instead_of_replacing_it() {
        let mut arguments: Vec<OsString> = vec!["-L".into(), "core.so".into(), "game.hdf".into()];
        add_retroarch_display_arguments(
            &mut arguments,
            Path::new("/s/crt.slangp"),
            Path::new("/a.cfg"),
        );
        assert_eq!(
            arguments,
            [
                "-L",
                "core.so",
                "game.hdf",
                "--appendconfig",
                "/a.cfg",
                "--set-shader",
                "/s/crt.slangp"
            ]
            .map(OsString::from)
        );

        let mut arguments: Vec<OsString> = vec![
            "--appendconfig".into(),
            "/mine.cfg".into(),
            "game.hdf".into(),
        ];
        add_retroarch_display_arguments(
            &mut arguments,
            Path::new("/s/crt.slangp"),
            Path::new("/a.cfg"),
        );
        assert_eq!(arguments[1], OsString::from("/mine.cfg|/a.cfg"));
        assert_eq!(
            arguments.iter().filter(|a| *a == "--appendconfig").count(),
            1
        );
    }

    struct Play {
        store: std::path::PathBuf,
        out: std::path::PathBuf,
        backups: std::path::PathBuf,
        shaders: std::path::PathBuf,
        config: std::path::PathBuf,
    }

    impl Play {
        fn new(dir: &Path, save_on_exit: &str, extra: &str) -> Self {
            let config = install_with(dir, Some("vulkan"), SLANG_ALL, save_on_exit, extra);
            Self {
                store: dir.join("display_presets.json"),
                out: dir.join("apollo"),
                backups: dir.join("backups"),
                shaders: dir.join("shaders"),
                config,
            }
        }

        fn run(&self, game: &str) -> (Option<AppliedStyle>, Vec<OsString>) {
            let mut arguments: Vec<OsString> = vec!["game.hdf".into()];
            let applied = apply_remembered_retroarch_style(
                &self.store,
                &self.out,
                &self.backups,
                "Amiga",
                Some(game),
                &self.config,
                Some(&self.shaders),
                &mut arguments,
            );
            (applied, arguments)
        }

        fn choose(&self, preset: VisualPreset) {
            set_display_choice_at(
                &self.store,
                &DisplayChoice::system(RA, "Amiga", Some(preset)),
            )
            .unwrap();
        }
    }

    #[test]
    fn nothing_remembered_or_own_settings_add_nothing_and_never_touch_the_file() {
        let temp = tempfile::tempdir().unwrap();
        let play = Play::new(temp.path(), "true", "");
        let before = std::fs::read(&play.config).unwrap();
        assert!(play.run("dizzy").0.is_none());
        play.choose(VisualPreset::ClassicCrt);
        // An FS-UAE choice never reaches RetroArch.
        set_display_choice_at(
            &play.store,
            &DisplayChoice::game(
                super::super::FSUAE_EMULATOR_ID,
                "Amiga",
                "other",
                Some(VisualPreset::SmoothHd),
            ),
        )
        .unwrap();
        assert_eq!(
            play.run("other").0.map(|a| a.preset),
            Some(VisualPreset::ClassicCrt)
        );
        set_display_choice_at(
            &play.store,
            &DisplayChoice::game(RA, "Amiga", "dizzy", None),
        )
        .unwrap();
        let (applied, arguments) = play.run("dizzy");
        assert!(applied.is_none());
        assert_eq!(arguments, vec![OsString::from("game.hdf")]);
        assert_eq!(std::fs::read(&play.config).unwrap(), before);
    }

    #[test]
    fn a_person_who_does_not_save_on_exit_gets_the_guarded_append_file() {
        let temp = tempfile::tempdir().unwrap();
        let play = Play::new(temp.path(), "false", "");
        play.choose(VisualPreset::ClassicCrt);
        let (applied, arguments) = play.run("dizzy");
        let applied = applied.unwrap();
        assert!(applied.writeback.is_none());
        let appended = std::path::PathBuf::from(&arguments[2]);
        assert_eq!(arguments[1], OsString::from("--appendconfig"));
        assert_eq!(
            std::fs::read_to_string(appended).unwrap(),
            appended_settings()
        );
        assert!(Path::new(&arguments[4]).ends_with("crt/crt-geom.slangp"));
    }

    #[test]
    fn a_settings_file_with_include_lines_takes_the_guarded_route_not_a_lossy_copy() {
        let temp = tempfile::tempdir().unwrap();
        let play = Play::new(temp.path(), "true", "#include \"more.cfg\"\n");
        play.choose(VisualPreset::ClassicCrt);
        let (applied, arguments) = play.run("dizzy");
        assert!(applied.unwrap().writeback.is_none());
        assert!(arguments.iter().any(|a| a == "--appendconfig"));
        assert!(!arguments.iter().any(|a| a == "--config"));
    }

    #[test]
    fn a_person_who_saves_on_exit_runs_on_a_copy_that_keeps_everything_but_the_style() {
        let temp = tempfile::tempdir().unwrap();
        let play = Play::new(
            temp.path(),
            "true",
            "audio_volume = \"0.0\"\naspect_ratio_index = \"21\"\nsavefile_directory = \"~/saves\"\n",
        );
        let before = std::fs::read(&play.config).unwrap();
        play.choose(VisualPreset::ClassicCrt);
        let (applied, arguments) = play.run("dizzy");
        let pending = applied.unwrap().writeback.unwrap();
        // Arguments: game, --config <copy>, --set-shader <preset>.
        assert_eq!(arguments[1], OsString::from("--config"));
        let copy = std::path::PathBuf::from(&arguments[2]);
        assert!(copy.starts_with(&play.out));
        assert!(!arguments.iter().any(|a| a == "--appendconfig"));
        let text = std::fs::read_to_string(&copy).unwrap();
        // Their own settings survive; the style's shape replaces theirs;
        // saving on exit stays on so menu changes are saved to the copy.
        assert_eq!(config_value(&text, "audio_volume"), Some("0.0"));
        assert_eq!(config_value(&text, "savefile_directory"), Some("~/saves"));
        assert_eq!(config_value(&text, "config_save_on_exit"), Some("true"));
        assert_eq!(
            config_value(&text, "aspect_ratio_index"),
            Some(CORE_PROVIDED_ASPECT_INDEX)
        );
        // The filter switch is on for this launch, and the folder RetroArch
        // reads core options and overrides from is left as in an ordinary start.
        assert_eq!(config_value(&text, "video_shader_enable"), Some("true"));
        assert_eq!(config_value(&text, "rgui_config_directory"), None);
        // History and playlists stay the person's own files, not the copy's.
        let real_dir = play.config.parent().unwrap();
        assert_eq!(
            config_value(&text, "content_history_directory"),
            Some(real_dir.to_str().unwrap())
        );
        assert_eq!(std::fs::read(&play.config).unwrap(), before);
        // RetroArch may leave files beside its copy; they go with the folder.
        std::fs::write(
            copy.parent().unwrap().join("content_video_history.lpl"),
            "x",
        )
        .unwrap();
        let folder = copy.parent().unwrap().to_path_buf();
        pending.discard();
        assert!(!copy.exists());
        assert!(!folder.exists());
        // Nothing outside the launch's own folder is touched.
        assert!(play.out.exists());
    }

    #[test]
    fn the_filter_switch_is_on_for_the_styled_start_only_and_never_kept() {
        let seed = "video_shader_enable = \"false\"\naudio_volume = \"0.0\"\n";
        let (text, owned) =
            super::retroarch::styled_copy_for_test(seed, Path::new("/s/retroarch.cfg"));
        assert_eq!(config_value(&text, "video_shader_enable"), Some("true"));
        assert_eq!(text.matches("video_shader_enable").count(), 1);
        assert!(owned.iter().any(|k| k == "video_shader_enable"));
        assert!(
            super::retroarch::STYLE_OWNED_KEYS.contains(&"video_shader_enable"),
            "the write-back never carries the switch into the person's file"
        );
        // A file with no setting at all gets the same.
        let (text, _) = super::retroarch::styled_copy_for_test("", Path::new("/s/retroarch.cfg"));
        assert_eq!(config_value(&text, "video_shader_enable"), Some("true"));
        // The cheat-launch settings file has it too.
        assert_eq!(
            config_value(&appended_settings(), "video_shader_enable"),
            Some("true")
        );
    }

    #[test]
    fn a_history_folder_the_person_named_is_left_as_written() {
        // A `~` (or absolute) history folder resolves the same way for the copy
        // as for their own file, whatever HOME RetroArch runs with (for example
        // an AppImage's `.home`), so it is not rewritten with EmuWiz's HOME.
        let temp = tempfile::tempdir().unwrap();
        let play = Play::new(
            temp.path(),
            "true",
            "content_history_directory = \"~/history\"\ncontent_favorites_directory = \"/abs/favs\"\n",
        );
        play.choose(VisualPreset::ClassicCrt);
        let (applied, arguments) = play.run("dizzy");
        let pending = applied.unwrap().writeback.unwrap();
        let copy = std::path::PathBuf::from(&arguments[2]);
        let text = std::fs::read_to_string(&copy).unwrap();
        assert_eq!(
            config_value(&text, "content_history_directory"),
            Some("~/history")
        );
        assert_eq!(
            config_value(&text, "content_favorites_directory"),
            Some("/abs/favs")
        );
        // The ones left at RetroArch's default are still pinned to their folder.
        let real_dir = play.config.parent().unwrap();
        assert_eq!(
            config_value(&text, "content_image_history_directory"),
            Some(real_dir.to_str().unwrap())
        );
        pending.discard();
    }

    #[test]
    fn after_play_the_persons_menu_changes_are_kept_and_the_style_never_is() {
        use crate::launch::cheat_runtime_retroarch::settings_writeback::write_back;
        let temp = tempfile::tempdir().unwrap();
        let play = Play::new(
            temp.path(),
            "true",
            "audio_volume = \"0.0\"\naspect_ratio_index = \"21\"\nvideo_shader_enable = \"true\"\n",
        );
        play.choose(VisualPreset::ClassicCrt);
        let pending = play.run("dizzy").0.unwrap().writeback.unwrap();
        // What RetroArch does on exit: it saves the copy, with the person's
        // menu change (volume) and the launch's own values (shape, shader).
        let copy = pending.writeback.copy.clone();
        let saved = std::fs::read_to_string(&copy)
            .unwrap()
            .replace("audio_volume = \"0.0\"", "audio_volume = \"-6.0\"")
            .replace(
                "video_shader_enable = \"true\"",
                "video_shader_enable = \"false\"",
            )
            + "video_shader = \"/s/crt-geom.slangp\"\n";
        std::fs::write(&copy, saved).unwrap();
        let outcome = write_back(&pending.writeback);
        assert!(matches!(
            outcome,
            crate::launch::cheat_runtime_retroarch::settings_writeback::Writeback::Saved { .. }
        ));
        let real = std::fs::read_to_string(&play.config).unwrap();
        assert_eq!(config_value(&real, "audio_volume"), Some("-6.0"));
        // Not retained: the style's shape and shader.
        assert_eq!(config_value(&real, "aspect_ratio_index"), Some("21"));
        assert_eq!(config_value(&real, "video_shader_enable"), Some("true"));
        assert_eq!(config_value(&real, "video_shader"), None);
        // Their file as it was is backed up first.
        assert!(std::fs::read_dir(&play.backups).unwrap().next().is_some());
        pending.discard();
    }

    /// An ordinary RetroArch folder is deep and full of .cfg files (assets,
    /// autoconfig, overlays): none of them makes the player's menu change be
    /// left out of the save.
    #[test]
    fn a_deep_retroarch_folder_with_other_cfg_files_still_keeps_the_menu_changes() {
        use crate::launch::cheat_runtime_retroarch::settings_writeback::write_back;
        let temp = tempfile::tempdir().unwrap();
        let deep = temp.path().join("autoconfig/a/b/c/d/e");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("pad.cfg"), "audio_volume = \"9.0\"\n").unwrap();
        std::fs::write(
            temp.path().join("autoconfig/pad.cfg"),
            "audio_volume = \"-6.0\"\n",
        )
        .unwrap();
        let play = Play::new(temp.path(), "true", "audio_volume = \"0.0\"\n");
        play.choose(VisualPreset::ClassicCrt);
        let pending = play.run("dizzy").0.unwrap().writeback.unwrap();
        let copy = pending.writeback.copy.clone();
        let saved = std::fs::read_to_string(&copy)
            .unwrap()
            .replace("audio_volume = \"0.0\"", "audio_volume = \"-6.0\"");
        std::fs::write(&copy, saved).unwrap();
        let outcome = write_back(&pending.writeback);
        assert!(
            matches!(
                outcome,
                crate::launch::cheat_runtime_retroarch::settings_writeback::Writeback::Saved { .. }
            ),
            "{outcome:?}"
        );
        let real = std::fs::read_to_string(&play.config).unwrap();
        assert_eq!(config_value(&real, "audio_volume"), Some("-6.0"));
        pending.discard();
    }

    /// With the core and content known, the override files of THIS start are
    /// looked at: one that lists the changed setting keeps it out of the main
    /// settings (and says so), another game's does not.
    #[test]
    fn a_setting_of_this_games_override_is_left_out_and_another_games_is_not() {
        use crate::launch::cheat_runtime_retroarch::settings_writeback::{Writeback, write_back};
        let content = Path::new("/games/Folder/dizzy.zip");
        for (override_name, left_out) in [("dizzy.cfg", true), ("other.cfg", false)] {
            let temp = tempfile::tempdir().unwrap();
            let play = Play::new(temp.path(), "true", "audio_volume = \"0.0\"\n");
            // Where RetroArch looks by default: the config folder beside the
            // player's settings file.
            let folder = play.config.parent().unwrap().join("config").join("Core");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(override_name), "audio_volume = \"-12.0\"\n").unwrap();
            play.choose(VisualPreset::ClassicCrt);
            let pending = play
                .run("dizzy")
                .0
                .unwrap()
                .writeback
                .unwrap()
                .with_start("Core", content);
            let copy = pending.writeback.copy.clone();
            let saved = std::fs::read_to_string(&copy)
                .unwrap()
                .replace("audio_volume = \"0.0\"", "audio_volume = \"-6.0\"");
            std::fs::write(&copy, saved).unwrap();
            let outcome = write_back(&pending.writeback);
            let real = std::fs::read_to_string(&play.config).unwrap();
            if left_out {
                assert!(matches!(outcome, Writeback::Partly { .. }), "{outcome:?}");
                assert_eq!(config_value(&real, "audio_volume"), Some("0.0"));
            } else {
                assert!(matches!(outcome, Writeback::Saved { .. }), "{outcome:?}");
                assert_eq!(config_value(&real, "audio_volume"), Some("-6.0"));
            }
            pending.discard();
        }
    }

    /// With no settings file yet, the copy starts from the packaged settings
    /// (a native RetroArch's `/etc/retroarch.cfg`) and the new file is kept
    /// after play; without one the copy starts empty.
    #[test]
    fn no_settings_file_yet_starts_the_copy_from_the_packaged_one() {
        let temp = tempfile::tempdir().unwrap();
        let play = Play::new(temp.path(), "true", "");
        std::fs::remove_file(&play.config).unwrap();
        // RetroArch's default driver (gl) loads GLSL presets.
        let glsl = play.shaders.join("shaders_glsl/crt/crt-geom.glslp");
        std::fs::create_dir_all(glsl.parent().unwrap()).unwrap();
        std::fs::write(&glsl, "shaders = 1\n").unwrap();
        let packaged = temp.path().join("packaged.cfg");
        std::fs::write(
            &packaged,
            "# comments\nassets_directory = \"/usr/share/retroarch/assets\"\n",
        )
        .unwrap();
        play.choose(VisualPreset::ClassicCrt);
        for (with, expect_line) in [(Some(packaged.as_path()), true), (None, false)] {
            let mut arguments: Vec<OsString> = vec!["game.hdf".into()];
            let applied = apply_remembered_retroarch_style_with_packaged(
                &play.store,
                &play.out,
                &play.backups,
                "Amiga",
                Some("dizzy"),
                &play.config,
                Some(&play.shaders),
                &mut arguments,
                with,
            );
            let pending = applied.unwrap().writeback.unwrap();
            assert!(pending.writeback.absent_at_launch);
            let text = std::fs::read_to_string(&pending.writeback.copy).unwrap();
            assert_eq!(
                text.contains("assets_directory = \"/usr/share/retroarch/assets\""),
                expect_line,
                "{text}"
            );
            assert_eq!(pending.writeback.template.is_empty(), !expect_line);
            pending.discard();
        }
    }

    #[test]
    fn a_setting_changed_meanwhile_wins_and_the_value_from_play_is_kept_aside() {
        use crate::launch::cheat_runtime_retroarch::settings_writeback::write_back;
        let temp = tempfile::tempdir().unwrap();
        let play = Play::new(temp.path(), "true", "audio_volume = \"0.0\"\n");
        play.choose(VisualPreset::ClassicCrt);
        let pending = play.run("dizzy").0.unwrap().writeback.unwrap();
        let copy = pending.writeback.copy.clone();
        let saved = std::fs::read_to_string(&copy)
            .unwrap()
            .replace("audio_volume = \"0.0\"", "audio_volume = \"-6.0\"");
        std::fs::write(&copy, saved).unwrap();
        // Changed by hand while the game ran.
        std::fs::write(
            &play.config,
            "config_save_on_exit = \"true\"\naudio_volume = \"3.0\"\n",
        )
        .unwrap();
        let outcome = write_back(&pending.writeback);
        assert!(matches!(
            outcome,
            crate::launch::cheat_runtime_retroarch::settings_writeback::Writeback::KeptAside { .. }
        ));
        let real = std::fs::read_to_string(&play.config).unwrap();
        assert_eq!(config_value(&real, "audio_volume"), Some("3.0"));
        // The value from play waits for the player's choice, beside the
        // backups and inside this test's folder.
        assert!(pending.writeback.kept_dir.starts_with(temp.path()));
        let kept = crate::launch::cheat_runtime_retroarch::settings_writeback::kept_aside::list(
            &pending.writeback.kept_dir,
        );
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].settings, vec!["audio_volume".to_string()]);
        pending.discard();
    }
}

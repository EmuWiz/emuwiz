use super::controller::RunState;
use super::*;

fn stopped() -> RunState {
    RunState::Stopped
}

/// The shape of the owner's real Shadow of the Colossus settings file:
/// hand-tuned graphics, the Sunshine audio routing, and the on-screen display.
const OWNER_SOTC: &str = "[EmuCore/GS]\npcrtc_antiblur = true\nFMVAspectRatioSwitch = 16:9\ndeinterlace_mode = 0\nlinear_present_mode = 1\nFullscreenMode = \nupscale_multiplier = 3\nMaxAnisotropy = 16\ndithering_ps2 = 1\naccurate_blending_unit = 3\nfxaa = true\nOsdShowVersion = true\nOsdShowFPS = true\nOsdShowResolution = true\nOsdShowCPU = true\nOsdShowGPU = true\n\n\n[SPU2/Output]\nBackend = Cubeb\nDriverName = pulse\nDeviceName = sink-sunshine-stereo\nExpansionMode = StereoLFE\nSyncMode = TimeStretch\n";

struct Fixture {
    _dir: tempfile::TempDir,
    stores: Pcsx2Stores,
    ini: PathBuf,
}

fn fixture(initial: Option<&str>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let ini = dir.path().join("data/gamesettings/SCUS-97472_C19A374E.ini");
    if let Some(text) = initial {
        fs::create_dir_all(ini.parent().unwrap()).unwrap();
        fs::write(&ini, text).unwrap();
    }
    let stores = Pcsx2Stores {
        journal: dir.path().join("journal.json"),
        backups: dir.path().join("backups"),
    };
    Fixture {
        _dir: dir,
        stores,
        ini,
    }
}

fn ctx(gpu: GpuTier, weight: GameWeight) -> Ps2Context {
    Ps2Context {
        gpu,
        weight,
        basis: WeightBasis::Estimated,
    }
}

#[test]
fn the_graphics_card_is_sized_from_the_adapter_name() {
    assert_eq!(
        GpuTier::from_adapter("NVIDIA GeForce RTX 4070 SUPER"),
        GpuTier::High
    );
    assert_eq!(
        GpuTier::from_adapter("NVIDIA GeForce RTX 3060"),
        GpuTier::Mid
    );
    assert_eq!(
        GpuTier::from_adapter("NVIDIA GeForce GTX 1060"),
        GpuTier::Entry
    );
    assert_eq!(
        GpuTier::from_adapter("AMD Radeon RX 7800 XT"),
        GpuTier::High
    );
    assert_eq!(
        GpuTier::from_adapter("Intel(R) UHD Graphics"),
        GpuTier::Entry
    );
    assert_eq!(GpuTier::from_adapter("Something New"), GpuTier::Mid);
}

#[test]
fn recommendations_say_estimated_until_a_measurement_backs_them() {
    // No serial has a measurement behind it yet.
    assert_eq!(
        weight_basis_for_serial("SCUS-97472"),
        WeightBasis::Estimated
    );
    let text = explain(Ps2Context {
        gpu: GpuTier::High,
        weight: GameWeight::Heavy,
        basis: WeightBasis::Estimated,
    });
    assert!(text.starts_with("Estimated"));
    assert!(!text.to_lowercase().contains("measured"));
    let measured = explain(Ps2Context {
        gpu: GpuTier::High,
        weight: GameWeight::Heavy,
        basis: WeightBasis::Measured,
    });
    assert!(measured.starts_with("Measured"));
}

#[test]
fn a_heavy_game_gets_a_lower_cap_than_the_card_alone_would_allow() {
    assert_eq!(ctx(GpuTier::High, GameWeight::Standard).upscale_cap(), 6);
    assert_eq!(ctx(GpuTier::High, GameWeight::Heavy).upscale_cap(), 3);
    assert_eq!(ctx(GpuTier::Entry, GameWeight::Heavy).upscale_cap(), 2);
    assert_eq!(game_weight_for_serial("SCUS-97472"), GameWeight::Heavy);
    assert_eq!(game_weight_for_serial("SLUS-00000"), GameWeight::Standard);
}

#[test]
fn every_look_writes_only_allowed_keys_and_never_the_audio_routing() {
    for gpu in [GpuTier::Entry, GpuTier::Mid, GpuTier::High] {
        for weight in [GameWeight::Standard, GameWeight::Heavy] {
            for look in Ps2Look::ALL.map(Some).into_iter().chain([None]) {
                for c in plan(look, ctx(gpu, weight)) {
                    assert!(TUNING_KEYS.contains(&(c.section, c.key)), "{}", c.key);
                    assert!(
                        ![
                            "Backend",
                            "DriverName",
                            "DeviceName",
                            "ExpansionMode",
                            "SyncMode"
                        ]
                        .contains(&c.key)
                    );
                }
            }
        }
    }
}

#[test]
fn the_sharp_look_respects_the_game_and_the_card() {
    let up = |c: Ps2Context| {
        plan(Some(Ps2Look::Sharp), c)
            .into_iter()
            .find(|k| k.key == "upscale_multiplier")
            .unwrap()
            .value
    };
    assert_eq!(up(ctx(GpuTier::High, GameWeight::Standard)), "6");
    assert_eq!(up(ctx(GpuTier::High, GameWeight::Heavy)), "3");
    assert_eq!(up(ctx(GpuTier::Entry, GameWeight::Standard)), "2");
}

#[test]
fn apply_changes_only_its_keys_and_keeps_the_sunshine_audio_and_osd() {
    let f = fixture(Some(OWNER_SOTC));
    let p = plan(Some(Ps2Look::Sharp), ctx(GpuTier::High, GameWeight::Heavy));
    let report = apply(&f.stores, &f.ini, Some(Ps2Look::Sharp), &p, false, &stopped).unwrap();
    assert!(report.written > 0);
    let after = fs::read_to_string(&f.ini).unwrap();
    for kept in [
        "Backend = Cubeb",
        "DriverName = pulse",
        "DeviceName = sink-sunshine-stereo",
        "ExpansionMode = StereoLFE",
        "SyncMode = TimeStretch",
        "OsdShowFPS = true",
        "dithering_ps2 = 1",
        "pcrtc_antiblur = true",
    ] {
        assert!(after.contains(kept), "{kept} was lost");
    }
    assert!(after.contains("MaxAnisotropy = 16"));
    // The backup is the file exactly as it was.
    assert_eq!(
        fs::read_to_string(report.backup.unwrap()).unwrap(),
        OWNER_SOTC
    );
}

#[test]
fn undo_puts_the_file_back_exactly_when_nothing_else_changed() {
    let f = fixture(Some(OWNER_SOTC));
    let p = plan(Some(Ps2Look::Sharp), ctx(GpuTier::High, GameWeight::Heavy));
    apply(&f.stores, &f.ini, Some(Ps2Look::Sharp), &p, false, &stopped).unwrap();
    assert!(can_undo(&f.stores, &f.ini));
    let undone = undo(&f.stores, &f.ini, &stopped).unwrap().unwrap();
    assert!(undone.kept_as_you_set.is_empty());
    let after = IniText::parse(&fs::read_to_string(&f.ini).unwrap());
    let before = IniText::parse(OWNER_SOTC);
    for (s, k) in TUNING_KEYS {
        assert_eq!(after.get(s, k).unwrap(), before.get(s, k).unwrap(), "{k}");
    }
    assert!(!can_undo(&f.stores, &f.ini));
}

#[test]
fn undo_keeps_changes_the_person_made_after_apply() {
    let f = fixture(Some(OWNER_SOTC));
    let p = plan(Some(Ps2Look::Sharp), ctx(GpuTier::High, GameWeight::Heavy));
    apply(&f.stores, &f.ini, Some(Ps2Look::Sharp), &p, false, &stopped).unwrap();
    // The person later edits one of APOLLO's keys and adds an unrelated one.
    let mut ini = IniText::parse(&fs::read_to_string(&f.ini).unwrap());
    ini.set(GS, "TriFilter", "1").unwrap();
    ini.set(GS, "OsdShowGPU", "true").unwrap();
    ini.set("EmuCore", "EnableCheats", "true").unwrap();
    fs::write(&f.ini, ini.text()).unwrap();
    let undone = undo(&f.stores, &f.ini, &stopped).unwrap().unwrap();
    assert_eq!(undone.kept_as_you_set, vec!["TriFilter".to_string()]);
    let after = IniText::parse(&fs::read_to_string(&f.ini).unwrap());
    assert_eq!(after.get(GS, "TriFilter").unwrap().as_deref(), Some("1"));
    // The key APOLLO wrote and the person left alone went back to what it was.
    assert_eq!(after.get(GS, "fxaa").unwrap().as_deref(), Some("true"));
    assert_eq!(
        after.get(GS, "OsdShowGPU").unwrap().as_deref(),
        Some("true")
    );
    assert_eq!(
        after.get("EmuCore", "EnableCheats").unwrap().as_deref(),
        Some("true")
    );
    assert_eq!(
        after.get(GS, "upscale_multiplier").unwrap().as_deref(),
        Some("3")
    );
}

#[test]
fn a_missing_file_is_created_and_undo_removes_only_what_apollo_made() {
    let f = fixture(None);
    let p = plan(
        Some(Ps2Look::Balanced),
        ctx(GpuTier::Mid, GameWeight::Standard),
    );
    let report = apply(
        &f.stores,
        &f.ini,
        Some(Ps2Look::Balanced),
        &p,
        false,
        &stopped,
    )
    .unwrap();
    assert!(report.backup.is_none());
    assert!(f.ini.is_file());
    let undone = undo(&f.stores, &f.ini, &stopped).unwrap().unwrap();
    assert!(undone.removed_file);
    assert!(!f.ini.exists());

    // The person adds their own setting meanwhile: the file stays.
    apply(
        &f.stores,
        &f.ini,
        Some(Ps2Look::Balanced),
        &p,
        false,
        &stopped,
    )
    .unwrap();
    let mut ini = IniText::parse(&fs::read_to_string(&f.ini).unwrap());
    ini.set("EmuCore", "EnableCheats", "true").unwrap();
    fs::write(&f.ini, ini.text()).unwrap();
    let undone = undo(&f.stores, &f.ini, &stopped).unwrap().unwrap();
    assert!(!undone.removed_file);
    assert!(
        fs::read_to_string(&f.ini)
            .unwrap()
            .contains("EnableCheats = true")
    );
}

#[test]
fn keep_my_values_skips_keys_the_file_already_sets() {
    let f = fixture(Some(OWNER_SOTC));
    let p = plan(Some(Ps2Look::Sharp), ctx(GpuTier::High, GameWeight::Heavy));
    apply(&f.stores, &f.ini, Some(Ps2Look::Sharp), &p, true, &stopped).unwrap();
    let after = IniText::parse(&fs::read_to_string(&f.ini).unwrap());
    assert_eq!(
        after.get(GS, "upscale_multiplier").unwrap().as_deref(),
        Some("3")
    );
    assert_eq!(
        after.get(GS, "accurate_blending_unit").unwrap().as_deref(),
        Some("3")
    );
    assert_eq!(after.get(GS, "TriFilter").unwrap().as_deref(), Some("2"));
}

#[test]
fn a_second_style_replaces_the_values_the_first_one_wrote_even_with_keep_mine_on() {
    let f = fixture(Some("[EmuCore/GS]\nOsdShowFPS = true\n"));
    let ctx = ctx(GpuTier::High, GameWeight::Standard);
    let sharp = plan(Some(Ps2Look::Sharp), ctx);
    let smooth = plan(Some(Ps2Look::Smooth), ctx);
    let first = apply(
        &f.stores,
        &f.ini,
        Some(Ps2Look::Sharp),
        &sharp,
        true,
        &stopped,
    )
    .unwrap();
    assert!(first.written > 0);
    // Sharp -> Smooth with "keep my own settings": EmuWiz's own values go.
    let rows = preview(&f.stores, &f.ini, &smooth).unwrap();
    assert!(
        rows.iter()
            .filter(|r| !r.unchanged)
            .all(|r| !r.overrides_yours)
    );
    let second = apply(
        &f.stores,
        &f.ini,
        Some(Ps2Look::Smooth),
        &smooth,
        true,
        &stopped,
    )
    .unwrap();
    assert!(second.written > 0, "switching style must write");
    assert!(second.kept_yours.is_empty());
    let text = fs::read_to_string(&f.ini).unwrap();
    assert!(text.contains("OsdShowFPS = true"));
    // A value the player had before any style is theirs, and is named when kept.
    let g = fixture(Some("[EmuCore/GS]\nupscale_multiplier = 7\n"));
    let report = apply(
        &g.stores,
        &g.ini,
        Some(Ps2Look::Sharp),
        &sharp,
        true,
        &stopped,
    )
    .unwrap();
    assert!(report.kept_yours.contains(&"upscale_multiplier"));
    assert!(
        fs::read_to_string(&g.ini)
            .unwrap()
            .contains("upscale_multiplier = 7")
    );
}

#[test]
fn preview_shows_what_changes_and_flags_the_persons_own_values() {
    let f = fixture(Some(OWNER_SOTC));
    let p = plan(Some(Ps2Look::Sharp), ctx(GpuTier::High, GameWeight::Heavy));
    let rows = preview(&f.stores, &f.ini, &p).unwrap();
    let row = |k: &str| rows.iter().find(|r| r.key == k).unwrap().clone();
    assert!(row("MaxAnisotropy").unchanged);
    // On this card, for this heavy game, Sharp's size equals the owner's own 3x.
    assert!(row("upscale_multiplier").unchanged);
    assert!(row("fxaa").overrides_yours && !row("fxaa").unchanged);
    assert_eq!(row("fxaa").new, "false");
    assert!(row("accurate_blending_unit").unchanged);
    assert!(row("TriFilter").current.is_none());
    // Preview never writes.
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), OWNER_SOTC);
    assert!(!f.stores.journal.exists());
}

#[test]
fn line_endings_comments_and_unknown_keys_survive() {
    let original = "; my notes\r\n[EmuCore/GS]\r\nMysteryKey = 1\r\nfxaa = true\r\n";
    let f = fixture(Some(original));
    let p = plan(
        Some(Ps2Look::Authentic),
        ctx(GpuTier::Mid, GameWeight::Standard),
    );
    apply(
        &f.stores,
        &f.ini,
        Some(Ps2Look::Authentic),
        &p,
        false,
        &stopped,
    )
    .unwrap();
    let after = fs::read_to_string(&f.ini).unwrap();
    assert!(after.starts_with("; my notes\r\n[EmuCore/GS]\r\nMysteryKey = 1\r\n"));
    assert!(!after.replace("\r\n", "").contains('\n'));
}

#[test]
fn an_ambiguous_file_is_refused_and_left_alone() {
    let original = "[EmuCore/GS]\nfxaa = true\nfxaa = false\n";
    let f = fixture(Some(original));
    let p = plan(
        Some(Ps2Look::Sharp),
        ctx(GpuTier::Mid, GameWeight::Standard),
    );
    assert!(apply(&f.stores, &f.ini, Some(Ps2Look::Sharp), &p, false, &stopped).is_err());
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
}

#[test]
fn keys_outside_the_allowlist_are_refused() {
    let f = fixture(Some(OWNER_SOTC));
    let bad = vec![KeyChange {
        section: SPU2,
        key: "DeviceName",
        value: "x".into(),
    }];
    assert!(apply(&f.stores, &f.ini, None, &bad, false, &stopped).is_err());
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), OWNER_SOTC);
}

#[test]
fn a_failed_journal_write_puts_the_file_back() {
    let f = fixture(Some(OWNER_SOTC));
    fs::create_dir_all(&f.stores.journal).unwrap(); // a folder where the journal file goes
    let p = plan(Some(Ps2Look::Sharp), ctx(GpuTier::High, GameWeight::Heavy));
    assert!(apply(&f.stores, &f.ini, Some(Ps2Look::Sharp), &p, false, &stopped).is_err());
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), OWNER_SOTC);
}

#[test]
fn game_file_names_need_a_verified_serial_and_checksum() {
    let d = Path::new("/x");
    assert_eq!(
        game_ini_path(d, "SCUS-97472", "c19a374e").unwrap(),
        d.join("gamesettings/SCUS-97472_C19A374E.ini")
    );
    assert!(game_ini_path(d, "../evil", "C19A374E").is_err());
    assert!(game_ini_path(d, "SCUS-97472", "zz").is_err());
    assert!(game_ini_path(d, "", "C19A374E").is_err());
}

/// A native `pcsx2-qt` with a marker beside it is portable (PCSX2 reads the
/// marker beside its own binary); an AppImage with `portable.ini` beside it
/// is not (PCSX2 reads the marker only inside the image), so it uses the
/// per-user folder, as the owner's AppImage really does.
#[test]
fn only_a_marker_beside_the_program_itself_makes_pcsx2_portable() {
    let dir = tempfile::tempdir().unwrap();
    let xdg = dir.path().join("config");
    fs::create_dir_all(xdg.join("PCSX2")).unwrap();
    let native = dir.path().join("extracted/pcsx2-qt");
    fs::create_dir_all(native.parent().unwrap()).unwrap();
    fs::write(&native, "").unwrap();
    fs::write(dir.path().join("extracted/portable.txt"), "").unwrap();
    assert_eq!(
        data_dir_for(&native, dir.path(), &xdg),
        Some(fs::canonicalize(dir.path().join("extracted")).unwrap())
    );
    let appimage = dir.path().join("Applications/PCSX2/PCSX2.AppImage");
    fs::create_dir_all(appimage.parent().unwrap()).unwrap();
    fs::write(&appimage, "").unwrap();
    fs::write(dir.path().join("Applications/PCSX2/portable.ini"), "").unwrap();
    assert_eq!(
        data_dir_for(&appimage, dir.path(), &xdg),
        Some(xdg.join("PCSX2"))
    );
}

#[test]
fn a_custom_xdg_config_home_is_used_for_the_native_profile() {
    let dir = tempfile::tempdir().unwrap();
    let xdg = dir.path().join("custom-config");
    fs::create_dir_all(xdg.join("PCSX2")).unwrap();
    let exe = dir.path().join("bin/pcsx2-qt");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, "").unwrap();
    assert_eq!(
        data_dir_for(&exe, dir.path(), &xdg),
        Some(xdg.join("PCSX2"))
    );
    // The default ~/.config is not consulted when another folder is given.
    fs::create_dir_all(dir.path().join(".config/PCSX2")).unwrap();
    assert_eq!(
        data_dir_for(&exe, dir.path(), &xdg),
        Some(xdg.join("PCSX2"))
    );
}

#[test]
fn a_planted_symlink_at_the_old_temp_name_is_never_written_through() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("victim.txt");
    fs::write(&target, "keep me").unwrap();
    let ini = dir.path().join("game.ini");
    std::os::unix::fs::symlink(&target, dir.path().join(".game.ini.apollo-tmp")).unwrap();
    write_atomic(&ini, "[EmuCore/GS]\nfilter = 2\n").unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "keep me");
    assert!(fs::read_to_string(&ini).unwrap().contains("filter = 2"));
    let leftovers = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains("apollo-tmp-"))
        .count();
    assert_eq!(leftovers, 0);
}

#[test]
fn undo_finds_a_change_made_in_another_pcsx2_through_the_journal_path() {
    let f = fixture(Some(OWNER_SOTC));
    let p = plan(Some(Ps2Look::Sharp), ctx(GpuTier::High, GameWeight::Heavy));
    apply(&f.stores, &f.ini, Some(Ps2Look::Sharp), &p, false, &stopped).unwrap();
    // Today's lookup points at a different PCSX2 (same game file name).
    let other = f
        ._dir
        .path()
        .join("elsewhere/gamesettings/SCUS-97472_C19A374E.ini");
    assert!(!can_undo(&f.stores, &other));
    let target = undo_target(&f.stores, &other).unwrap();
    assert_eq!(target, f.ini);
    assert!(undo(&f.stores, &target, &stopped).unwrap().is_some());
    assert_eq!(undo_target(&f.stores, &other), None);
}

#[test]
fn an_emulator_that_was_never_started_gets_no_style_and_no_folder() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("PCSX2");
    let why = require_started(&data).unwrap_err();
    assert!(why.starts_with("Start PCSX2 once, then choose a style."));
    assert!(!data.exists());
    fs::create_dir_all(data.join("inis")).unwrap();
    assert!(
        require_started(&data).is_err(),
        "a folder alone is not a start"
    );
    fs::write(data.join("inis/PCSX2.ini"), "[EmuCore/GS]\n").unwrap();
    assert!(require_started(&data).is_ok());
}

#[test]
fn styles_need_a_pcsx2_version_the_keys_were_read_for() {
    assert!(styles_supported(None).is_err());
    assert!(styles_supported(Some((1, 6, 0))).is_err());
    assert!(styles_supported(Some((1, 7, 5000))).is_ok());
    assert!(styles_supported(Some((2, 0, 0))).is_ok());
    assert!(styles_supported(Some((2, 8, 2))).is_ok());
}

#[test]
fn nothing_about_sound_is_ever_in_a_picture_plan() {
    for look in Ps2Look::ALL {
        for c in plan(Some(look), ctx(GpuTier::High, GameWeight::Standard)) {
            assert_eq!(c.section, GS, "{} is not a picture setting", c.key);
        }
    }
    assert!(!TUNING_KEYS.iter().any(|(s, _)| *s == SPU2));
}

#[test]
fn apply_and_undo_refuse_while_pcsx2_runs_and_the_login_is_not_in_the_backup() {
    let with_login = format!("{OWNER_SOTC}\n[Achievements]\nToken = made-up-value-2\n");
    let f = fixture(Some(&with_login));
    let p = plan(
        Some(Ps2Look::Sharp),
        ctx(GpuTier::High, GameWeight::Standard),
    );
    let running = || RunState::Running;
    assert!(apply(&f.stores, &f.ini, Some(Ps2Look::Sharp), &p, false, &running).is_err());
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), with_login);
    let report = apply(&f.stores, &f.ini, Some(Ps2Look::Sharp), &p, false, &stopped).unwrap();
    let backup = fs::read_to_string(report.backup.unwrap()).unwrap();
    assert!(!backup.contains("made-up-value-2") && !backup.contains("Achievements"));
    assert!(
        fs::read_to_string(&f.ini)
            .unwrap()
            .contains("Token = made-up-value-2")
    );
    assert!(undo(&f.stores, &f.ini, &running).is_err());
    assert!(can_undo(&f.stores, &f.ini));
}

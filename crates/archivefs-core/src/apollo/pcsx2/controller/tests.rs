use super::*;

fn keyboard_pad() -> String {
    let mut s = String::from(
        "[UI]\nSettingsVersion = 1\n\n[EmuCore]\nEnableCheats = false\n\n[Pad]\nMultitapPort1 = false\n\n[Pad1]\nType = DualShock2\nDeadzone = 0.25\nAxisScale = 1.33\nLargeMotorScale = 0.8\n",
    );
    for (k, v) in [
        ("Up", "Keyboard/Up"),
        ("Right", "Keyboard/Right"),
        ("Down", "Keyboard/Down"),
        ("Left", "Keyboard/Left"),
        ("Triangle", "Keyboard/I"),
        ("Circle", "Keyboard/L"),
        ("Cross", "Keyboard/K"),
        ("Square", "Keyboard/J"),
        ("Select", "Keyboard/Backspace"),
        ("Start", "Keyboard/Return"),
        ("L1", "Keyboard/Q"),
        ("L2", "Keyboard/1"),
        ("R1", "Keyboard/E"),
        ("R2", "Keyboard/3"),
        ("L3", "Keyboard/2"),
        ("R3", "Keyboard/4"),
        ("LUp", "Keyboard/W"),
        ("LRight", "Keyboard/D"),
        ("LDown", "Keyboard/S"),
        ("LLeft", "Keyboard/A"),
        ("RUp", "Keyboard/T"),
        ("RRight", "Keyboard/H"),
        ("RDown", "Keyboard/G"),
        ("RLeft", "Keyboard/F"),
    ] {
        s.push_str(&format!("{k} = {v}\n"));
    }
    s.push_str(
        "\n[Pad2]\nType = None\n\n[Hotkeys]\nToggleFullscreen = Keyboard/Alt & Keyboard/Return\n",
    );
    s
}

fn no_pad() -> String {
    "[UI]\nSettingsVersion = 1\n\n[Pad1]\nType = None\n\n[Pad2]\nType = None\n".into()
}

struct Fx {
    dir: tempfile::TempDir,
    ini: PathBuf,
    stores: Pcsx2Stores,
}

fn fx(text: &str) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let ini = dir.path().join("PCSX2.ini");
    fs::write(&ini, text).unwrap();
    let stores = Pcsx2Stores {
        journal: dir.path().join("journal.json"),
        backups: dir.path().join("backups"),
    };
    Fx { dir, ini, stores }
}

const CLOSED: &dyn Fn() -> RunState = &|| RunState::Stopped;

#[test]
fn a_fully_keyboard_pad_is_called_set_up_for_keyboard() {
    let s = analyze(Some(&keyboard_pad())).unwrap();
    assert_eq!(s.verdict, PadVerdict::Keyboard);
    assert_eq!(s.mapped_essential(), 24);
    assert!(s.missing().is_empty());
    assert!(s.devices.is_empty());
}

#[test]
fn a_pad_that_is_off_or_missing_is_not_set_up() {
    assert_eq!(
        analyze(Some(&no_pad())).unwrap().verdict,
        PadVerdict::NotSetUp
    );
    assert_eq!(analyze(None).unwrap().verdict, PadVerdict::NotSetUp);
}

#[test]
fn a_fully_mapped_controller_pad_offers_no_change_and_names_its_number() {
    let fx0 = fx(&no_pad());
    let filled = plan(&no_pad(), 2, Mode::FillMissing).unwrap();
    apply(&fx0.stores, &fx0.ini, &filled, CLOSED).unwrap();
    let text = fs::read_to_string(&fx0.ini).unwrap();
    let s = analyze(Some(&text)).unwrap();
    assert_eq!(s.verdict, PadVerdict::Controller);
    assert_eq!(s.devices, vec![2]);
    assert!(plan(&text, 0, Mode::ReplaceKeyboard).unwrap().is_empty());
}

#[test]
fn fill_missing_never_touches_an_existing_keyboard_binding() {
    let mut text = keyboard_pad();
    text = text.replace("Cross = Keyboard/K\n", "");
    let changes = plan(&text, 0, Mode::FillMissing).unwrap();
    let keys: Vec<&str> = changes.iter().map(|c| c.key.as_str()).collect();
    // Cross plus the three conveniences (analog, two rumble motors).
    assert_eq!(keys, ["Cross", "Analog", "LargeMotor", "SmallMotor"]);
    assert_eq!(changes[0].after, "SDL-0/FaceSouth");
}

#[test]
fn replace_keyboard_swaps_only_keyboard_buttons_and_shows_each_swap() {
    let mut text = keyboard_pad();
    text = text.replace("Start = Keyboard/Return", "Start = SDL-1/Start");
    let changes = plan(&text, 0, Mode::ReplaceKeyboard).unwrap();
    assert!(
        changes.iter().all(|c| c.key != "Start"),
        "controller button kept"
    );
    let cross = changes.iter().find(|c| c.key == "Cross").unwrap();
    assert_eq!(cross.before.as_deref(), Some("Keyboard/K"));
    assert!(
        preview_lines(&changes)
            .iter()
            .any(|l| l.contains("Keyboard/K becomes SDL-0/FaceSouth"))
    );
}

#[test]
fn a_pad_type_that_is_not_a_dualshock_says_so_instead_of_claiming_buttons_are_bound() {
    let t = "[Pad1]\nType = Guitar\n";
    let reason = plan(t, 0, Mode::FillMissing).unwrap_err();
    assert!(reason.contains("Guitar"));
    assert!(!reason.contains("already"));
}

#[test]
fn buttons_with_two_keyboard_bindings_are_named_when_replace_leaves_them() {
    let t = keyboard_pad().replace(
        "Cross = Keyboard/K\n",
        "Cross = Keyboard/K\nCross = Keyboard/Z\n",
    );
    assert_eq!(skipped_multi_keyboard(&t), vec!["Cross"]);
    assert!(skipped_multi_keyboard(&keyboard_pad()).is_empty());
}

#[test]
fn off_pad_gets_the_pad_type_and_every_button() {
    let changes = plan(&no_pad(), 0, Mode::FillMissing).unwrap();
    assert_eq!(changes[0].key, "Type");
    assert_eq!(changes[0].after, "DualShock2");
    assert_eq!(changes.len(), 1 + PAD_KEYS.len());
}

#[test]
fn apply_merges_keeps_everything_else_and_undo_is_byte_exact() {
    let original = keyboard_pad().replace("Cross = Keyboard/K\n", "");
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    let r = apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    assert_eq!(r.written, 4);
    let after = fs::read_to_string(&f.ini).unwrap();
    assert!(after.contains("Deadzone = 0.25"));
    assert!(after.contains("LargeMotorScale = 0.8"));
    assert!(after.contains("Up = Keyboard/Up"));
    assert!(after.contains("Cross = SDL-0/FaceSouth"));
    assert!(can_undo(&f.stores, &f.ini));
    let u = undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(u.restored_exactly);
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
    assert!(!can_undo(&f.stores, &f.ini));
    drop(f.dir);
}

#[test]
fn undo_after_pcsx2_rewrote_the_file_takes_back_only_what_still_holds() {
    let original = no_pad();
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    // PCSX2 rewrote the file after a game: other settings moved, and the
    // player re-bound Start by hand.
    let mut t = fs::read_to_string(&f.ini).unwrap();
    t = t.replace(
        "[UI]\nSettingsVersion = 1",
        "[UI]\nSettingsVersion = 2\nTheme = dark",
    );
    t = t.replace("Start = SDL-0/Start", "Start = SDL-0/Guide");
    fs::write(&f.ini, &t).unwrap();
    let u = undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(!u.restored_exactly);
    assert_eq!(u.left, vec!["Start".to_string()]);
    let after = fs::read_to_string(&f.ini).unwrap();
    assert!(
        after.contains("SettingsVersion = 2"),
        "unrelated change kept"
    );
    assert!(
        after.contains("Start = SDL-0/Guide"),
        "player's own key kept"
    );
    assert!(!after.contains("Cross ="), "our added key taken back");
    assert!(
        after.contains("Type = None"),
        "pad type back to what it was"
    );
}

#[test]
fn running_or_unknown_refuses_apply_and_undo_and_writes_nothing() {
    let f = fx(&no_pad());
    let changes = plan(&no_pad(), 0, Mode::FillMissing).unwrap();
    for state in [RunState::Running, RunState::Unknown] {
        let e = apply(&f.stores, &f.ini, &changes, &move || state).unwrap_err();
        assert!(e.contains("PCSX2") || e.contains("tell"));
        assert_eq!(fs::read_to_string(&f.ini).unwrap(), no_pad());
    }
    assert!(!f.stores.backups.exists());
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    for state in [RunState::Running, RunState::Unknown] {
        assert!(undo(&f.stores, &f.ini, &move || state).is_err());
    }
    assert!(can_undo(&f.stores, &f.ini));
}

#[test]
fn apply_refuses_when_a_key_changed_since_the_preview() {
    let original = keyboard_pad().replace("Cross = Keyboard/K\n", "");
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    fs::write(
        &f.ini,
        original.replace("[Pad2]", "Cross = Keyboard/Z\n\n[Pad2]"),
    )
    .unwrap();
    assert!(apply(&f.stores, &f.ini, &changes, CLOSED).is_err());
}

#[test]
fn a_symlinked_settings_file_is_refused() {
    let f = fx(&no_pad());
    let link = f.dir.path().join("link.ini");
    std::os::unix::fs::symlink(&f.ini, &link).unwrap();
    let changes = plan(&no_pad(), 0, Mode::FillMissing).unwrap();
    assert!(apply(&f.stores, &link, &changes, CLOSED).is_err());
}

#[test]
fn a_first_run_install_with_no_settings_file_is_never_given_a_partial_one() {
    let dir = tempfile::tempdir().unwrap();
    let ini = dir.path().join("inis/PCSX2.ini");
    let stores = Pcsx2Stores {
        journal: dir.path().join("journal.json"),
        backups: dir.path().join("backups"),
    };
    let changes = plan("", 0, Mode::FillMissing).unwrap();
    let e = apply(&stores, &ini, &changes, CLOSED).unwrap_err();
    assert!(e.contains("Start PCSX2 once"));
    assert!(!ini.exists() && !ini.parent().unwrap().exists());
}

// ------------------------------------------------- second controller (streaming)

/// A realistic file with player 1 mapped to controller 0, as PCSX2's own
/// automatic mapping writes it.
fn mapped_to_zero() -> String {
    let f = fx(&no_pad());
    let changes = plan(&no_pad(), 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    fs::read_to_string(&f.ini).unwrap()
}

#[test]
fn the_second_controller_copies_every_input_for_the_other_number() {
    let text = mapped_to_zero();
    let changes = plan_second_pad(&text, 1).unwrap();
    // All 24 buttons and sticks, the analog button and both rumble motors.
    assert_eq!(changes.len(), PAD_KEYS.len());
    assert!(
        changes
            .iter()
            .all(|c| c.kind == ChangeKind::AddLine && c.before.is_some())
    );
    // What Preview saw on the button, so Apply can refuse when it changed since.
    assert_eq!(
        changes
            .iter()
            .find(|c| c.key == "Cross")
            .unwrap()
            .before
            .as_deref(),
        Some("SDL-0/FaceSouth")
    );
    let get = |k: &str| changes.iter().find(|c| c.key == k).unwrap().after.clone();
    assert_eq!(get("Cross"), "SDL-1/FaceSouth");
    assert_eq!(get("L2"), "SDL-1/+LeftTrigger");
    assert_eq!(get("LUp"), "SDL-1/-LeftY");
    assert_eq!(get("RRight"), "SDL-1/+RightX");
    assert_eq!(get("Analog"), "SDL-1/Guide");
    assert_eq!(get("LargeMotor"), "SDL-1/LargeMotor");
}

#[test]
fn the_second_controller_copies_the_players_own_layout_not_the_default() {
    let text = mapped_to_zero().replace("Cross = SDL-0/FaceSouth", "Cross = SDL-0/FaceEast");
    let c = plan_second_pad(&text, 1).unwrap();
    assert_eq!(
        c.iter().find(|c| c.key == "Cross").unwrap().after,
        "SDL-1/FaceEast"
    );
}

#[test]
fn a_button_that_already_has_the_other_number_is_skipped() {
    let mut text = mapped_to_zero();
    text = text.replace(
        "Cross = SDL-0/FaceSouth\n",
        "Cross = SDL-0/FaceSouth\nCross = SDL-1/FaceSouth\n",
    );
    let c = plan_second_pad(&text, 1).unwrap();
    assert!(c.iter().all(|c| c.key != "Cross"));
    assert_eq!(c.len(), PAD_KEYS.len() - 1);
}

#[test]
fn a_keyboard_only_pad_has_no_layout_to_copy() {
    let e = plan_second_pad(&keyboard_pad(), 1).unwrap_err();
    assert!(e.contains("isn't mapped to a game controller"));
}

#[test]
fn it_is_refused_when_player_two_already_uses_that_number() {
    let text = mapped_to_zero().replace(
        "[Pad2]\nType = None",
        "[Pad2]\nType = DualShock2\nCross = SDL-1/FaceSouth",
    );
    let e = plan_second_pad(&text, 1).unwrap_err();
    assert!(e.contains("player 2") && e.contains("both players"), "{e}");
    // Another number is still fine.
    assert!(plan_second_pad(&text, 2).is_ok());
}

#[test]
fn apply_refuses_if_player_two_took_the_number_after_the_preview() {
    let text = mapped_to_zero();
    let f = fx(&text);
    let changes = plan_second_pad(&text, 1).unwrap();
    fs::write(
        &f.ini,
        text.replace(
            "[Pad2]\nType = None",
            "[Pad2]\nType = DualShock2\nUp = SDL-1/DPadUp",
        ),
    )
    .unwrap();
    assert!(apply(&f.stores, &f.ini, &changes, CLOSED).is_err());
}

#[test]
fn second_controller_apply_keeps_what_is_there_and_undo_is_byte_exact() {
    let text = mapped_to_zero();
    let f = fx(&text);
    let changes = plan_second_pad(&text, 1).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    let after = fs::read_to_string(&f.ini).unwrap();
    assert!(after.contains("Cross = SDL-0/FaceSouth\nCross = SDL-1/FaceSouth\n"));
    let s = analyze(Some(&after)).unwrap();
    assert_eq!(s.verdict, PadVerdict::Controller);
    assert_eq!(s.devices, vec![0, 1]);
    // Already two numbers: no further numbers are offered for the same pad.
    assert_eq!(suggest_second_device(&s), 2);
    let u = undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(u.restored_exactly);
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), text);
}

#[test]
fn undo_works_on_the_file_as_pcsx2_rewrote_it_in_a_different_order() {
    let text = mapped_to_zero();
    let f = fx(&text);
    let changes = plan_second_pad(&text, 1).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    // PCSX2 saved after a game: it lists the second line first for some
    // buttons, moves a section and changes an unrelated setting.
    let mut t = fs::read_to_string(&f.ini).unwrap();
    t = t.replace(
        "Cross = SDL-0/FaceSouth\nCross = SDL-1/FaceSouth\n",
        "Cross = SDL-1/FaceSouth\nCross = SDL-0/FaceSouth\n",
    );
    t = t.replace("SettingsVersion = 1", "SettingsVersion = 3");
    fs::write(&f.ini, &t).unwrap();
    let u = undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(!u.restored_exactly);
    assert!(u.left.is_empty());
    let after = fs::read_to_string(&f.ini).unwrap();
    assert!(after.contains("Cross = SDL-0/FaceSouth\n"));
    assert!(!after.contains("SDL-1/"));
    assert!(after.contains("SettingsVersion = 3"));
}

#[test]
fn undo_leaves_a_line_the_player_already_removed_and_says_so() {
    let text = mapped_to_zero();
    let f = fx(&text);
    let changes = plan_second_pad(&text, 1).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    let t = fs::read_to_string(&f.ini)
        .unwrap()
        .replace("Start = SDL-1/Start\n", "")
        .replace("[UI]\n", "[UI]\nExtra = 1\n");
    fs::write(&f.ini, t).unwrap();
    let u = undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert_eq!(u.left, vec!["Start".to_string()]);
}

#[test]
fn repeated_pad_lines_do_not_upset_the_other_pcsx2_editors() {
    use crate::apollo::pcsx2::IniText;
    let text = mapped_to_zero();
    let f = fx(&text);
    let changes = plan_second_pad(&text, 1).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    let with_repeats = fs::read_to_string(&f.ini).unwrap();
    // The text round-trips byte for byte, and writing a graphics key
    // elsewhere in the file keeps every repeated pad line.
    let mut ini = IniText::parse(&with_repeats);
    assert_eq!(ini.text(), with_repeats);
    ini.set("EmuCore/GS", "upscale_multiplier", "3").unwrap();
    let edited = ini.text();
    assert_eq!(edited.matches("SDL-1/").count(), PAD_KEYS.len());
    assert_eq!(
        IniText::parse(&edited)
            .values("Pad1", "Cross")
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn versions_are_read_from_names_metadata_and_the_log() {
    assert_eq!(parse_version("v2.8.2"), Some((2, 8, 2)));
    assert_eq!(
        parse_version("pcsx2-v2.0.1-linux-appimage-x64-Qt.AppImage"),
        Some((2, 0, 1))
    );
    assert_eq!(parse_version("pcsx2-qt"), None);
    assert_eq!(parse_version("v1.7.5000"), Some((1, 7, 5000)));
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("flatpak");
    let meta = root.join("app/net.pcsx2.PCSX2/current/active/files/share/metainfo");
    fs::create_dir_all(&meta).unwrap();
    fs::write(
        meta.join("net.pcsx2.PCSX2.metainfo.xml"),
        "<?xml version=\"1.0\"?><component><releases><release version=\"v2.8.2\" date=\"x\"/><release version=\"v2.7.0\"/></releases></component>",
    )
    .unwrap();
    assert_eq!(
        flatpak_version(&[dir.path().join("none"), root]),
        Some((2, 8, 2))
    );
    let logs = dir.path().join("logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(logs.join("emulog.txt"), "[ 0.2065] PCSX2 v2.8.2\n").unwrap();
    assert_eq!(logged_version(dir.path()), Some((2, 8, 2)));
}

#[test]
fn the_option_needs_a_known_version_of_two_or_newer_and_says_why() {
    assert!(second_pad_availability(Some((2, 8, 2))).is_ok());
    assert!(second_pad_availability(Some((2, 0, 0))).is_ok());
    assert!(
        second_pad_availability(Some((1, 7, 5000)))
            .unwrap_err()
            .contains("1.7.5000")
    );
    assert!(
        second_pad_availability(None)
            .unwrap_err()
            .contains("can't tell")
    );
}

#[test]
fn the_version_comes_from_the_installation_play_starts_not_a_stale_log() {
    use crate::apollo::pcsx2::installation::PlayInstallation;
    use crate::launch::installation::LaunchInstallation;
    use crate::patch_manager::Pcsx2InstallationType;
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("cfg/logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(logs.join("emulog.txt"), "[ 0.2] PCSX2 v1.7.5000\n").unwrap();
    let appimage = PlayInstallation {
        profile_id: "p".into(),
        installation_type: Pcsx2InstallationType::Portable,
        config_dir: dir.path().join("cfg"),
        executable: PathBuf::from("/apps/pcsx2-v2.4.0-linux-appimage-x64-Qt.AppImage"),
        installation: LaunchInstallation::AppImage {
            extract_and_run: false,
        },
    };
    // The program's own name beats the older log.
    assert_eq!(installation_version(&appimage, &[]), Some((2, 4, 0)));
    let unnamed = PlayInstallation {
        executable: PathBuf::from("/apps/pcsx2-qt"),
        ..appimage
    };
    // No better source: the log is the fallback.
    assert_eq!(installation_version(&unnamed, &[]), Some((1, 7, 5000)));
}

/// The text with every line holding an SDL binding removed, line endings kept.
fn without_sdl_lines(text: &str) -> String {
    text.split_inclusive('\n')
        .filter(|l| !l.contains("SDL-"))
        .collect()
}

#[test]
fn a_combination_with_a_controller_input_counts_as_the_players_own() {
    assert_eq!(
        kind_of("Keyboard/Shift & SDL-0/FaceSouth"),
        BindingKind::Controller
    );
    assert_eq!(kind_of("Keyboard/A & Keyboard/B"), BindingKind::Keyboard);
    let t = "[Pad1]\nType = DualShock2\nCross = Keyboard/Shift & SDL-0/FaceSouth\n";
    let changes = plan(t, 1, Mode::ReplaceKeyboard).unwrap();
    assert!(changes.iter().all(|c| c.key != "Cross"));
}

#[test]
fn the_first_mapping_refuses_a_number_another_player_uses() {
    let t = "[Pad1]\nType = None\n\n[Pad2]\nType = DualShock2\nCross = SDL-0/FaceSouth\n";
    let e = plan(t, 0, Mode::FillMissing).unwrap_err();
    assert!(e.contains("player 2"), "{e}");
    assert!(plan(t, 1, Mode::FillMissing).is_ok());
}

#[test]
fn apply_refuses_a_first_mapping_if_player_two_took_the_number_after_the_preview() {
    let before = "[Pad1]\nType = None\n\n[Pad2]\nType = None\n";
    let f = fx(before);
    let changes = plan(before, 0, Mode::FillMissing).unwrap();
    let taken = "[Pad1]\nType = None\n\n[Pad2]\nType = DualShock2\nCross = SDL-0/FaceSouth\n";
    fs::write(&f.ini, taken).unwrap();
    assert!(apply(&f.stores, &f.ini, &changes, CLOSED).is_err());
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), taken);
}

#[test]
fn pcsx2_starting_between_the_two_checks_stops_the_write() {
    let original = keyboard_pad().replace("Cross = Keyboard/K\n", "");
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    let calls = std::cell::Cell::new(0);
    let r = apply(&f.stores, &f.ini, &changes, &|| {
        calls.set(calls.get() + 1);
        if calls.get() >= 2 {
            RunState::Running
        } else {
            RunState::Stopped
        }
    });
    assert!(r.unwrap_err().contains("running"));
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
    assert!(!can_undo(&f.stores, &f.ini));
}

#[test]
fn the_file_is_read_again_after_the_second_check() {
    let original = keyboard_pad().replace("Cross = Keyboard/K\n", "");
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    let saved_by_pcsx2 = format!("{original}[Extra]\nSaved = 1\n");
    let calls = std::cell::Cell::new(0);
    let ini = f.ini.clone();
    let r = apply(&f.stores, &f.ini, &changes, &|| {
        calls.set(calls.get() + 1);
        if calls.get() == 2 {
            // PCSX2 started, saved and closed again between the two checks.
            fs::write(&ini, &saved_by_pcsx2).unwrap();
        }
        RunState::Stopped
    });
    assert!(r.unwrap_err().contains("changed"));
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), saved_by_pcsx2);
    assert!(!can_undo(&f.stores, &f.ini));
}

#[test]
fn the_rest_of_the_file_is_untouched_byte_for_byte_comments_included() {
    let original = format!(
        "; EmuWiz test file\n# a comment\n{}\n; trailing comment\n",
        keyboard_pad().replace("Cross = Keyboard/K\n", "")
    );
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    let after = fs::read_to_string(&f.ini).unwrap();
    assert_eq!(without_sdl_lines(&after), original);
    assert!(after.starts_with("; EmuWiz test file\n# a comment\n"));
    assert!(after.ends_with("; trailing comment\n"));
}

#[test]
fn a_file_with_mixed_line_endings_stays_as_it_was() {
    let original =
        "[UI]\r\nSettingsVersion = 1\r\n\r\n[Pad1]\nType = None\n\r\n[Pad2]\r\nType = None\r\n";
    let f = fx(original);
    let changes = plan(original, 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
}

const LOGIN_LINE: &str = "Token = not-a-real-value-for-this-test";

fn with_achievements_in_the_middle() -> String {
    keyboard_pad().replace("Cross = Keyboard/K\n", "").replace(
        "\n[Pad2]",
        &format!("\n[Achievements]\nEnabled = true\n{LOGIN_LINE}\n\n[Pad2]"),
    )
}

#[test]
fn the_backup_never_holds_the_achievements_section_and_undo_is_still_byte_exact() {
    let original = with_achievements_in_the_middle();
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    for entry in fs::read_dir(&f.stores.backups).unwrap() {
        let kept = fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!kept.contains("[Achievements]"));
        assert!(!kept.contains(LOGIN_LINE));
        assert!(kept.contains("[Pad2]"));
    }
    // The file itself still has the section after Apply.
    assert!(fs::read_to_string(&f.ini).unwrap().contains(LOGIN_LINE));
    let report = undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(report.restored_exactly);
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
}

#[test]
fn a_differently_written_achievements_header_is_kept_out_of_the_backup_too() {
    let original = with_achievements_in_the_middle().replace("[Achievements]", "[achievements]");
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    for entry in fs::read_dir(&f.stores.backups).unwrap() {
        let kept = fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!kept.to_lowercase().contains("[achievements]"));
        assert!(!kept.contains(LOGIN_LINE));
    }
    undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
}

#[test]
fn a_header_with_spaces_inside_the_brackets_is_kept_out_of_the_backup() {
    let original = with_achievements_in_the_middle().replace("[Achievements]", "[ Achievements ]");
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    for entry in fs::read_dir(&f.stores.backups).unwrap() {
        let kept = fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!kept.to_lowercase().contains("achievements"));
        assert!(!kept.contains(LOGIN_LINE));
    }
    undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
}

#[test]
fn a_header_with_a_comment_after_the_bracket_is_kept_out_of_the_backup() {
    let original =
        with_achievements_in_the_middle().replace("[Achievements]", "[Achievements] ; note");
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    for entry in fs::read_dir(&f.stores.backups).unwrap() {
        let kept = fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!kept.to_lowercase().contains("achievements"));
        assert!(!kept.contains(LOGIN_LINE));
    }
    undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
}

#[test]
fn an_achievements_header_that_cannot_be_read_refuses_apply_and_writes_nothing() {
    for bad in ["[Achievements", "[Achievements] junk"] {
        let original = with_achievements_in_the_middle().replace("[Achievements]", bad);
        let f = fx(&original);
        let changes = plan(&original, 0, Mode::FillMissing).unwrap();
        assert!(apply(&f.stores, &f.ini, &changes, CLOSED).is_err(), "{bad}");
        assert_eq!(fs::read_to_string(&f.ini).unwrap(), original, "{bad}");
        let backups = fs::read_dir(&f.stores.backups)
            .map(|d| d.count())
            .unwrap_or(0);
        assert_eq!(backups, 0, "{bad}");
    }
}

#[test]
fn undo_after_the_player_logged_out_keeps_their_logout_and_takes_back_the_buttons() {
    let original = with_achievements_in_the_middle();
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    let logged_out = fs::read_to_string(&f.ini)
        .unwrap()
        .replace(&format!("{LOGIN_LINE}\n"), "");
    fs::write(&f.ini, &logged_out).unwrap();
    let report = undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(!report.restored_exactly);
    let after = fs::read_to_string(&f.ini).unwrap();
    assert!(!after.contains(LOGIN_LINE));
    assert!(!after.contains("Cross = SDL-0"));
}

#[test]
fn a_damaged_journal_leaves_no_backup_behind() {
    let original = keyboard_pad().replace("Cross = Keyboard/K\n", "");
    let f = fx(&original);
    fs::write(journal_path(&PCSX2, &f.stores), "not json").unwrap();
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    assert!(apply(&f.stores, &f.ini, &changes, CLOSED).is_err());
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
    let left = fs::read_dir(&f.stores.backups).map_or(0, Iterator::count);
    assert_eq!(left, 0);
}

#[test]
fn apply_and_undo_keep_the_files_own_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let original = keyboard_pad().replace("Cross = Keyboard/K\n", "");
    let f = fx(&original);
    fs::set_permissions(&f.ini, fs::Permissions::from_mode(0o644)).unwrap();
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(&f.ini), 0o644);
    undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert_eq!(mode(&f.ini), 0o644);
}

#[test]
fn apply_keeps_each_lines_own_ending_in_a_file_that_mixes_them() {
    let original =
        "[UI]\r\nSettingsVersion = 1\r\n\r\n[Pad1]\nType = None\n\r\n[Pad2]\r\nType = None\r\n";
    let f = fx(original);
    let changes = plan(original, 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    let after = fs::read_to_string(&f.ini).unwrap();
    // Lines that were not touched keep their own endings.
    assert!(after.starts_with("[UI]\r\nSettingsVersion = 1\r\n\r\n[Pad1]\n"));
    assert!(after.ends_with("[Pad2]\r\nType = None\r\n"));
    assert!(after.contains("\n\r\n[Pad2]"));
}

#[test]
fn the_journal_never_holds_the_settings_file_and_backups_are_private() {
    let secret_line = "[Achievements]\nToken = not-a-real-value-for-this-test\n";
    let original = format!(
        "{}{secret_line}",
        keyboard_pad().replace("Cross = Keyboard/K\n", "")
    );
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    let journal = fs::read_to_string(journal_path(&PCSX2, &f.stores)).unwrap();
    assert!(!journal.contains("not-a-real-value-for-this-test"));
    assert!(!journal.contains("[Achievements]"));
    use std::os::unix::fs::PermissionsExt;
    let backups: Vec<_> = fs::read_dir(&f.stores.backups).unwrap().collect();
    assert_eq!(backups.len(), 1);
    let mode = backups[0]
        .as_ref()
        .unwrap()
        .metadata()
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o077, 0);
    let dir_mode = fs::metadata(&f.stores.backups)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(dir_mode & 0o077, 0);
    undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert_eq!(fs::read_dir(&f.stores.backups).unwrap().count(), 0);
}

/// Replace the keyboard buttons, then add the streaming pad: two Undos give
/// the original file back, byte for byte.
#[test]
fn two_applies_then_two_undos_give_the_original_back_byte_for_byte() {
    let original = keyboard_pad();
    let f = fx(&original);
    let first = plan(&original, 0, Mode::ReplaceKeyboard).unwrap();
    apply(&f.stores, &f.ini, &first, CLOSED).unwrap();
    let mid = fs::read_to_string(&f.ini).unwrap();
    let second = plan_second_pad(&mid, 1).unwrap();
    apply(&f.stores, &f.ini, &second, CLOSED).unwrap();
    assert_eq!(fs::read_dir(&f.stores.backups).unwrap().count(), 2);
    assert!(
        undo(&f.stores, &f.ini, CLOSED)
            .unwrap()
            .unwrap()
            .restored_exactly
    );
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), mid);
    assert!(
        undo(&f.stores, &f.ini, CLOSED)
            .unwrap()
            .unwrap()
            .restored_exactly
    );
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
    assert_eq!(fs::read_dir(&f.stores.backups).unwrap().count(), 0);
}

#[test]
fn a_missing_backup_is_said_and_the_buttons_are_still_taken_back() {
    let original = keyboard_pad().replace("Cross = Keyboard/K\n", "");
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    let r = apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    fs::remove_file(&r.backup).unwrap();
    let u = undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(!u.restored_exactly);
    assert!(u.note.unwrap().contains("missing"));
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
}

#[test]
fn a_changed_backup_is_never_restored_unchecked() {
    let original = keyboard_pad().replace("Cross = Keyboard/K\n", "");
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    let r = apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    fs::write(&r.backup, "[Pad1]\nType = None\n").unwrap();
    let u = undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(!u.restored_exactly);
    assert!(u.note.unwrap().contains("changed"));
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
}

#[test]
fn undo_reads_the_file_again_after_its_second_check() {
    let original = keyboard_pad().replace("Cross = Keyboard/K\n", "");
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    let calls = std::cell::Cell::new(0);
    let ini = f.ini.clone();
    let u = undo(&f.stores, &f.ini, &|| {
        calls.set(calls.get() + 1);
        if calls.get() == 2 {
            // PCSX2 started, saved a new setting and closed again.
            let t = fs::read_to_string(&ini).unwrap();
            fs::write(&ini, t.replace("Deadzone = 0.25", "Deadzone = 0.5")).unwrap();
        }
        RunState::Stopped
    })
    .unwrap()
    .unwrap();
    assert!(!u.restored_exactly);
    let after = fs::read_to_string(&f.ini).unwrap();
    assert!(after.contains("Deadzone = 0.5"));
    assert!(!after.contains("Cross = SDL-0/FaceSouth"));
}

#[test]
fn undo_still_reaches_a_change_made_to_an_earlier_copy_and_knows_its_program() {
    let original = keyboard_pad().replace("Cross = Keyboard/K\n", "");
    let earlier = fx(&original);
    let changes = plan(&original, 0, Mode::FillMissing).unwrap();
    let program = PathBuf::from("/apps/pcsx2/pcsx2.AppImage");
    apply_with_program(
        &earlier.stores,
        &earlier.ini,
        Some(&program),
        &changes,
        CLOSED,
    )
    .unwrap();
    assert_eq!(
        undoable_files(&earlier.stores),
        vec![Undoable {
            ini: earlier.ini.clone(),
            program: Some(program)
        }]
    );
    assert!(
        undo(&earlier.stores, &earlier.ini, CLOSED)
            .unwrap()
            .is_some()
    );
    assert!(undoable_files(&earlier.stores).is_empty());
}

/// A write that fails while the journal is full must not cost the oldest
/// record or its backup: they are dropped only after a successful write.
#[test]
fn a_failed_write_with_a_full_journal_keeps_the_oldest_record_and_its_backup() {
    use std::os::unix::fs::PermissionsExt;
    let original = keyboard_pad().replace("Cross = Keyboard/K\n", "");
    let dir = tempfile::tempdir().unwrap();
    let ini_dir = dir.path().join("ini");
    fs::create_dir(&ini_dir).unwrap();
    let ini = ini_dir.join("PCSX2.ini");
    fs::write(&ini, &original).unwrap();
    let stores = Pcsx2Stores {
        journal: dir.path().join("journal.json"),
        backups: dir.path().join("backups"),
    };
    let first = plan(&original, 0, Mode::FillMissing).unwrap();
    apply(&stores, &ini, &first, CLOSED).unwrap();
    // Fill the journal to its limit with records of the same file; the first
    // one keeps the real backup.
    let jpath = journal_path(&PCSX2, &stores);
    let mut journal = load_journal(&PCSX2, &jpath).unwrap();
    let oldest = journal.entries[0].clone();
    let oldest_backup = oldest.backup.clone();
    journal.entries = vec![oldest; MAX_JOURNAL_ENTRIES];
    save_journal(&jpath, &journal).unwrap();
    // The settings folder cannot be written to.
    fs::set_permissions(&ini_dir, fs::Permissions::from_mode(0o500)).unwrap();
    if fs::File::create(ini_dir.join("probe")).is_ok() {
        // Running as a user the permission does not stop (such as root): the
        // failure cannot be made here.
        fs::set_permissions(&ini_dir, fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }
    let now = fs::read_to_string(&ini).unwrap();
    let more = plan_second_pad(&now, 1).unwrap();
    let result = apply(&stores, &ini, &more, CLOSED);
    fs::set_permissions(&ini_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(result.is_err());
    let after = load_journal(&PCSX2, &jpath).unwrap();
    assert_eq!(after.entries.len(), MAX_JOURNAL_ENTRIES);
    assert_eq!(after.entries[0].backup, oldest_backup);
    assert!(oldest_backup.exists(), "the oldest backup must still exist");
    assert_eq!(fs::read_to_string(&ini).unwrap(), now);
}

/// A pad with a controller binding on every button is "set up" even when the
/// keyboard lines are still there, and says the keyboard is kept; a button
/// with no controller binding is not.
#[test]
fn a_controller_on_every_button_is_set_up_even_with_keyboard_lines_kept() {
    let text = no_pad();
    let f = fx(&text);
    let filled = plan(&text, 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &filled, CLOSED).unwrap();
    let after = fs::read_to_string(&f.ini).unwrap();
    let s = analyze(Some(&after)).unwrap();
    assert_eq!(s.verdict, PadVerdict::Controller);
    assert!(!s.keyboard_kept);
    // A keyboard line beside the controller one changes the note, not the verdict.
    let with_keyboard = after.replacen("[Pad1]\n", "[Pad1]\nCross = Keyboard/X\n", 1);
    let s = analyze(Some(&with_keyboard)).unwrap();
    assert_eq!(s.verdict, PadVerdict::Controller);
    assert!(s.keyboard_kept);
    // One button with only a keyboard line is not set up.
    let one_missing: String = after
        .lines()
        .map(|l| {
            if l.starts_with("Triangle = ") {
                "Triangle = Keyboard/S".to_string()
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let s = analyze(Some(&one_missing)).unwrap();
    assert_eq!(s.verdict, PadVerdict::Partial);
}

/// The default way: the controller is added BESIDE each keyboard button, the
/// keyboard stays, the pad becomes "Controller", and Undo is byte-exact.
#[test]
fn beside_keyboard_adds_the_controller_next_to_the_keyboard_and_undo_is_exact() {
    let original = keyboard_pad();
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::BesideKeyboard).unwrap();
    assert!(!changes.is_empty());
    assert!(changes.iter().any(|c| c.kind == ChangeKind::AddLine));
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    let after = fs::read_to_string(&f.ini).unwrap();
    assert!(after.contains("Cross = Keyboard/K"));
    assert!(after.contains("Cross = SDL-0/FaceSouth"));
    let s = analyze(Some(&after)).unwrap();
    assert_eq!(s.verdict, PadVerdict::Controller);
    assert!(s.keyboard_kept);
    // Nothing more to offer afterwards.
    assert!(plan(&after, 0, Mode::BesideKeyboard).unwrap().is_empty());
    let u = undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(u.restored_exactly);
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
}

fn apply_beside(text: &str) -> (Fx, String) {
    let f = fx(text);
    let changes = plan(text, 0, Mode::BesideKeyboard).unwrap();
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    let after = fs::read_to_string(&f.ini).unwrap();
    (f, after)
}

/// R1: a button the player changed after Preview is refused, and an
/// identical line is never added twice.
#[test]
fn a_button_changed_after_preview_is_refused_and_no_line_is_added_twice() {
    let original = keyboard_pad();
    let f = fx(&original);
    let changes = plan(&original, 0, Mode::BesideKeyboard).unwrap();
    // The player re-binds Cross in the emulator after Preview.
    let edited = original.replace("Cross = Keyboard/K\n", "Cross = Keyboard/Q\n");
    fs::write(&f.ini, &edited).unwrap();
    let err = apply(&f.stores, &f.ini, &changes, CLOSED).unwrap_err();
    assert!(err.contains("changed since the preview"), "{err}");
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), edited);
    // A second Apply on the applied file adds nothing.
    let (_f2, after) = apply_beside(&original);
    assert_eq!(after.matches("Cross = SDL-0/FaceSouth").count(), 1);
    assert!(plan(&after, 0, Mode::BesideKeyboard).unwrap().is_empty());
}

/// R2: an empty `Cross =` line is set, not given a second line.
#[test]
fn an_empty_button_line_is_set_not_added() {
    let text = keyboard_pad().replace("Cross = Keyboard/K\n", "Cross =\n");
    let changes = plan(&text, 0, Mode::BesideKeyboard).unwrap();
    let c = changes.iter().find(|c| c.key == "Cross").unwrap();
    assert_eq!(c.kind, ChangeKind::Set);
}

/// R3: after Apply created a key and the player added a line beside ours,
/// Undo takes back only our line.
#[test]
fn undo_takes_back_only_our_line_when_the_player_added_one_beside_it() {
    let text = no_pad();
    let f = fx(&text);
    let filled = plan(&text, 0, Mode::FillMissing).unwrap();
    apply(&f.stores, &f.ini, &filled, CLOSED).unwrap();
    let after = fs::read_to_string(&f.ini).unwrap();
    let with_player = after.replacen(
        "Cross = SDL-0/FaceSouth\n",
        "Cross = SDL-0/FaceSouth\nCross = Keyboard/Z\n",
        1,
    );
    assert_ne!(with_player, after);
    fs::write(&f.ini, &with_player).unwrap();
    let u = undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(!u.restored_exactly);
    let now = fs::read_to_string(&f.ini).unwrap();
    assert!(now.contains("Cross = Keyboard/Z"));
    assert!(!now.contains("Cross = SDL-0/FaceSouth"));
}

/// R4: "Remove my keyboard buttons" works for a button with two lines: the
/// keyboard lines go, the controller line stays, Undo brings them back.
#[test]
fn remove_keyboard_works_on_buttons_with_several_lines_and_undo_restores_them() {
    let original = keyboard_pad();
    let (f, beside) = apply_beside(&original);
    let doubled = beside.replacen(
        "Cross = Keyboard/K\n",
        "Cross = Keyboard/K\nCross = Keyboard/Z\n",
        1,
    );
    fs::write(&f.ini, &doubled).unwrap();
    let changes = plan(&doubled, 0, Mode::ReplaceKeyboard).unwrap();
    assert!(
        changes
            .iter()
            .filter(|c| c.key == "Cross")
            .all(|c| c.kind == ChangeKind::RemoveLine)
    );
    assert_eq!(changes.iter().filter(|c| c.key == "Cross").count(), 2);
    apply(&f.stores, &f.ini, &changes, CLOSED).unwrap();
    let after = fs::read_to_string(&f.ini).unwrap();
    assert!(!after.contains("Keyboard/K"));
    assert!(!after.contains("Keyboard/Z"));
    assert!(after.contains("Cross = SDL-0/FaceSouth"));
    let s = analyze(Some(&after)).unwrap();
    assert_eq!(s.verdict, PadVerdict::Controller);
    assert!(!s.keyboard_kept);
    let u = undo(&f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(u.restored_exactly);
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), doubled);
}

/// F3: a header or key written differently is refused, never doubled.
#[test]
fn odd_headers_and_key_cases_are_refused_instead_of_adding_a_second_section() {
    for odd in [
        keyboard_pad().replace("[Pad1]", "[pad1]"),
        keyboard_pad().replace("[Pad1]", "[Pad1] ; mine"),
        keyboard_pad().replace("Cross = Keyboard/K", "cross = Keyboard/K"),
    ] {
        assert!(plan(&odd, 0, Mode::BesideKeyboard).is_err(), "{odd}");
    }
}

/// F4: another pad type with leftover bindings is never "Ready".
#[test]
fn another_pad_type_is_never_ready() {
    let (_f, after) = apply_beside(&keyboard_pad());
    let gun = after.replace("Type = DualShock2", "Type = GunCon2");
    let s = analyze(Some(&gun)).unwrap();
    assert_ne!(s.verdict, PadVerdict::Controller);
    assert!(s.other_pad_type);
}

/// M1: if the controller line is removed in the emulator after Preview, the
/// removal of the keyboard line is refused (the button would end up empty).
#[test]
fn removing_the_keyboard_line_is_refused_when_the_controller_line_went_after_preview() {
    let original = keyboard_pad();
    let (f, beside) = apply_beside(&original);
    let changes = plan(&beside, 0, Mode::ReplaceKeyboard).unwrap();
    assert!(changes.iter().any(|c| c.kind == ChangeKind::RemoveLine));
    // After Preview the player deletes the controller line of Cross.
    let edited = beside.replace("Cross = SDL-0/FaceSouth\n", "");
    assert_ne!(edited, beside);
    fs::write(&f.ini, &edited).unwrap();
    let err = apply(&f.stores, &f.ini, &changes, CLOSED).unwrap_err();
    assert!(err.contains("changed since the preview"), "{err}");
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), edited);
}

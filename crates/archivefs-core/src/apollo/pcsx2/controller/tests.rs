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
fn a_pad_type_that_is_not_a_dualshock_gets_no_plan() {
    let t = "[Pad1]\nType = Guitar\n";
    assert!(plan(t, 0, Mode::FillMissing).unwrap().is_empty());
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
fn the_placeholder_run_state_is_unknown_never_closed() {
    assert_eq!(pcsx2_run_state(), RunState::Unknown);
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

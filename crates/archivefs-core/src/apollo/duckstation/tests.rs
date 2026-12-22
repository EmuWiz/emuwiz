use std::fs;
use std::path::PathBuf;

use super::*;
use crate::apollo::pcsx2::Pcsx2Stores;
use crate::apollo::pcsx2::controller::{
    Mode, RunState, apply_with_program_for, plan_for, undo_for,
};

const CLOSED: &dyn Fn() -> RunState = &|| RunState::Stopped;
/// Made up: not a real login.
const LOGIN_LINE: &str = "Token = made-up-value-for-this-test";

fn digital_keyboard() -> String {
    let mut s = String::from(
        "[Main]\nSettingsVersion = 3\nApplyGameSettings = true\n\n[Cheevos]\nEnabled = true\nUsername = made-up-name\nTOKEN_PLACEHOLDER\n\n[ControllerPorts]\nMultitapMode = Disabled\n\n[Pad1]\nType = DigitalController\nDisableSOCD = false\n",
    )
    .replace("TOKEN_PLACEHOLDER", LOGIN_LINE);
    for (k, v) in [
        ("Up", "Keyboard/UpArrow"),
        ("Right", "Keyboard/RightArrow"),
        ("Down", "Keyboard/DownArrow"),
        ("Left", "Keyboard/LeftArrow"),
        ("Triangle", "Keyboard/I"),
        ("Cross", "Keyboard/K"),
        ("Start", "Keyboard/Enter"),
    ] {
        s.push_str(&format!("{k} = {v}\n"));
    }
    s.push_str("\n[Hotkeys]\nFastForward = Keyboard/Tab\n");
    s
}

struct Fx {
    _dir: tempfile::TempDir,
    ini: PathBuf,
    stores: Pcsx2Stores,
}

fn fx(text: &str) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let ini = dir.path().join("settings.ini");
    fs::write(&ini, text).unwrap();
    let stores = Pcsx2Stores {
        journal: dir.path().join("journal.json"),
        backups: dir.path().join("backups"),
    };
    Fx {
        _dir: dir,
        ini,
        stores,
    }
}

fn applied(original: &str, mode: Mode) -> Fx {
    let f = fx(original);
    let spec = spec_for(original);
    let changes = plan_for(spec, original, 0, mode).unwrap();
    apply_with_program_for(spec, &f.stores, &f.ini, None, &changes, CLOSED).unwrap();
    f
}

#[test]
fn bindings_use_only_the_names_duckstation_accepts() {
    for k in DIGITAL_KEYS.iter().chain(ANALOG_KEYS) {
        for bad in [
            "Cross", "Circle", "Square", "Triangle", "L1", "R1", "L2", "R2", "Face",
        ] {
            assert!(!k.binding.contains(bad), "{} -> {}", k.key, k.binding);
        }
    }
    assert_eq!(
        DIGITAL_KEYS
            .iter()
            .find(|k| k.key == "Cross")
            .unwrap()
            .binding,
        "A"
    );
    assert!(
        DIGITAL_KEYS
            .iter()
            .all(|k| k.key != "LargeMotor" && k.key != "L3")
    );
}

#[test]
fn a_digital_pad_gets_buttons_only_and_keeps_its_other_settings() {
    let original = digital_keyboard();
    assert_eq!(spec_for(&original).standard_type, "DigitalController");
    let changes = plan_for(spec_for(&original), &original, 0, Mode::FillMissing).unwrap();
    assert!(changes.iter().all(|c| c.key != "Type"));
    assert!(
        changes
            .iter()
            .any(|c| c.key == "Circle" && c.after == "SDL-0/B")
    );
    assert!(
        changes
            .iter()
            .all(|c| !c.key.starts_with('L') || c.key == "L1" || c.key == "L2")
    );
    let f = applied(&original, Mode::FillMissing);
    let after = fs::read_to_string(&f.ini).unwrap();
    assert!(after.contains("DisableSOCD = false"));
    assert!(
        after.contains("Cross = Keyboard/K"),
        "keyboard buttons stay"
    );
    assert!(after.contains("Circle = SDL-0/B"));
    assert!(after.contains("FastForward = Keyboard/Tab"));
}

#[test]
fn an_analog_pad_keeps_its_sticks_and_a_missing_type_is_set_explicitly() {
    let analog = "[Pad1]\nType = AnalogController\n";
    assert_eq!(spec_for(analog).standard_type, "AnalogController");
    let c = plan_for(spec_for(analog), analog, 1, Mode::FillMissing).unwrap();
    assert!(
        c.iter()
            .any(|c| c.key == "LLeft" && c.after == "SDL-1/-LeftX")
    );
    assert!(
        c.iter()
            .any(|c| c.key == "SmallMotor" && c.after == "SDL-1/SmallMotor")
    );
    let none = "[Main]\nSettingsVersion = 3\n";
    let c = plan_for(spec_for(none), none, 0, Mode::FillMissing).unwrap();
    assert!(
        c.iter()
            .any(|c| c.key == "Type" && c.after == "DigitalController")
    );
}

#[test]
fn a_pad_type_emu_wiz_does_not_map_is_refused() {
    let gun = "[Pad1]\nType = GunCon\n";
    let e = plan_for(spec_for(gun), gun, 0, Mode::FillMissing).unwrap_err();
    assert!(e.contains("GunCon"), "{e}");
}

#[test]
fn the_backup_never_holds_the_login_and_undo_is_byte_exact() {
    let original = digital_keyboard();
    let f = applied(&original, Mode::ReplaceKeyboard);
    for entry in fs::read_dir(&f.stores.backups).unwrap() {
        let kept = fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!kept.contains("[Cheevos]"));
        assert!(!kept.contains(LOGIN_LINE));
        assert!(kept.contains("[Hotkeys]"));
    }
    assert!(fs::read_to_string(&f.ini).unwrap().contains(LOGIN_LINE));
    let r = undo_for(spec_for(&original), &f.stores, &f.ini, CLOSED)
        .unwrap()
        .unwrap();
    assert!(r.restored_exactly);
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
}

#[test]
fn other_ways_of_writing_the_login_header_stay_out_of_the_backup() {
    for header in ["[cheevos]", "[ Cheevos ]", "[Cheevos] ; note"] {
        let original = digital_keyboard().replace("[Cheevos]", header);
        let f = applied(&original, Mode::FillMissing);
        for entry in fs::read_dir(&f.stores.backups).unwrap() {
            let kept = fs::read_to_string(entry.unwrap().path()).unwrap();
            assert!(!kept.to_lowercase().contains("cheevos"), "{header}");
            assert!(!kept.contains(LOGIN_LINE), "{header}");
        }
        undo_for(spec_for(&original), &f.stores, &f.ini, CLOSED)
            .unwrap()
            .unwrap();
        assert_eq!(fs::read_to_string(&f.ini).unwrap(), original, "{header}");
    }
}

#[test]
fn a_login_header_that_cannot_be_read_refuses_and_writes_nothing() {
    for bad in ["[Cheevos", "[Cheevos] junk"] {
        let original = digital_keyboard().replace("[Cheevos]", bad);
        let f = fx(&original);
        let spec = spec_for(&original);
        let changes = plan_for(spec, &original, 0, Mode::FillMissing).unwrap();
        assert!(apply_with_program_for(spec, &f.stores, &f.ini, None, &changes, CLOSED).is_err());
        assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
        assert!(
            !f.stores.backups.exists() || fs::read_dir(&f.stores.backups).unwrap().count() == 0
        );
    }
}

#[test]
fn nothing_is_written_while_duckstation_runs() {
    let original = digital_keyboard();
    let f = fx(&original);
    let spec = spec_for(&original);
    let changes = plan_for(spec, &original, 0, Mode::FillMissing).unwrap();
    let e = apply_with_program_for(spec, &f.stores, &f.ini, None, &changes, &|| {
        RunState::Running
    })
    .unwrap_err();
    assert_eq!(e, "DuckStation is running. Close it and try again.");
    let e = apply_with_program_for(spec, &f.stores, &f.ini, None, &changes, &|| {
        RunState::Unknown
    })
    .unwrap_err();
    assert!(e.contains("couldn't check whether DuckStation is running"));
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
}

#[test]
fn a_profile_or_a_games_own_controller_settings_are_found_and_named_plainly() {
    let dir = tempfile::tempdir().unwrap();
    let games = dir.path().join("gamesettings");
    fs::create_dir(&games).unwrap();
    fs::write(games.join("SLUS-00001.ini"), "[ControllerPorts]\nUseGameSettingsForController = true\n\n[Pad1]\nType = AnalogController\n").unwrap();
    fs::write(
        games.join("SLUS-00002.ini"),
        "[ControllerPorts]\nInputProfileName = Arcade\n",
    )
    .unwrap();
    fs::write(games.join("SLUS-00003.ini"), "[GPU]\nResolutionScale = 2\n").unwrap();
    fs::write(
        games.join("notes.txt"),
        "[ControllerPorts]\nUseGameSettingsForController = true\n",
    )
    .unwrap();
    let none = overrides(&digital_keyboard(), Some(&games));
    assert_eq!(none.profile, None);
    assert_eq!(none.games, 2);
    assert_eq!(none.names, vec!["SLUS-00001", "SLUS-00002"]);
    let global = format!(
        "{}\n[ControllerPorts]\nInputProfileName = Couch\n",
        digital_keyboard()
    );
    let both = overrides(&global, Some(&games));
    assert_eq!(both.profile.as_deref(), Some("Couch"));
    let note = both.note().unwrap();
    assert!(note.contains("\"Couch\"") && note.contains("2 games have their own"));
    assert!(!note.contains(LOGIN_LINE));
    assert_eq!(overrides(&digital_keyboard(), None), Overrides::default());
    assert!(Overrides::default().note().is_none());
}

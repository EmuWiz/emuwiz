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
fn an_analog_pad_keeps_its_sticks_and_a_missing_type_is_the_analog_default() {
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
    // No Type line: DuckStation uses its analog pad itself, so EmuWiz keeps
    // that (sticks and rumble included) and writes no Type line.
    let none = "[Main]\nSettingsVersion = 3\n";
    assert_eq!(spec_for(none).standard_type, "AnalogController");
    let c = plan_for(spec_for(none), none, 0, Mode::FillMissing).unwrap();
    assert!(c.iter().all(|c| c.key != "Type"));
    assert!(c.iter().any(|c| c.key == "LLeft"));
    // A port that was switched off is connected as the analog pad.
    let off = "[Pad1]\nType = None\n";
    let c = plan_for(spec_for(off), off, 0, Mode::FillMissing).unwrap();
    assert!(
        c.iter()
            .any(|c| c.key == "Type" && c.after == "AnalogController")
    );
}

#[test]
fn keyboard_bindings_without_a_type_line_are_a_keyboard_pad_not_an_off_pad() {
    use crate::apollo::pcsx2::controller::{PadVerdict, analyze_for};
    let fresh = "[Pad1]\nUp = Keyboard/UpArrow\nCross = Keyboard/K\n";
    let status = analyze_for(spec_for(fresh), Some(fresh)).unwrap();
    assert_eq!(status.pad_type.as_deref(), Some("AnalogController"));
    assert_ne!(status.verdict, PadVerdict::NotSetUp);
    // Nothing at all: still "not set up".
    let empty = analyze_for(spec_for(""), Some("")).unwrap();
    assert_eq!(empty.verdict, PadVerdict::NotSetUp);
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

#[test]
fn a_games_folder_that_cannot_be_read_is_said_not_counted_as_none() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let games = dir.path().join("gamesettings");
    fs::create_dir(&games).unwrap();
    // A file, not a folder: reading it as a folder fails with something other
    // than "not found".
    let not_a_folder = dir.path().join("gamesettings-file");
    fs::write(&not_a_folder, "x").unwrap();
    let found = overrides(&digital_keyboard(), Some(&not_a_folder));
    assert!(found.couldnt_check);
    assert!(found.any());
    assert!(found.note().unwrap().contains("couldn't check"));
    // No folder at all is simply "none".
    let missing = overrides(&digital_keyboard(), Some(&dir.path().join("nope")));
    assert!(!missing.couldnt_check && !missing.any());
    // A file that can't be opened is said too.
    let secret = games.join("SLUS-00009.ini");
    fs::write(
        &secret,
        "[ControllerPorts]\nUseGameSettingsForController = true\n",
    )
    .unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
    // Running with enough rights to read it anyway (root): nothing to prove.
    let readable_anyway = fs::read_to_string(&secret).is_ok();
    let found = overrides(&digital_keyboard(), Some(&games));
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();
    if readable_anyway {
        return;
    }
    assert!(found.couldnt_check);
}

#[test]
fn a_controller_on_every_button_is_set_up_with_keyboard_lines_kept_for_duckstation() {
    use crate::apollo::pcsx2::controller::{Mode, PadVerdict, analyze_for, plan_for};
    let text = "[Pad1]\nType = AnalogController\nCross = Keyboard/X\n";
    let plan = plan_for(&ANALOG, text, 0, Mode::BesideKeyboard).unwrap();
    assert!(!plan.is_empty());
    let mut after = String::from(text);
    for change in plan.iter() {
        after = after.replacen(
            "[Pad1]\n",
            &format!("[Pad1]\n{} = {}\n", change.key, change.after),
            1,
        );
    }
    let s = analyze_for(&ANALOG, Some(&after)).unwrap();
    assert_eq!(s.verdict, PadVerdict::Controller);
    assert!(s.keyboard_kept);
}

/// If the settings file changed after Apply, Undo is not byte-exact: it takes
/// back only the lines EmuWiz set that still hold what it wrote, and names
/// every line it left alone, so the player sees the conflict.
#[test]
fn undo_after_the_file_changed_takes_back_only_untouched_lines_and_names_the_rest() {
    let original = digital_keyboard();
    let f = applied(&original, Mode::FillMissing);
    let after = fs::read_to_string(&f.ini).unwrap();
    // The player (or DuckStation) re-binds one button EmuWiz had set.
    let edited: String = after
        .lines()
        .map(|l| {
            if l.starts_with("Square = ") {
                "Square = Keyboard/Q".to_string()
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    assert_ne!(edited, after);
    fs::write(&f.ini, &edited).unwrap();
    let r = undo_for(spec_for(&original), &f.stores, &f.ini, CLOSED)
        .unwrap()
        .unwrap();
    assert!(!r.restored_exactly);
    assert_eq!(r.left, vec!["Square".to_string()]);
    let now = fs::read_to_string(&f.ini).unwrap();
    assert!(now.contains("Square = Keyboard/Q"));
    assert!(!now.contains("SDL-0/"));
}

#[test]
fn beside_keyboard_adds_the_controller_next_to_the_keyboard_for_duckstation() {
    let original = digital_keyboard();
    let f = applied(&original, Mode::BesideKeyboard);
    let after = fs::read_to_string(&f.ini).unwrap();
    assert!(after.contains("Cross = Keyboard/K"));
    assert!(after.contains("Cross = SDL-0/A"));
    assert!(after.contains(LOGIN_LINE));
    use crate::apollo::pcsx2::controller::{PadVerdict, analyze_for};
    let s = analyze_for(spec_for(&original), Some(&after)).unwrap();
    assert_eq!(s.verdict, PadVerdict::Controller);
    assert!(s.keyboard_kept);
    let r = undo_for(spec_for(&original), &f.stores, &f.ini, CLOSED)
        .unwrap()
        .unwrap();
    assert!(r.restored_exactly);
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
}

/// DuckStation rewrites its settings file and may put the two lines of a
/// button in another order: Undo still takes back exactly our line.
#[test]
fn undo_after_duckstation_reordered_the_lines_takes_back_our_line_only() {
    let original = digital_keyboard();
    let f = applied(&original, Mode::BesideKeyboard);
    let after = fs::read_to_string(&f.ini).unwrap();
    let reordered = after.replacen(
        "Cross = Keyboard/K\nCross = SDL-0/A\n",
        "Cross = SDL-0/A\nCross = Keyboard/K\n",
        1,
    );
    assert_ne!(reordered, after);
    fs::write(&f.ini, &reordered).unwrap();
    let r = undo_for(spec_for(&original), &f.stores, &f.ini, CLOSED)
        .unwrap()
        .unwrap();
    assert!(!r.restored_exactly);
    assert!(r.left.is_empty());
    let now = fs::read_to_string(&f.ini).unwrap();
    assert!(now.contains("Cross = Keyboard/K"));
    assert!(!now.contains("Cross = SDL-0/A"));
    assert!(now.contains(LOGIN_LINE));
}

/// The player removed the keyboard line after Apply: Undo takes back our
/// line, and says the button is empty now rather than hiding it.
#[test]
fn undo_after_the_player_removed_the_keyboard_line_says_the_button_is_empty() {
    let original = digital_keyboard();
    let f = applied(&original, Mode::BesideKeyboard);
    let after = fs::read_to_string(&f.ini).unwrap();
    let removed = after.replacen("Cross = Keyboard/K\n", "", 1);
    assert_ne!(removed, after);
    fs::write(&f.ini, &removed).unwrap();
    let r = undo_for(spec_for(&original), &f.stores, &f.ini, CLOSED)
        .unwrap()
        .unwrap();
    assert!(!r.restored_exactly);
    let note = r.note.unwrap();
    assert!(note.contains("Cross"), "{note}");
    assert!(note.contains("empty"), "{note}");
    assert!(!fs::read_to_string(&f.ini).unwrap().contains("Cross ="));
}

/// The page's path from the "Ready, keyboard kept" state: Apply beside, tick
/// "remove my keyboard buttons", Apply, then Undo twice: the file is as at the
/// start, byte for byte.
#[test]
fn beside_then_remove_keyboard_then_two_undos_restore_the_original_file() {
    use crate::apollo::pcsx2::controller::{PadVerdict, analyze_for};
    let original = digital_keyboard();
    let f = applied(&original, Mode::BesideKeyboard);
    let beside = fs::read_to_string(&f.ini).unwrap();
    let spec = spec_for(&beside);
    let changes = plan_for(spec, &beside, 0, Mode::ReplaceKeyboard).unwrap();
    assert!(!changes.is_empty());
    apply_with_program_for(spec, &f.stores, &f.ini, None, &changes, CLOSED).unwrap();
    let only_controller = fs::read_to_string(&f.ini).unwrap();
    assert!(!only_controller.contains("Keyboard/K"));
    assert!(only_controller.contains("Cross = SDL-0/A"));
    let s = analyze_for(spec, Some(&only_controller)).unwrap();
    assert_eq!(s.verdict, PadVerdict::Controller);
    assert!(!s.keyboard_kept);
    let first = undo_for(spec, &f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(first.restored_exactly);
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), beside);
    let second = undo_for(spec, &f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(second.restored_exactly);
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
}

/// A streaming Apply on top of the beside Apply: two Undos give the original
/// file back, and a button changed after the streaming Preview is refused.
#[test]
fn streaming_on_top_then_two_undos_restore_the_original_and_a_changed_button_is_refused() {
    use crate::apollo::pcsx2::controller::plan_second_pad_for;
    let original = digital_keyboard();
    let f = applied(&original, Mode::BesideKeyboard);
    let beside = fs::read_to_string(&f.ini).unwrap();
    let spec = spec_for(&beside);
    let extra = plan_second_pad_for(spec, &beside, 1).unwrap();
    assert!(!extra.is_empty());
    assert!(extra.iter().all(|c| c.before.is_some()));
    // A button changed after the streaming Preview is refused, nothing written.
    let edited = beside.replacen("Cross = SDL-0/A\n", "Cross = SDL-0/B\n", 1);
    fs::write(&f.ini, &edited).unwrap();
    let err = apply_with_program_for(spec, &f.stores, &f.ini, None, &extra, CLOSED).unwrap_err();
    assert!(err.contains("changed since the preview"), "{err}");
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), edited);
    fs::write(&f.ini, &beside).unwrap();
    apply_with_program_for(spec, &f.stores, &f.ini, None, &extra, CLOSED).unwrap();
    assert!(fs::read_to_string(&f.ini).unwrap().contains("SDL-1/"));
    let first = undo_for(spec, &f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(first.restored_exactly);
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), beside);
    let second = undo_for(spec, &f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(second.restored_exactly);
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
}

/// Beside, then DuckStation reorders the two lines, then remove-keyboard,
/// then Undo twice: nothing is lost, the controller line is never dropped.
#[test]
fn reordered_lines_then_remove_keyboard_then_undos_keep_the_controller_line() {
    let original = digital_keyboard();
    let f = applied(&original, Mode::BesideKeyboard);
    let beside = fs::read_to_string(&f.ini).unwrap();
    let reordered = beside.replacen(
        "Cross = Keyboard/K\nCross = SDL-0/A\n",
        "Cross = SDL-0/A\nCross = Keyboard/K\n",
        1,
    );
    assert_ne!(reordered, beside);
    fs::write(&f.ini, &reordered).unwrap();
    let spec = spec_for(&reordered);
    let changes = plan_for(spec, &reordered, 0, Mode::ReplaceKeyboard).unwrap();
    apply_with_program_for(spec, &f.stores, &f.ini, None, &changes, CLOSED).unwrap();
    let only = fs::read_to_string(&f.ini).unwrap();
    assert!(only.contains("Cross = SDL-0/A"));
    assert!(!only.contains("Keyboard/K"));
    let first = undo_for(spec, &f.stores, &f.ini, CLOSED).unwrap().unwrap();
    assert!(first.restored_exactly);
    assert_eq!(fs::read_to_string(&f.ini).unwrap(), reordered);
    let second = undo_for(spec, &f.stores, &f.ini, CLOSED).unwrap().unwrap();
    // The file was reordered by "DuckStation" between the two Applies, so the
    // second Undo is line by line and keeps the reordered text's own lines.
    // Not the exact file any more, so it is not claimed to be: the line Apply
    // added is taken back where it now stands, and that is said.
    assert!(!second.restored_exactly);
    assert!(!second.restored.is_empty());
    let end = fs::read_to_string(&f.ini).unwrap();
    assert!(end.contains("Cross = Keyboard/K"));
    assert!(!end.contains("Cross = SDL-0/A"));
}

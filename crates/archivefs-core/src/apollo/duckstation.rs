//! DuckStation controller setup: the same Preview, Apply and Undo as PCSX2
//! (`pcsx2::controller`), with DuckStation's own names.
//!
//! What differs, from DuckStation's source:
//! * The pad is `[Pad1]` of `settings.ini`; `Type` is `DigitalController` or
//!   `AnalogController`. The digital pad has no sticks, no L3/R3 and no rumble.
//! * A binding such as `SDL-0/A` uses the Xbox-style button names for every
//!   pad. DuckStation's parser rejects the PlayStation names (`Cross`, `L1`).
//!   The number after `SDL-` is the SDL player index.
//! * The login (RetroAchievements) is in `[Cheevos]`. Backups never hold it.
//! * A controller profile (`InputProfileName`) or a game's own settings file
//!   with `UseGameSettingsForController = true` replaces `[Pad1]` for that
//!   game. [`overrides`] finds them so the page can say so.

use std::fs;
use std::path::Path;

pub mod graphics;
pub mod installation;

use super::pcsx2::controller::{PadKey, PadSpec, RunState};

const fn pk(
    key: &'static str,
    label: &'static str,
    binding: &'static str,
    essential: bool,
) -> PadKey {
    PadKey {
        key,
        label,
        binding,
        essential,
    }
}

/// `DigitalController`: the buttons only.
pub const DIGITAL_KEYS: &[PadKey] = &[
    pk("Up", "D-pad up", "DPadUp", true),
    pk("Right", "D-pad right", "DPadRight", true),
    pk("Down", "D-pad down", "DPadDown", true),
    pk("Left", "D-pad left", "DPadLeft", true),
    pk("Triangle", "Triangle", "Y", true),
    pk("Circle", "Circle", "B", true),
    pk("Cross", "Cross", "A", true),
    pk("Square", "Square", "X", true),
    pk("Select", "Select", "Back", true),
    pk("Start", "Start", "Start", true),
    pk("L1", "L1", "LeftShoulder", true),
    pk("R1", "R1", "RightShoulder", true),
    pk("L2", "L2", "+LeftTrigger", true),
    pk("R2", "R2", "+RightTrigger", true),
];

/// `AnalogController`: the buttons, the two sticks and rumble.
pub const ANALOG_KEYS: &[PadKey] = &[
    pk("Up", "D-pad up", "DPadUp", true),
    pk("Right", "D-pad right", "DPadRight", true),
    pk("Down", "D-pad down", "DPadDown", true),
    pk("Left", "D-pad left", "DPadLeft", true),
    pk("Triangle", "Triangle", "Y", true),
    pk("Circle", "Circle", "B", true),
    pk("Cross", "Cross", "A", true),
    pk("Square", "Square", "X", true),
    pk("Select", "Select", "Back", true),
    pk("Start", "Start", "Start", true),
    pk("L1", "L1", "LeftShoulder", true),
    pk("R1", "R1", "RightShoulder", true),
    pk("L2", "L2", "+LeftTrigger", true),
    pk("R2", "R2", "+RightTrigger", true),
    pk("L3", "Left stick press (L3)", "LeftStick", true),
    pk("R3", "Right stick press (R3)", "RightStick", true),
    pk("LUp", "Left stick up", "-LeftY", true),
    pk("LRight", "Left stick right", "+LeftX", true),
    pk("LDown", "Left stick down", "+LeftY", true),
    pk("LLeft", "Left stick left", "-LeftX", true),
    pk("RUp", "Right stick up", "-RightY", true),
    pk("RRight", "Right stick right", "+RightX", true),
    pk("RDown", "Right stick down", "+RightY", true),
    pk("RLeft", "Right stick left", "-RightX", true),
    pk("Analog", "Analog mode button", "Guide", false),
    pk("LargeMotor", "Rumble (strong motor)", "LargeMotor", false),
    pk("SmallMotor", "Rumble (light motor)", "SmallMotor", false),
];

/// DuckStation uses the analog pad for port 1 when `[Pad1]` has no `Type`
/// (`Settings::DEFAULT_CONTROLLER_1_TYPE` in `settings.h`), so a missing line
/// is the analog pad, not an off pad and not a digital one.
pub const DIGITAL: PadSpec = PadSpec {
    name: "DuckStation",
    pad: "Pad1",
    type_key: "Type",
    standard_type: "DigitalController",
    type_when_missing: Some("AnalogController"),
    keys: DIGITAL_KEYS,
    private_section: "Cheevos",
    journal_file: "duckstation-controller-journal.json",
    backup_prefix: "settings.ini.pad",
};

pub const ANALOG: PadSpec = PadSpec {
    standard_type: "AnalogController",
    keys: ANALOG_KEYS,
    ..DIGITAL
};

/// The table for the pad the player already has. Only a pad written as
/// `DigitalController` gets the buttons-only table; no `Type` line (DuckStation
/// then uses its analog pad), an off pad, an analog pad, or a type EmuWiz does
/// not map (which `plan` refuses) get the analog one, so nothing the player has
/// is silently taken away.
pub fn spec_for(global: &str) -> &'static PadSpec {
    let mut in_pad = false;
    for line in global.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix('[') {
            in_pad = rest
                .split_once(']')
                .is_some_and(|(n, _)| n.trim().eq_ignore_ascii_case("Pad1"));
        } else if in_pad
            && let Some((k, v)) = t.split_once('=')
            && k.trim() == "Type"
            && v.trim() == "DigitalController"
        {
            return &DIGITAL;
        }
    }
    &ANALOG
}

/// The shared "is DuckStation running" check (CHRONOS's `emulator_running_now`).
/// `Unknown` is never treated as closed. Call it off the window thread.
pub fn duckstation_run_state(program: Option<&Path>) -> RunState {
    crate::memory_card_inventory::restore_guard::emulator_running_now(
        "duckstation",
        program,
        &|_| false,
    )
    .into()
}

/// Why `[Pad1]` in `settings.ini` may not be what a game uses.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Overrides {
    /// A controller profile is chosen in `settings.ini` (its name).
    pub profile: Option<String>,
    /// How many game settings files carry their own controller setup or choose
    /// a profile.
    pub games: usize,
    /// Their file names without `.ini` (game serials), the first few, sorted.
    pub names: Vec<String>,
    /// The games' settings folder (or a file in it) exists but could not be
    /// read, so the count may be too low.
    pub couldnt_check: bool,
}

impl Overrides {
    pub fn any(&self) -> bool {
        self.profile.is_some() || self.games > 0 || self.couldnt_check
    }

    /// The plain-English line for the page, or `None`.
    pub fn note(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(p) = &self.profile {
            parts.push(format!(
                "a controller profile (\"{p}\") is chosen in DuckStation, and it replaces these settings"
            ));
        }
        if self.games == 1 {
            parts.push("1 game has its own controller settings".into());
        } else if self.games > 1 {
            parts.push(format!(
                "{} games have their own controller settings",
                self.games
            ));
        }
        let unchecked = if self.couldnt_check {
            " EmuWiz couldn't read every game's own settings, so there may be more."
        } else {
            ""
        };
        if parts.is_empty() {
            return self.couldnt_check.then(|| {
                "EmuWiz couldn't check whether any game has its own controller settings."
                    .to_string()
            });
        }
        Some(format!(
            "These are DuckStation's own settings for every game, but {}. For those, EmuWiz's change does not apply.{unchecked}",
            parts.join(" and ")
        ))
    }
}

const MAX_NAMES: usize = 20;

/// Looks for the settings that replace `[Pad1]`: the profile named in
/// `global` and the game files under `game_settings`. Reads only section
/// headers and the two key names; no value other than the profile name is
/// kept, and `[Cheevos]` is never looked at.
pub fn overrides(global: &str, game_settings: Option<&Path>) -> Overrides {
    let mut out = Overrides {
        profile: key_in(global, "ControllerPorts", "InputProfileName").filter(|v| !v.is_empty()),
        games: 0,
        names: Vec::new(),
        couldnt_check: false,
    };
    let Some(dir) = game_settings else {
        return out;
    };
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        // No folder yet: no game has its own settings.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return out,
        Err(_) => {
            out.couldnt_check = true;
            return out;
        }
    };
    for entry in entries.flatten().take(5000) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("ini") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > 1 << 20 {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            out.couldnt_check = true;
            continue;
        };
        let own = key_in(&text, "ControllerPorts", "UseGameSettingsForController")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let profile =
            key_in(&text, "ControllerPorts", "InputProfileName").is_some_and(|v| !v.is_empty());
        if own || profile {
            out.games += 1;
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                out.names.push(stem.to_string());
            }
        }
    }
    out.names.sort();
    out.names.truncate(MAX_NAMES);
    out
}

/// The value of `key` in `section`, nothing else is returned.
fn key_in(text: &str, section: &str, key: &str) -> Option<String> {
    let mut inside = false;
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix('[') {
            inside = rest
                .split_once(']')
                .is_some_and(|(n, _)| n.trim().eq_ignore_ascii_case(section));
        } else if inside
            && let Some((k, v)) = t.split_once('=')
            && k.trim() == key
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests;

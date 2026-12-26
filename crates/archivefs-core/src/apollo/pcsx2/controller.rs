//! PCSX2 controller setup: what pad 1 is set up for, which buttons are
//! mapped, and a known-good game-controller mapping with Preview, Apply and
//! Undo.
//!
//! The pad lives in the `[Pad1]` section of PCSX2's global `inis/PCSX2.ini`,
//! so a change here applies to every PS2 game on that installation. Apply
//! merges: by default it only adds buttons that have no binding at all.
//! Replacing keyboard bindings is a separate, explicit choice, and a button
//! already bound to a game controller is never touched. Deadzone, sensitivity,
//! rumble strength and every other key stay as the player set them.
//!
//! The binding names (`SDL-0/FaceSouth`, `SDL-0/+LeftTrigger`, ...) are the
//! ones PCSX2 itself writes when its own "Automatic Mapping" is used; they
//! were read from a PCSX2 profile it wrote and checked against the names in
//! the installed program.
//!
//! EmuWiz cannot press a button and does not open input devices, so it can
//! not tell which physical pad "controller number 0" is.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::patches::new_backup;
use super::{IniText, Pcsx2Stores, current_text, now, read_text, write_atomic};

/// What differs between emulators that keep a pad in an INI file: the rest of
/// this module (analysis, preview, Apply, journal, backup, Undo) is shared.
pub struct PadSpec {
    /// Plain-English name used in messages.
    pub name: &'static str,
    /// The section of pad 1.
    pub pad: &'static str,
    pub type_key: &'static str,
    /// The `Type` value of the standard pad EmuWiz maps.
    pub standard_type: &'static str,
    /// What the emulator uses itself when the pad has no `Type` line. `None`:
    /// no line means the pad is off (PCSX2). DuckStation uses its analog pad,
    /// so a missing line there must not be read as "off" or turned digital.
    pub type_when_missing: Option<&'static str>,
    pub keys: &'static [PadKey],
    /// A section that can hold the player's login: never copied into a backup,
    /// put back from the live file by Undo.
    pub private_section: &'static str,
    /// The journal's file name, next to the emulator's other EmuWiz records.
    pub journal_file: &'static str,
    pub backup_prefix: &'static str,
}

/// PCSX2: pad 1 in `[Pad1]` of `PCSX2.ini`; the RetroAchievements login is in
/// `[Achievements]`.
pub const PCSX2: PadSpec = PadSpec {
    name: "PCSX2",
    pad: "Pad1",
    type_key: "Type",
    standard_type: "DualShock2",
    type_when_missing: None,
    keys: PAD_KEYS,
    private_section: "Achievements",
    journal_file: "pcsx2-controller-journal.json",
    backup_prefix: "PCSX2.ini.pad",
};

const JOURNAL_VERSION: u32 = 1;
const MAX_JOURNAL_ENTRIES: usize = 32;

/// One mappable PS2 pad input: its key in `[Pad1]`, the plain-English name
/// and the binding PCSX2's own automatic mapping gives it.
pub struct PadKey {
    pub key: &'static str,
    pub label: &'static str,
    /// After `SDL-<n>/`.
    pub binding: &'static str,
    /// The 24 buttons and sticks a game needs; the rest are conveniences.
    pub essential: bool,
}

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

pub const PAD_KEYS: &[PadKey] = &[
    pk("Up", "D-pad up", "DPadUp", true),
    pk("Right", "D-pad right", "DPadRight", true),
    pk("Down", "D-pad down", "DPadDown", true),
    pk("Left", "D-pad left", "DPadLeft", true),
    pk("Triangle", "Triangle", "FaceNorth", true),
    pk("Circle", "Circle", "FaceEast", true),
    pk("Cross", "Cross", "FaceSouth", true),
    pk("Square", "Square", "FaceWest", true),
    pk("Select", "Select", "Back", true),
    pk("Start", "Start", "Start", true),
    pk("L1", "L1", "LeftShoulder", true),
    pk("L2", "L2", "+LeftTrigger", true),
    pk("R1", "R1", "RightShoulder", true),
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

// ---------------------------------------------------------- run state

/// The shared "is the emulator running" answer: `Stopped`, `Running` or
/// `Unknown` (never treated as stopped). CHRONOS owns the per-emulator call.
pub use crate::emulator_update::QuiescenceEvidence as RunState;

/// The shared "is PCSX2 running" check (CHRONOS's `emulator_running_now`).
/// `Unknown` is never treated as closed. Call it off the window thread (the
/// shared check refuses there, as `Unknown`) and again right before writing;
/// `apply` and `undo` already ask at the start and just before the write.
/// `program` is the chosen copy's program path when it is a plain program
/// (not a Flatpak launcher).
pub fn pcsx2_run_state(program: Option<&Path>) -> RunState {
    crate::memory_card_inventory::restore_guard::emulator_running_now("pcsx2", program, &|_| false)
        .into()
}

fn require_closed(spec: &PadSpec, state: RunState) -> Result<(), String> {
    let name = spec.name;
    match state {
        RunState::Stopped => Ok(()),
        RunState::Running => Err(format!("{name} is running. Close it and try again.")),
        RunState::Unknown => Err(format!(
            "EmuWiz couldn't check whether {name} is running, so it won't change its settings. \
             Make sure {name} is closed, then try again."
        )),
    }
}

// ------------------------------------------------------------ analysis

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingKind {
    Keyboard,
    Controller,
    Other,
}

pub fn kind_of(binding: &str) -> BindingKind {
    // A combination (`Keyboard/Shift & SDL-0/FaceSouth`) that includes a
    // controller input is the player's own controller setup.
    let kinds: Vec<BindingKind> = binding
        .split('&')
        .map(|part| {
            let part = part.trim();
            if part.starts_with("Keyboard/")
                || part.starts_with("Pointer-")
                || part.starts_with("Mouse")
            {
                BindingKind::Keyboard
            } else if part.starts_with("SDL-")
                || part.starts_with("XInput-")
                || part.starts_with("DInput-")
            {
                BindingKind::Controller
            } else {
                BindingKind::Other
            }
        })
        .collect();
    if kinds.contains(&BindingKind::Controller) {
        BindingKind::Controller
    } else if kinds.contains(&BindingKind::Keyboard) {
        BindingKind::Keyboard
    } else {
        BindingKind::Other
    }
}

/// The controller number in `SDL-3/FaceSouth`.
fn device_of(binding: &str) -> Option<u32> {
    let first = binding.split('&').next()?.trim();
    let rest = first
        .strip_prefix("SDL-")
        .or_else(|| first.strip_prefix("XInput-"))
        .or_else(|| first.strip_prefix("DInput-"))?;
    rest.split('/').next()?.parse().ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PadRow {
    pub key: &'static str,
    pub label: &'static str,
    pub essential: bool,
    pub bindings: Vec<String>,
}

/// The one-line answer, ordered from "nothing to do" to "needs a choice".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadVerdict {
    /// Pad 1 is off, or PCSX2 has no settings file yet.
    NotSetUp,
    /// Every essential button has a game-controller binding. Keyboard lines
    /// may remain beside them ([`PadStatus::keyboard_kept`]).
    Controller,
    /// Every essential button is bound, all of them to the keyboard.
    Keyboard,
    /// Some buttons are bound and some are not, or kinds are mixed.
    Partial,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PadStatus {
    /// `None` when the file or section is absent.
    pub pad_type: Option<String>,
    pub rows: Vec<PadRow>,
    pub verdict: PadVerdict,
    /// Controller numbers the current bindings use (usually one).
    pub devices: Vec<u32>,
    /// The verdict is `Controller` and keyboard lines are still there too.
    pub keyboard_kept: bool,
    /// Player 1 is set to a pad type EmuWiz does not map (guitar, mouse...).
    pub other_pad_type: bool,
}

impl PadStatus {
    pub fn mapped_essential(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| r.essential && !r.bindings.is_empty())
            .count()
    }
    pub fn total_essential(&self) -> usize {
        self.rows.iter().filter(|r| r.essential).count()
    }
    pub fn missing(&self) -> Vec<&'static str> {
        self.rows
            .iter()
            .filter(|r| r.essential && r.bindings.is_empty())
            .map(|r| r.label)
            .collect()
    }
}

/// The pad's type as the emulator will see it: the `Type` line, or the
/// emulator's own default when there is none.
fn effective_type(spec: &PadSpec, ini: &IniText) -> Result<Option<String>, String> {
    let written = ini.get(spec.pad, spec.type_key)?.filter(|t| !t.is_empty());
    Ok(written.or_else(|| spec.type_when_missing.map(str::to_string)))
}

/// Reads pad 1 from the text of `PCSX2.ini`.
pub fn analyze(global: Option<&str>) -> Result<PadStatus, String> {
    analyze_for(&PCSX2, global)
}

/// [`analyze`] for any emulator described by `spec`.
pub fn analyze_for(spec: &PadSpec, global: Option<&str>) -> Result<PadStatus, String> {
    let pad = spec.pad;
    let ini = IniText::parse(global.unwrap_or_default());
    let pad_type = effective_type(spec, &ini)?;
    let mut rows = Vec::new();
    let mut devices: Vec<u32> = Vec::new();
    for k in spec.keys {
        let bindings: Vec<String> = ini
            .values(pad, k.key)?
            .into_iter()
            .filter(|v| !v.is_empty())
            .collect();
        for b in &bindings {
            if let Some(d) = device_of(b)
                && !devices.contains(&d)
            {
                devices.push(d);
            }
        }
        rows.push(PadRow {
            key: k.key,
            label: k.label,
            essential: k.essential,
            bindings,
        });
    }
    devices.sort_unstable();
    let off = pad_type
        .as_deref()
        .is_none_or(|t| t.eq_ignore_ascii_case("None"));
    let essential: Vec<&PadRow> = rows.iter().filter(|r| r.essential).collect();
    let all_bound = essential.iter().all(|r| !r.bindings.is_empty());
    let kinds: Vec<BindingKind> = essential
        .iter()
        .flat_map(|r| r.bindings.iter().map(|b| kind_of(b)))
        .collect();
    let every_button_has_a_controller = essential.iter().all(|r| {
        r.bindings
            .iter()
            .any(|b| kind_of(b) == BindingKind::Controller)
    });
    // A guitar, a mouse or another pad type with leftover bindings is never
    // "ready": EmuWiz maps only the standard pad.
    let other_type = !off && pad_type.as_deref().is_some_and(|t| t != spec.standard_type);
    let verdict = if off || kinds.is_empty() {
        PadVerdict::NotSetUp
    } else if other_type {
        PadVerdict::Partial
    } else if all_bound && every_button_has_a_controller {
        PadVerdict::Controller
    } else if all_bound && kinds.iter().all(|k| *k == BindingKind::Keyboard) {
        PadVerdict::Keyboard
    } else {
        PadVerdict::Partial
    };
    let keyboard_kept = verdict == PadVerdict::Controller && kinds.contains(&BindingKind::Keyboard);
    Ok(PadStatus {
        pad_type,
        rows,
        verdict,
        devices,
        keyboard_kept,
        other_pad_type: other_type,
    })
}

// ---------------------------------------------------------------- plan

/// What the mapping may touch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Add only buttons with no binding at all.
    FillMissing,
    /// Also replace buttons bound only to the keyboard. A button bound to a
    /// controller is never replaced.
    ReplaceKeyboard,
    /// Add buttons with no binding, and add the controller as a second
    /// binding beside a keyboard-only button: both keep working and nothing is
    /// removed. Both emulators accept several bindings for one button.
    BesideKeyboard,
}

/// How a change is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ChangeKind {
    /// The key gets this one value (a new key, or a replaced keyboard button).
    #[default]
    Set,
    /// One more line for a key that already has bindings. Nothing existing is
    /// changed; Undo removes exactly this line.
    AddLine,
    /// One of several lines of a key is taken away (a keyboard line when the
    /// player chose "remove my keyboard buttons"); `after` is the removed
    /// value. Undo puts exactly this line back.
    RemoveLine,
}

/// One line the mapping would write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    #[serde(default)]
    pub kind: ChangeKind,
    pub key: String,
    pub label: String,
    /// What the key holds now (`None` = no line).
    pub before: Option<String>,
    pub after: String,
}

/// The known-good game-controller mapping for controller number `device`,
/// merged into what `global` already has.
pub fn plan(global: &str, device: u32, mode: Mode) -> Result<Vec<Change>, String> {
    plan_for(&PCSX2, global, device, mode)
}

/// [`plan`] for any emulator described by `spec`.
pub fn plan_for(
    spec: &PadSpec,
    global: &str,
    device: u32,
    mode: Mode,
) -> Result<Vec<Change>, String> {
    let (pad, type_key, standard) = (spec.pad, spec.type_key, spec.standard_type);
    let ini = IniText::parse(global);
    let users = other_pads_using(spec, &ini, device);
    if !users.is_empty() {
        return Err(format!(
            "Controller number {device} is already used for {}. Using it for player 1 as well would let that one controller move both players. Choose another number.",
            users.join(" and ")
        ));
    }
    let mut out = Vec::new();
    match ini.get(pad, type_key)?.as_deref() {
        // No line, and the emulator's own default is the standard pad: nothing
        // to write.
        None | Some("") if spec.type_when_missing == Some(standard) => {}
        None | Some("") | Some("None") => out.push(Change {
            kind: ChangeKind::Set,
            key: type_key.into(),
            label: "Pad 1 type".into(),
            before: ini.get(pad, type_key)?,
            after: standard.into(),
        }),
        Some(t) if t == standard => {}
        // A guitar, a mouse or another pad type has its own buttons.
        Some(other) => {
            return Err(format!(
                "Player 1 is set to \"{other}\", not the standard controller, and EmuWiz only maps the standard one. Nothing is offered."
            ));
        }
    }
    for k in spec.keys {
        let values = ini.values(pad, k.key)?;
        let current: Vec<&String> = values.iter().filter(|v| !v.is_empty()).collect();
        let after = format!("SDL-{device}/{}", k.binding);
        // What Preview saw, so Apply can refuse a button changed meanwhile.
        let seen = Some(values.join("\n"));
        let keyboard: Vec<&&String> = current
            .iter()
            .filter(|v| kind_of(v) == BindingKind::Keyboard)
            .collect();
        let has_controller = current
            .iter()
            .any(|v| kind_of(v) == BindingKind::Controller);
        if mode == Mode::BesideKeyboard && !current.is_empty() && keyboard.len() == current.len() {
            out.push(Change {
                kind: ChangeKind::AddLine,
                key: k.key.into(),
                label: k.label.into(),
                before: seen,
                after,
            });
            continue;
        }
        if mode == Mode::ReplaceKeyboard && current.len() >= 2 && !keyboard.is_empty() {
            // Several lines: the keyboard ones go; a controller line stays, or
            // is added first when there is none.
            if !has_controller {
                if keyboard.len() != current.len() {
                    continue;
                }
                out.push(Change {
                    kind: ChangeKind::AddLine,
                    key: k.key.into(),
                    label: k.label.into(),
                    before: seen.clone(),
                    after,
                });
            }
            for v in keyboard {
                out.push(Change {
                    kind: ChangeKind::RemoveLine,
                    key: k.key.into(),
                    label: k.label.into(),
                    before: seen.clone(),
                    after: (*v).clone(),
                });
            }
            continue;
        }
        let replace = match current.as_slice() {
            [] => true,
            [one] => mode == Mode::ReplaceKeyboard && kind_of(one) == BindingKind::Keyboard,
            _ => false,
        };
        if replace && values.len() <= 1 {
            out.push(Change {
                kind: ChangeKind::Set,
                key: k.key.into(),
                label: k.label.into(),
                before: values.first().cloned(),
                after,
            });
        }
    }
    Ok(out)
}

/// Buttons with more than one binding, all of them keyboard: "Replace keyboard
/// buttons" leaves them alone, and the panel says so.
pub fn skipped_multi_keyboard(global: &str) -> Vec<&'static str> {
    skipped_multi_keyboard_for(&PCSX2, global)
}

/// [`skipped_multi_keyboard`] for any emulator described by `spec`.
pub fn skipped_multi_keyboard_for(spec: &PadSpec, global: &str) -> Vec<&'static str> {
    let pad = spec.pad;
    let ini = IniText::parse(global);
    spec.keys
        .iter()
        .filter(|k| {
            let values: Vec<String> = ini
                .values(pad, k.key)
                .unwrap_or_default()
                .into_iter()
                .filter(|v| !v.is_empty())
                .collect();
            values.len() > 1 && values.iter().all(|v| kind_of(v) == BindingKind::Keyboard)
        })
        .map(|k| k.label)
        .collect()
}

/// Plain-English preview lines.
pub fn preview_lines(changes: &[Change]) -> Vec<String> {
    changes
        .iter()
        .map(|c| match &c.before {
            _ if c.kind == ChangeKind::AddLine => {
                format!("{}: also {}", c.label, c.after)
            }
            _ if c.kind == ChangeKind::RemoveLine => {
                format!("{}: remove {}", c.label, c.after)
            }
            None => format!("{}: add {}", c.label, c.after),
            Some(b) if b.is_empty() => format!("{}: add {}", c.label, c.after),
            Some(b) => format!("{}: {} becomes {}", c.label, b, c.after),
        })
        .collect()
}

// ----------------------------------------------------- second controller

/// `SDL-3/FaceSouth` -> (3, "FaceSouth").
fn split_sdl(binding: &str) -> Option<(u32, &str)> {
    if binding.contains('&') {
        return None;
    }
    let rest = binding.trim().strip_prefix("SDL-")?;
    let (n, tail) = rest.split_once('/')?;
    Some((n.parse().ok()?, tail))
}

/// Pads 2 to 8 that already use controller number `device`.
fn other_pads_using(spec: &PadSpec, ini: &IniText, device: u32) -> Vec<String> {
    let prefix = format!("SDL-{device}/");
    let mut hit = Vec::new();
    for n in 2..=8 {
        let section = format!("Pad{n}");
        let uses = spec.keys.iter().any(|k| {
            ini.values(&section, k.key)
                .unwrap_or_default()
                .iter()
                .any(|v| v.trim_start().starts_with(&prefix))
        });
        if uses {
            hit.push(format!("player {n}"));
        }
    }
    hit
}

/// A sensible number for the second controller: the lowest number the pad is
/// not already bound to.
pub fn suggest_second_device(status: &PadStatus) -> u32 {
    (0..8).find(|d| !status.devices.contains(d)).unwrap_or(1)
}

/// "Also work while streaming": the same layout as pad 1 already has, added
/// as extra lines for controller number `device`. Nothing that is there is
/// changed. `Err` is the plain-English reason there is nothing to offer.
pub fn plan_second_pad(global: &str, device: u32) -> Result<Vec<Change>, String> {
    plan_second_pad_for(&PCSX2, global, device)
}

/// [`plan_second_pad`] for any emulator described by `spec`.
pub fn plan_second_pad_for(
    spec: &PadSpec,
    global: &str,
    device: u32,
) -> Result<Vec<Change>, String> {
    let (pad, standard) = (spec.pad, spec.standard_type);
    let ini = IniText::parse(global);
    if effective_type(spec, &ini)?.as_deref() != Some(standard) {
        return Err("Player 1 isn't set up for a game controller yet. Set that up first, then add the streaming pad.".into());
    }
    let users = other_pads_using(spec, &ini, device);
    if !users.is_empty() {
        return Err(format!(
            "Controller number {device} is already used for {}. Adding it to player 1 would let that one controller move both players, so EmuWiz doesn't offer it.",
            users.join(" and ")
        ));
    }
    let mut out = Vec::new();
    let mut found_controller = false;
    for k in spec.keys {
        let values = ini.values(pad, k.key)?;
        let prefix = format!("SDL-{device}/");
        let Some((_, tail)) = values.iter().find_map(|v| split_sdl(v)) else {
            continue;
        };
        found_controller = true;
        if values.iter().any(|v| v.trim_start().starts_with(&prefix)) {
            continue;
        }
        out.push(Change {
            kind: ChangeKind::AddLine,
            key: k.key.into(),
            label: k.label.into(),
            before: Some(values.join("\n")),
            after: format!("{prefix}{tail}"),
        });
    }
    if !found_controller {
        return Err(
            "Player 1 isn't mapped to a game controller yet, so there is no layout to copy.".into(),
        );
    }
    Ok(out)
}

/// A game controller the system lists, by name only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedPad {
    pub name: String,
    /// A software pad such as Sunshine's "(virtual)" one, not hardware.
    pub virtual_pad: bool,
}

/// Pads in the text of `/proc/bus/input/devices`: entries with a joystick
/// handler. Names only: this does not say which number PCSX2 will give them.
pub fn listed_pads_from(text: &str) -> Vec<ListedPad> {
    text.split("\n\n")
        .filter(|block| {
            block
                .lines()
                .any(|l| l.starts_with("H:") && l.split_whitespace().any(|w| w.starts_with("js")))
        })
        .filter_map(|block| {
            let name = block
                .lines()
                .find_map(|l| l.strip_prefix("N: Name="))?
                .trim()
                .trim_matches('"')
                .to_string();
            let lower = name.to_ascii_lowercase();
            Some(ListedPad {
                virtual_pad: lower.contains("virtual") || lower.contains("sunshine"),
                name,
            })
        })
        .collect()
}

/// The pads listed right now. Reads one text file; opens no input device.
pub fn listed_pads() -> Vec<ListedPad> {
    fs::read_to_string("/proc/bus/input/devices")
        .map(|t| listed_pads_from(&t))
        .unwrap_or_default()
}

pub type Version = (u32, u32, u32);

/// `v2.8.2` / `pcsx2-v2.8.2-linux.AppImage` -> (2, 8, 2): the first run of
/// digits with at least one dot.
pub fn parse_version(text: &str) -> Option<Version> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            let parts: Vec<Option<u32>> = text[start..i]
                .trim_end_matches('.')
                .split('.')
                .map(|p| p.parse().ok())
                .collect();
            if parts.len() >= 2 {
                return Some((
                    parts[0]?,
                    parts[1]?,
                    parts.get(2).copied().flatten().unwrap_or(0),
                ));
            }
        }
        i += 1;
    }
    None
}

/// The PCSX2 version its own log last recorded ("PCSX2 v2.8.2"), if any.
/// A log can be older than the program now installed.
pub fn logged_version(config_dir: &Path) -> Option<Version> {
    let text = read_text(&config_dir.join("logs/emulog.txt")).ok()?;
    let line = text.lines().take(40).find(|l| l.contains("PCSX2 v"))?;
    parse_version(line.split("PCSX2 v").nth(1)?)
}

/// The version in a Flatpak's own metadata, under any of `flatpak_roots`.
pub fn flatpak_version(flatpak_roots: &[PathBuf]) -> Option<Version> {
    flatpak_roots.iter().find_map(|root| {
        let xml = read_text(&root.join(
            "app/net.pcsx2.PCSX2/current/active/files/share/metainfo/net.pcsx2.PCSX2.metainfo.xml",
        ))
        .ok()?;
        let release = xml.split("<release ").nth(1)?;
        parse_version(release.split("version=\"").nth(1)?)
    })
}

/// The version of the installation Play starts: Flatpak metadata, else the
/// program's file name, else (an older, weaker source) the log in its own
/// settings folder.
pub fn installation_version(
    installation: &super::installation::PlayInstallation,
    flatpak_roots: &[PathBuf],
) -> Option<Version> {
    use crate::launch::installation::LaunchInstallation;
    match &installation.installation {
        LaunchInstallation::Flatpak { .. } => flatpak_version(flatpak_roots),
        _ => installation
            .executable
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(parse_version),
    }
    .or_else(|| logged_version(&installation.config_dir))
}

/// "Also work while streaming" needs PCSX2 2.0 or newer: one line why not.
pub fn second_pad_availability(version: Option<Version>) -> Result<(), String> {
    match version {
        None => Err("EmuWiz can't tell which PCSX2 version this is, and \"Also work while streaming\" needs PCSX2 2.0 or newer.".into()),
        Some((major, minor, patch)) if major < 2 => Err(format!(
            "\"Also work while streaming\" needs PCSX2 2.0 or newer; this is {major}.{minor}.{patch}."
        )),
        Some(_) => Ok(()),
    }
}

// -------------------------------------------------------------- journal

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    ini_path: PathBuf,
    backup: PathBuf,
    /// SHA-256 of the backup, so a changed backup is never restored unchecked.
    #[serde(default)]
    backup_sha256: String,
    /// SHA-256 of the whole file before Apply, so Undo can check that the
    /// backup plus the file's current `[Achievements]` section is exactly it.
    #[serde(default)]
    original_sha256: String,
    /// The line where `[Achievements]` stood in the original: the backup does
    /// not hold that section (it can hold the player's RetroAchievements
    /// login), Undo puts the current one back there.
    #[serde(default)]
    achievements_at: Option<usize>,
    /// The program of the PCSX2 copy this file belongs to, for the running
    /// check when Undo is asked for after another copy was chosen.
    #[serde(default)]
    program: Option<PathBuf>,
    changes: Vec<Change>,
    section_created: bool,
    /// SHA-256 of the file exactly as Apply left it. The file itself is never
    /// stored here: it can hold the player's RetroAchievements login.
    written_sha256: String,
    at_unix: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Journal {
    version: u32,
    entries: Vec<Record>,
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn split_achievements(
    spec: &PadSpec,
    text: &str,
) -> Result<(String, Option<(usize, String)>), String> {
    crate::apollo::private_section::split_private(spec.name, spec.private_section, text)
}

fn join_achievements(kept: &str, at: usize, piece: &str) -> String {
    crate::apollo::private_section::join_private(kept, at, piece)
}

fn journal_path(spec: &PadSpec, stores: &Pcsx2Stores) -> PathBuf {
    stores.journal.with_file_name(spec.journal_file)
}

fn load_journal(spec: &PadSpec, path: &Path) -> Result<Journal, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            let j: Journal = serde_json::from_str(&read_text(path)?)
                .map_err(|e| format!("{} controller journal: {e}", spec.name))?;
            if j.version != JOURNAL_VERSION {
                return Err(format!(
                    "{} controller journal is from a different EmuWiz version",
                    spec.name
                ));
            }
            Ok(j)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Journal {
            version: JOURNAL_VERSION,
            entries: Vec::new(),
        }),
        Err(e) => Err(format!(
            "EmuWiz couldn't read its record of earlier changes, so it changed nothing ({e})."
        )),
    }
}

fn save_journal(path: &Path, j: &Journal) -> Result<(), String> {
    write_atomic(
        path,
        &serde_json::to_string_pretty(j).map_err(|e| e.to_string())?,
    )
}

/// Settings files EmuWiz has changed and not yet undone, newest first. After
/// the player picks another PCSX2 in Emulator Setup, the earlier copy's change
/// is still listed here so Undo can reach it.
pub fn undoable_files(stores: &Pcsx2Stores) -> Vec<Undoable> {
    undoable_files_for(&PCSX2, stores)
}

/// [`undoable_files`] for any emulator described by `spec`.
pub fn undoable_files_for(spec: &PadSpec, stores: &Pcsx2Stores) -> Vec<Undoable> {
    let Ok(j) = load_journal(spec, &journal_path(spec, stores)) else {
        return Vec::new();
    };
    let mut out: Vec<Undoable> = Vec::new();
    for e in j.entries.iter().rev() {
        if !out.iter().any(|u| u.ini == e.ini_path) {
            out.push(Undoable {
                ini: e.ini_path.clone(),
                program: e.program.clone(),
            });
        }
    }
    out
}

/// A settings file with a change that can still be undone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undoable {
    pub ini: PathBuf,
    /// The program of the PCSX2 copy it belongs to, if it was recorded.
    pub program: Option<PathBuf>,
}

pub fn can_undo(stores: &Pcsx2Stores, ini_path: &Path) -> bool {
    can_undo_for(&PCSX2, stores, ini_path)
}

/// [`can_undo`] for any emulator described by `spec`.
pub fn can_undo_for(spec: &PadSpec, stores: &Pcsx2Stores, ini_path: &Path) -> bool {
    load_journal(spec, &journal_path(spec, stores))
        .map(|j| j.entries.iter().any(|e| e.ini_path == ini_path))
        .unwrap_or(false)
}

// ---------------------------------------------------------------- apply

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyReport {
    pub written: usize,
    pub backup: PathBuf,
}

/// Writes `changes` into `ini_path` (PCSX2's global `PCSX2.ini`). Refuses
/// unless PCSX2 is closed, asked again just before the write; refuses if any
/// key no longer holds what the Preview showed. Backs the file up first and
/// journals every key.
pub fn apply(
    stores: &Pcsx2Stores,
    ini_path: &Path,
    changes: &[Change],
    run_state: &dyn Fn() -> RunState,
) -> Result<ApplyReport, String> {
    apply_with_program(stores, ini_path, None, changes, run_state)
}

pub fn apply_with_program(
    stores: &Pcsx2Stores,
    ini_path: &Path,
    program: Option<&Path>,
    changes: &[Change],
    run_state: &dyn Fn() -> RunState,
) -> Result<ApplyReport, String> {
    apply_with_program_for(&PCSX2, stores, ini_path, program, changes, run_state)
}

/// [`apply`], recording the program of the PCSX2 copy so a later Undo can run
/// the right running check even after another copy was chosen.
/// [`apply_with_program`] for any emulator described by `spec`.
pub fn apply_with_program_for(
    spec: &PadSpec,
    stores: &Pcsx2Stores,
    ini_path: &Path,
    program: Option<&Path>,
    changes: &[Change],
    run_state: &dyn Fn() -> RunState,
) -> Result<ApplyReport, String> {
    let (pad, type_key, name) = (spec.pad, spec.type_key, spec.name);
    require_closed(spec, run_state())?;
    if changes.is_empty() {
        return Err("There is nothing to change.".into());
    }
    let original = current_text(ini_path)?.ok_or_else(|| {
        format!("{name} has no settings file yet. Start {name} once, then try again.")
    })?;
    let mut ini = IniText::parse(&original);
    let section_existed = !ini.values(pad, type_key)?.is_empty()
        || spec
            .keys
            .iter()
            .any(|k| ini.values(pad, k.key).is_ok_and(|v| !v.is_empty()));
    // What Preview saw must still be what is there, for every key that gains
    // or loses a line, checked once per key against the file as it is now,
    // before anything is changed.
    for c in changes {
        if matches!(c.kind, ChangeKind::AddLine | ChangeKind::RemoveLine)
            && let Some(seen) = &c.before
            && *seen != ini.values(pad, &c.key)?.join("\n")
        {
            return Err(format!(
                "{} changed since the preview. Preview again.",
                c.label
            ));
        }
    }
    for c in changes {
        if !spec.keys.iter().any(|k| k.key == c.key) && c.key != type_key {
            return Err(format!("{} is not a pad setting EmuWiz writes", c.key));
        }
        let now_values = ini.values(pad, &c.key)?;
        match c.kind {
            ChangeKind::Set => {
                if now_values.len() > 1 || now_values.first() != c.before.as_ref() {
                    return Err(format!(
                        "{} changed since the preview. Preview again.",
                        c.label
                    ));
                }
                if let Some((device, _)) = split_sdl(&c.after)
                    && !other_pads_using(spec, &ini, device).is_empty()
                {
                    return Err(format!(
                        "Controller number {device} is now used for another player. Preview again."
                    ));
                }
                ini.set(pad, &c.key, &c.after)?;
            }
            ChangeKind::RemoveLine => {
                if !now_values.iter().any(|v| v == &c.after) {
                    return Err(format!(
                        "{} changed since the preview. Preview again.",
                        c.label
                    ));
                }
                ini.pop_value(pad, &c.key, &c.after)?;
            }
            ChangeKind::AddLine => {
                // The buttons Preview saw must still be what is there; an
                // identical line is never added twice.
                let changed = c
                    .before
                    .as_ref()
                    .is_some_and(|seen| *seen != now_values.join("\n"));
                if changed || now_values.is_empty() || now_values.iter().any(|v| v == &c.after) {
                    return Err(format!(
                        "{} changed since the preview. Preview again.",
                        c.label
                    ));
                }
                if let Some((device, _)) = split_sdl(&c.after)
                    && !other_pads_using(spec, &ini, device).is_empty()
                {
                    return Err(format!(
                        "Controller number {device} is now used for another player. Preview again."
                    ));
                }
                ini.push_value(pad, &c.key, &c.after)?;
            }
        }
    }
    for c in changes.iter().filter(|c| c.kind == ChangeKind::RemoveLine) {
        let left = ini.values(pad, &c.key)?;
        if !left.iter().any(|v| kind_of(v) == BindingKind::Controller) {
            return Err(format!(
                "{} would be left without a controller binding, so nothing was changed. Preview again.",
                c.label
            ));
        }
    }
    let text = ini.text();
    // The journal is read before any backup is made, so a damaged journal
    // leaves nothing behind.
    let jpath = journal_path(spec, stores);
    let mut journal = load_journal(spec, &jpath)?;
    let (kept, achievements) = split_achievements(spec, &original)?;
    private_dir(&stores.backups)?;
    let backup = new_backup(&stores.backups, spec.backup_prefix, &kept)?;
    let journal_before = journal.entries.clone();
    // Every Apply keeps its own record and backup until it has been undone:
    // Undo takes them back newest first. Backups are whole settings files, so
    // they live in a private folder (see `private_dir`).
    journal.entries.push(Record {
        ini_path: ini_path.to_path_buf(),
        backup: backup.clone(),
        backup_sha256: sha256_hex(&kept),
        original_sha256: sha256_hex(&original),
        achievements_at: achievements.as_ref().map(|(i, _)| *i),
        program: program.map(Path::to_path_buf),
        changes: changes.to_vec(),
        section_created: !section_existed,
        written_sha256: sha256_hex(&text),
        at_unix: now(),
    });
    let excess = journal.entries.len().saturating_sub(MAX_JOURNAL_ENTRIES);
    // Their backups go only after the write has succeeded.
    let dropped: Vec<PathBuf> = journal.entries.drain(..excess).map(|e| e.backup).collect();
    if let Err(e) = save_journal(&jpath, &journal) {
        let _ = fs::remove_file(&backup);
        return Err(e);
    }
    // Ask again just before the write, then read the file again: PCSX2 may
    // have started and saved in between.
    let recheck = require_closed(spec, run_state()).and_then(|()| {
        if current_text(ini_path)?.as_deref() == Some(original.as_str()) {
            Ok(())
        } else {
            Err(format!(
                "{name}'s settings changed while EmuWiz was preparing. Preview again."
            ))
        }
    });
    if let Err(e) = recheck {
        let _ = restore_journal(spec, &jpath, journal_before);
        let _ = fs::remove_file(&backup);
        return Err(e);
    }
    if let Err(e) = write_atomic(ini_path, &text) {
        let _ = restore_journal(spec, &jpath, journal_before);
        let _ = fs::remove_file(&backup);
        return Err(format!(
            "EmuWiz couldn't write {name}'s settings file, so nothing was changed ({e})."
        ));
    }
    for old in dropped {
        if old.starts_with(&stores.backups) {
            let _ = fs::remove_file(old);
        }
    }
    Ok(ApplyReport {
        written: changes.len(),
        backup,
    })
}

fn restore_journal(spec: &PadSpec, jpath: &Path, entries: Vec<Record>) -> Result<(), String> {
    let mut j = load_journal(spec, jpath)?;
    j.entries = entries;
    save_journal(jpath, &j)
}

/// A folder only the player can open (backups hold whole settings files).
fn private_dir(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let fail = |e: std::io::Error| {
        format!("EmuWiz couldn't prepare its private backup folder, so it changed nothing ({e}).")
    };
    fs::create_dir_all(path).map_err(fail)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(fail)
}

// ----------------------------------------------------------------- undo

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoReport {
    /// Buttons taken back to what they were.
    pub restored: Vec<String>,
    /// Buttons left alone because they no longer hold the value Apply wrote.
    pub left: Vec<String>,
    /// The file went back byte for byte (nothing else had changed).
    pub restored_exactly: bool,
    /// Something the person should know about how Undo was done.
    pub note: Option<String>,
}

/// Takes back the latest Apply. While the file is exactly as Apply left it,
/// the backup is put back byte for byte. PCSX2 rewrites its own file, so
/// otherwise only the keys Apply added or changed, and that still hold
/// Apply's value, are taken back; everything else stays, and what was left
/// is reported.
pub fn undo(
    stores: &Pcsx2Stores,
    ini_path: &Path,
    run_state: &dyn Fn() -> RunState,
) -> Result<Option<UndoReport>, String> {
    undo_for(&PCSX2, stores, ini_path, run_state)
}

/// [`undo`] for any emulator described by `spec`.
pub fn undo_for(
    spec: &PadSpec,
    stores: &Pcsx2Stores,
    ini_path: &Path,
    run_state: &dyn Fn() -> RunState,
) -> Result<Option<UndoReport>, String> {
    let (pad, name) = (spec.pad, spec.name);
    require_closed(spec, run_state())?;
    let jpath = journal_path(spec, stores);
    let mut journal = load_journal(spec, &jpath)?;
    let Some(index) = journal.entries.iter().rposition(|e| e.ini_path == ini_path) else {
        return Ok(None);
    };
    let record = journal.entries[index].clone();
    // Ask again, then read the file: PCSX2 may have started in between.
    require_closed(spec, run_state())?;
    let current = current_text(ini_path)?
        .ok_or_else(|| format!("{name}'s settings file is gone; nothing to undo."))?;
    let mut report = UndoReport {
        restored: Vec::new(),
        left: Vec::new(),
        restored_exactly: false,
        note: None,
    };
    let mut put_back = false;
    if sha256_hex(&current) == record.written_sha256 {
        match read_text(&record.backup) {
            Ok(backup) if sha256_hex(&backup) == record.backup_sha256 => {
                // The backup has no [Achievements] section: the file's own
                // current one goes back where it stood, and the result must be
                // exactly the file Apply started from.
                let whole = match record.achievements_at {
                    None => Some(backup),
                    Some(at) => split_achievements(spec, &current)
                        .ok()
                        .and_then(|(_, piece)| piece)
                        .map(|(_, piece)| join_achievements(&backup, at, &piece)),
                };
                match whole {
                    Some(whole)
                        if record.original_sha256.is_empty()
                            || sha256_hex(&whole) == record.original_sha256 =>
                    {
                        write_atomic(ini_path, &whole)?;
                        report.restored = record.changes.iter().map(|c| c.label.clone()).collect();
                        report.restored_exactly = true;
                        put_back = true;
                    }
                    _ => {
                        report.note = Some(
                            "The file no longer matches EmuWiz's backup, so only the buttons EmuWiz set were taken back."
                                .into(),
                        );
                    }
                }
            }
            Ok(_) => {
                report.note = Some(
                    "EmuWiz's backup copy of your settings was changed, so it was not used. Only the buttons EmuWiz set were taken back."
                        .into(),
                );
            }
            Err(_) => {
                report.note = Some(
                    "EmuWiz's backup copy of your settings is missing. Only the buttons EmuWiz set were taken back."
                        .into(),
                );
            }
        }
    }
    if !put_back {
        let mut ini = IniText::parse(&current);
        let mut emptied: Vec<String> = Vec::new();
        for c in record.changes.iter().rev() {
            if c.kind == ChangeKind::AddLine {
                // Only the line Apply added, wherever PCSX2 has put it.
                match ini.pop_value(pad, &c.key, &c.after) {
                    Ok(true) => {
                        report.restored.push(c.label.clone());
                        // The player removed the other line since: the button
                        // is empty now, and the person is told.
                        if ini.values(pad, &c.key).unwrap_or_default().is_empty() {
                            emptied.push(c.label.clone());
                        }
                    }
                    _ => report.left.push(c.label.clone()),
                }
                continue;
            }
            if c.kind == ChangeKind::RemoveLine {
                // Put the removed line back unless it is there again.
                let holds = ini.values(pad, &c.key).unwrap_or_default();
                if holds.iter().any(|v| v == &c.after)
                    || ini.push_value(pad, &c.key, &c.after).is_ok()
                {
                    report.restored.push(c.label.clone());
                } else {
                    report.left.push(c.label.clone());
                }
                continue;
            }
            let holds = ini.values(pad, &c.key).unwrap_or_default();
            // A key EmuWiz created, and the player added a line beside it
            // since: take back only our line.
            if c.before.is_none()
                && holds.len() > 1
                && holds.iter().filter(|v| **v == c.after).count() == 1
                && ini.pop_value(pad, &c.key, &c.after).unwrap_or(false)
            {
                report.restored.push(c.label.clone());
                continue;
            }
            if holds.len() == 1 && holds[0] == c.after {
                let ok = match &c.before {
                    Some(b) => ini.set(pad, &c.key, b),
                    None => ini.remove(pad, &c.key),
                };
                if ok.is_ok() {
                    report.restored.push(c.label.clone());
                    continue;
                }
            }
            report.left.push(c.label.clone());
        }
        if record.section_created {
            let _ = ini.drop_section_if_empty(pad);
        }
        if !emptied.is_empty() {
            let line = format!(
                "{} had no other binding left (its other line was removed since), so {} empty now.",
                emptied.join(", "),
                if emptied.len() == 1 {
                    "that button is"
                } else {
                    "those buttons are"
                }
            );
            report.note = Some(match report.note.take() {
                Some(n) => format!("{n} {line}"),
                None => line,
            });
        }
        write_atomic(ini_path, &ini.text())?;
    }
    journal.entries.remove(index);
    save_journal(&jpath, &journal)?;
    // The backup is a whole settings file: it is not kept once Undo is done.
    if record.backup.starts_with(&stores.backups) {
        let _ = fs::remove_file(&record.backup);
    }
    Ok(Some(report))
}

#[cfg(test)]
mod tests;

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

const PAD: &str = "Pad1";
const TYPE: &str = "Type";
const PAD_TYPE: &str = "DualShock2";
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

/// Whether PCSX2 is running. The one shared answer (CHRONOS owns it) has these
/// three values; `Unknown` never counts as closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Running,
    Closed,
    Unknown,
}

/// PLACEHOLDER until CHRONOS's shared "is the emulator running" function is
/// on main: it always answers `Unknown`, so Apply and Undo refuse. Replace the
/// body with a call to the shared function; do not add another check.
pub fn pcsx2_run_state() -> RunState {
    RunState::Unknown
}

fn require_closed(state: RunState) -> Result<(), String> {
    match state {
        RunState::Closed => Ok(()),
        RunState::Running => Err("PCSX2 is running. Close it and try again.".into()),
        RunState::Unknown => Err(
            "EmuWiz can't tell whether PCSX2 is running, so it won't change its settings. \
             Close PCSX2 and try again once EmuWiz can check."
                .into(),
        ),
    }
}

// ------------------------------------------------------------ analysis

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingKind {
    Keyboard,
    Controller,
    Other,
}

fn kind_of(binding: &str) -> BindingKind {
    let first = binding.split('&').next().unwrap_or("").trim();
    if first.starts_with("Keyboard/") || first.starts_with("Pointer-") || first.starts_with("Mouse")
    {
        BindingKind::Keyboard
    } else if first.starts_with("SDL-")
        || first.starts_with("XInput-")
        || first.starts_with("DInput-")
    {
        BindingKind::Controller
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
    /// Every essential button is bound to a game controller.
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

/// Reads pad 1 from the text of `PCSX2.ini`.
pub fn analyze(global: Option<&str>) -> Result<PadStatus, String> {
    let ini = IniText::parse(global.unwrap_or_default());
    let pad_type = ini.get(PAD, TYPE)?.filter(|t| !t.is_empty());
    let mut rows = Vec::new();
    let mut devices: Vec<u32> = Vec::new();
    for k in PAD_KEYS {
        let bindings: Vec<String> = ini
            .values(PAD, k.key)?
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
    let verdict = if off || kinds.is_empty() {
        PadVerdict::NotSetUp
    } else if all_bound && kinds.iter().all(|k| *k == BindingKind::Controller) {
        PadVerdict::Controller
    } else if all_bound && kinds.iter().all(|k| *k == BindingKind::Keyboard) {
        PadVerdict::Keyboard
    } else {
        PadVerdict::Partial
    };
    Ok(PadStatus {
        pad_type,
        rows,
        verdict,
        devices,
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
}

/// One line the mapping would write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub key: String,
    pub label: String,
    /// What the key holds now (`None` = no line).
    pub before: Option<String>,
    pub after: String,
}

/// The known-good game-controller mapping for controller number `device`,
/// merged into what `global` already has.
pub fn plan(global: &str, device: u32, mode: Mode) -> Result<Vec<Change>, String> {
    let ini = IniText::parse(global);
    let mut out = Vec::new();
    match ini.get(PAD, TYPE)?.as_deref() {
        None | Some("") | Some("None") => out.push(Change {
            key: TYPE.into(),
            label: "Pad 1 type".into(),
            before: ini.get(PAD, TYPE)?,
            after: PAD_TYPE.into(),
        }),
        Some(t) if t == PAD_TYPE => {}
        // A guitar, a mouse or another pad type has its own buttons.
        Some(_) => return Ok(Vec::new()),
    }
    for k in PAD_KEYS {
        let values = ini.values(PAD, k.key)?;
        let current: Vec<&String> = values.iter().filter(|v| !v.is_empty()).collect();
        let after = format!("SDL-{device}/{}", k.binding);
        let replace = match current.as_slice() {
            [] => true,
            [one] => mode == Mode::ReplaceKeyboard && kind_of(one) == BindingKind::Keyboard,
            _ => false,
        };
        if replace && values.len() <= 1 {
            out.push(Change {
                key: k.key.into(),
                label: k.label.into(),
                before: values.first().cloned(),
                after,
            });
        }
    }
    Ok(out)
}

/// Plain-English preview lines.
pub fn preview_lines(changes: &[Change]) -> Vec<String> {
    changes
        .iter()
        .map(|c| match &c.before {
            None => format!("{}: add {}", c.label, c.after),
            Some(b) if b.is_empty() => format!("{}: add {}", c.label, c.after),
            Some(b) => format!("{}: {} becomes {}", c.label, b, c.after),
        })
        .collect()
}

// -------------------------------------------------------------- journal

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    ini_path: PathBuf,
    backup: PathBuf,
    changes: Vec<Change>,
    section_created: bool,
    /// The file exactly as Apply left it.
    written: String,
    at_unix: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Journal {
    version: u32,
    entries: Vec<Record>,
}

fn journal_path(stores: &Pcsx2Stores) -> PathBuf {
    stores
        .journal
        .with_file_name("pcsx2-controller-journal.json")
}

fn load_journal(path: &Path) -> Result<Journal, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            let j: Journal = serde_json::from_str(&read_text(path)?)
                .map_err(|e| format!("PCSX2 controller journal: {e}"))?;
            if j.version != JOURNAL_VERSION {
                return Err("PCSX2 controller journal is from a different EmuWiz version".into());
            }
            Ok(j)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Journal {
            version: JOURNAL_VERSION,
            entries: Vec::new(),
        }),
        Err(e) => Err(e.to_string()),
    }
}

fn save_journal(path: &Path, j: &Journal) -> Result<(), String> {
    write_atomic(
        path,
        &serde_json::to_string_pretty(j).map_err(|e| e.to_string())?,
    )
}

pub fn can_undo(stores: &Pcsx2Stores, ini_path: &Path) -> bool {
    load_journal(&journal_path(stores))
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
    require_closed(run_state())?;
    if changes.is_empty() {
        return Err("There is nothing to change.".into());
    }
    let original = current_text(ini_path)?
        .ok_or("PCSX2 has no settings file yet. Start PCSX2 once, then try again.")?;
    let mut ini = IniText::parse(&original);
    let section_existed = !ini.values(PAD, TYPE)?.is_empty()
        || PAD_KEYS
            .iter()
            .any(|k| ini.values(PAD, k.key).is_ok_and(|v| !v.is_empty()));
    for c in changes {
        if !PAD_KEYS.iter().any(|k| k.key == c.key) && c.key != TYPE {
            return Err(format!("{} is not a pad setting EmuWiz writes", c.key));
        }
        let now_values = ini.values(PAD, &c.key)?;
        if now_values.len() > 1 || now_values.first() != c.before.as_ref() {
            return Err(format!(
                "{} changed since the preview. Preview again.",
                c.label
            ));
        }
        ini.set(PAD, &c.key, &c.after)?;
    }
    let text = ini.text();
    fs::create_dir_all(&stores.backups).map_err(|e| e.to_string())?;
    let backup = new_backup(&stores.backups, "PCSX2.ini.pad", &original)?;
    let jpath = journal_path(stores);
    let mut journal = load_journal(&jpath)?;
    journal.entries.push(Record {
        ini_path: ini_path.to_path_buf(),
        backup: backup.clone(),
        changes: changes.to_vec(),
        section_created: !section_existed,
        written: text.clone(),
        at_unix: now(),
    });
    let excess = journal.entries.len().saturating_sub(MAX_JOURNAL_ENTRIES);
    journal.entries.drain(..excess);
    save_journal(&jpath, &journal)?;
    // Ask again just before the write.
    if let Err(e) = require_closed(run_state()) {
        let _ = rollback_journal(&jpath);
        return Err(e);
    }
    if let Err(e) = write_atomic(ini_path, &text) {
        let _ = rollback_journal(&jpath);
        return Err(e);
    }
    Ok(ApplyReport {
        written: changes.len(),
        backup,
    })
}

fn rollback_journal(jpath: &Path) -> Result<(), String> {
    let mut j = load_journal(jpath)?;
    j.entries.pop();
    save_journal(jpath, &j)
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
    require_closed(run_state())?;
    let jpath = journal_path(stores);
    let mut journal = load_journal(&jpath)?;
    let Some(index) = journal.entries.iter().rposition(|e| e.ini_path == ini_path) else {
        return Ok(None);
    };
    let record = journal.entries[index].clone();
    let current =
        current_text(ini_path)?.ok_or("PCSX2's settings file is gone; nothing to undo.")?;
    let mut report = UndoReport {
        restored: Vec::new(),
        left: Vec::new(),
        restored_exactly: false,
    };
    require_closed(run_state())?;
    if current == record.written {
        write_atomic(ini_path, &read_text(&record.backup)?)?;
        report.restored = record.changes.iter().map(|c| c.label.clone()).collect();
        report.restored_exactly = true;
    } else {
        let mut ini = IniText::parse(&current);
        for c in record.changes.iter().rev() {
            let holds = ini.values(PAD, &c.key).unwrap_or_default();
            if holds.len() == 1 && holds[0] == c.after {
                let ok = match &c.before {
                    Some(b) => ini.set(PAD, &c.key, b),
                    None => ini.remove(PAD, &c.key),
                };
                if ok.is_ok() {
                    report.restored.push(c.label.clone());
                    continue;
                }
            }
            report.left.push(c.label.clone());
        }
        if record.section_created {
            let _ = ini.drop_section_if_empty(PAD);
        }
        write_atomic(ini_path, &ini.text())?;
    }
    journal.entries.remove(index);
    save_journal(&jpath, &journal)?;
    Ok(Some(report))
}

#[cfg(test)]
mod tests;

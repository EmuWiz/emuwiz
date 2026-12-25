//! PCSX2: picture, performance and audio looks written into PCSX2's own
//! per-game settings file (`gamesettings/<SERIAL>_<CRC>.ini`), with
//! Preview, Apply and a key-level Undo.
//!
//! This is the mechanism PCSX2 itself uses for per-game settings, so the
//! result shows in PCSX2's own game properties and Play needs no special
//! launch. APOLLO only ever writes the small set of keys in [`TUNING_KEYS`]
//! and never the person's audio routing (backend, driver, device, expansion
//! mode, sync mode), on-screen display, patches, folders, BIOS or memory
//! cards, and never PCSX2's global `PCSX2.ini`. Everything else in the file
//! (comments, order, unknown keys) is kept byte for byte.
//!
//! Undo is key by key: a key goes back to what it was before Apply only
//! while it still holds the value Apply wrote. A key the person has changed
//! since stays as they set it, so unrelated manual changes are never lost.
//! The whole file is also backed up before every Apply.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Emulator id used for APOLLO's records.
pub const PCSX2_EMULATOR_ID: &str = "pcsx2";
const JOURNAL_VERSION: u32 = 1;
const MAX_JOURNAL_ENTRIES: usize = 32;
const MAX_INI_BYTES: u64 = 1024 * 1024;
const GS: &str = "EmuCore/GS";
#[cfg(test)]
const SPU2: &str = "SPU2/Output";

/// The only settings APOLLO writes, with the section each lives in.
pub const TUNING_KEYS: &[(&str, &str)] = &[
    (GS, "upscale_multiplier"),
    (GS, "filter"),
    (GS, "TriFilter"),
    (GS, "MaxAnisotropy"),
    (GS, "fxaa"),
    (GS, "CASMode"),
    (GS, "CASSharpness"),
    (GS, "accurate_blending_unit"),
    (GS, "texture_preloading"),
];

// ---------------------------------------------------------------- hardware

/// How much graphics work the computer's GPU can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum GpuTier {
    Entry,
    Mid,
    High,
}

impl GpuTier {
    /// From the adapter name PCSX2 itself recorded ("NVIDIA GeForce RTX
    /// 4070 SUPER"). An unknown name is `Mid`: neither over- nor under-sold.
    pub fn from_adapter(name: &str) -> Self {
        let n = name.to_ascii_lowercase();
        let digits_after = |marker: &str| -> Option<u32> {
            let rest = &n[n.find(marker)? + marker.len()..];
            let d: String = rest
                .trim_start()
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            d.parse().ok()
        };
        if let Some(model) = digits_after("rtx") {
            return match model {
                4000..=9999 => Self::High,
                2000..=3999 => Self::Mid,
                _ => Self::Mid,
            };
        }
        if let Some(model) = digits_after("rx") {
            return match model {
                7000..=9999 => Self::High,
                5000..=6999 => Self::Mid,
                _ => Self::Entry,
            };
        }
        if n.contains("gtx") {
            return if digits_after("gtx").is_some_and(|m| m >= 1600) {
                Self::Mid
            } else {
                Self::Entry
            };
        }
        if n.contains("intel") || n.contains("llvmpipe") || n.contains("vega") {
            return Self::Entry;
        }
        Self::Mid
    }

    fn base_upscale(self) -> u32 {
        match self {
            Self::Entry => 2,
            Self::Mid => 4,
            Self::High => 6,
        }
    }
}

/// How demanding the game itself is for PCSX2, which GPU power alone does
/// not tell. Known from measured runs of the title (see
/// [`game_weight_for_serial`]); everything else is `Standard`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum GameWeight {
    Standard,
    /// Heavy blending / fill-rate: needs a lower upscale and lighter
    /// blending to hold its frame rate.
    Heavy,
}

/// Whether a game's weight comes from a measurement or is only an estimate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeightBasis {
    /// A guess from what is publicly known about the title. Shown as
    /// "Estimated" so it is never taken for a result.
    Estimated,
    /// Backed by a frame-rate run on real hardware (evidence in the ledger).
    Measured,
}

/// Serials whose weight has a recorded measurement behind it. Add a serial
/// here only together with its evidence folder.
const MEASURED_SERIALS: &[&str] = &[];

/// Known-demanding titles. Until a serial is in [`MEASURED_SERIALS`] this is
/// an estimate and is presented as one.
pub fn game_weight_for_serial(serial: &str) -> GameWeight {
    match serial {
        // Shadow of the Colossus (NTSC-U): widely reported as fill-rate and
        // blending heavy. ESTIMATE until measured on the owner's hardware.
        "SCUS-97472" => GameWeight::Heavy,
        _ => GameWeight::Standard,
    }
}

pub fn weight_basis_for_serial(serial: &str) -> WeightBasis {
    if MEASURED_SERIALS.contains(&serial) {
        WeightBasis::Measured
    } else {
        WeightBasis::Estimated
    }
}

/// What a recommendation is based on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ps2Context {
    pub gpu: GpuTier,
    pub weight: GameWeight,
    pub basis: WeightBasis,
}

impl Ps2Context {
    /// The highest upscale this game should be offered on this computer.
    pub fn upscale_cap(self) -> u32 {
        let base = self.gpu.base_upscale();
        match self.weight {
            GameWeight::Standard => base,
            GameWeight::Heavy => base.min(4).saturating_sub(1).max(2),
        }
    }
}

// ------------------------------------------------------------------ looks

/// The looks offered for a PlayStation 2 game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ps2Look {
    /// Close to the console: low internal resolution, no extra filtering.
    Authentic,
    /// Clean everyday picture at a resolution the game can hold.
    Balanced,
    /// The sharpest picture the game and this computer can sustain.
    Sharp,
    /// Frame rate first: lighter settings for slower computers or heavy games.
    Smooth,
}

impl Ps2Look {
    pub const ALL: [Ps2Look; 4] = [Self::Authentic, Self::Balanced, Self::Sharp, Self::Smooth];

    pub fn label(self) -> &'static str {
        match self {
            Self::Authentic => "Original",
            Self::Balanced => "Balanced",
            Self::Sharp => "Sharp",
            Self::Smooth => "Smooth",
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::Authentic => "Sharp square pixels, close to the original console picture.",
            Self::Balanced => "Clean, sharper than the console, safe for most games.",
            Self::Sharp => "The sharpest picture this game can hold on your computer.",
            Self::Smooth => "Smoothest frame rate: lighter settings.",
        }
    }
}

/// One setting APOLLO wants to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyChange {
    pub section: &'static str,
    pub key: &'static str,
    pub value: String,
}

fn change(section: &'static str, key: &'static str, value: impl ToString) -> KeyChange {
    KeyChange {
        section,
        key,
        value: value.to_string(),
    }
}

/// The picture settings for `look`, sized to the game and computer in
/// `context`. Only keys in [`TUNING_KEYS`]; nothing about sound.
pub fn plan(look: Option<Ps2Look>, context: Ps2Context) -> Vec<KeyChange> {
    let cap = context.upscale_cap();
    let heavy = context.weight == GameWeight::Heavy;
    let mut out = Vec::new();
    if let Some(look) = look {
        // accurate_blending_unit: 0 minimum, 1 basic, 2 medium, 3 high, 4 full, 5 maximum.
        // filter: 2 = BiFiltering::PS2 (the console's own filtering). TriFilter: -1 automatic, 2 forced.
        // CASMode: 0 off, 1 sharpen only. texture_preloading: 2 = full.
        let (upscale, aniso, fxaa, tri, cas, blending) = match look {
            Ps2Look::Authentic => (1, 0, false, -1, 0, if heavy { 3 } else { 4 }),
            Ps2Look::Balanced => (cap.min(3), 8, true, -1, 0, if heavy { 3 } else { 4 }),
            Ps2Look::Sharp => (cap, 16, false, 2, 1, if heavy { 3 } else { 4 }),
            Ps2Look::Smooth => (2, 4, true, -1, 0, if heavy { 1 } else { 2 }),
        };
        out.push(change(GS, "upscale_multiplier", upscale));
        out.push(change(GS, "filter", 2));
        out.push(change(GS, "TriFilter", tri));
        out.push(change(GS, "MaxAnisotropy", aniso));
        out.push(change(GS, "fxaa", fxaa));
        out.push(change(GS, "CASMode", cas));
        if cas != 0 {
            out.push(change(GS, "CASSharpness", 50));
        }
        out.push(change(GS, "accurate_blending_unit", blending));
        out.push(change(GS, "texture_preloading", 2));
    }
    out
}

/// The oldest PCSX2 whose source was read for these keys and values: all
/// nine keys and their enum values are the same in 1.7.5000, 2.0.0 and the
/// current master (`GSOptions::LoadSave`, `Config.h`).
pub const FIRST_KNOWN_VERSION: controller::Version = (1, 7, 0);

/// PCSX2 must have been started once: its own `inis/PCSX2.ini` exists.
/// EmuWiz never makes an emulator's first folder, which could make it skip its
/// first-time set-up or take another folder (portable or user).
pub fn require_started(data_dir: &Path) -> Result<(), String> {
    if fs::metadata(data_dir.join("inis/PCSX2.ini")).is_ok_and(|m| m.is_file()) {
        Ok(())
    } else {
        Err("Start PCSX2 once, then choose a style. EmuWiz does not create PCSX2's first folders itself.".into())
    }
}

/// Whether the installed PCSX2 is one these keys were read for. A version
/// that cannot be read, or an older one, gets no style: a key the installed
/// version may not know is never written.
pub fn styles_supported(version: Option<controller::Version>) -> Result<(), String> {
    match version {
        None => Err("EmuWiz can't tell which PCSX2 version this is, so it does not write graphics settings it cannot confirm that version knows. PCSX2 keeps its own settings; check the installation in Emulator Setup.".into()),
        Some(v) if v < FIRST_KNOWN_VERSION => Err(format!(
            "This PCSX2 ({}.{}.{}) is older than the versions EmuWiz knows these graphics settings for (1.7 or newer). Update PCSX2 (or choose a newer one) in Emulator Setup; until then it plays with its own settings.",
            v.0, v.1, v.2
        )),
        Some(_) => Ok(()),
    }
}

/// A one-line reason for the sizing, in plain words. Says "Estimated"
/// unless the game's weight has a measurement behind it.
pub fn explain(context: Ps2Context) -> String {
    let gpu = match context.gpu {
        GpuTier::Entry => "a modest graphics card",
        GpuTier::Mid => "a mid-range graphics card",
        GpuTier::High => "a powerful graphics card",
    };
    let word = match context.basis {
        WeightBasis::Estimated => "Estimated",
        WeightBasis::Measured => "Measured",
    };
    match context.weight {
        GameWeight::Standard => format!(
            "{word} for {gpu}: up to {}× the console's resolution.",
            context.upscale_cap()
        ),
        GameWeight::Heavy => format!(
            "{word} for {gpu} and this game, which is demanding on PCSX2: up to {}× the console's resolution with lighter blending.",
            context.upscale_cap()
        ),
    }
}

// ----------------------------------------------------------- INI editing

/// A settings file edited line by line: only the lines of the keys changed
/// are rewritten; every other byte stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IniText {
    lines: Vec<String>,
    /// Whether each line ended in CRLF, so a file that mixes line endings keeps
    /// every line's own ending. A new line takes the ending of the line above.
    crlf: Vec<bool>,
    newline: &'static str,
    trailing_newline: bool,
}

fn header_of(line: &str) -> Option<&str> {
    let t = line.trim();
    t.strip_prefix('[')?.strip_suffix(']')
}

/// The name inside `[...]` for any line that opens a section, however it is
/// written (`[pad1]`, `[Pad1] ; note`): used to refuse a file whose header
/// EmuWiz would not match the way the emulator does, instead of adding a
/// second section.
fn loose_header(line: &str) -> Option<&str> {
    let t = line.trim().trim_start_matches('\u{feff}');
    let rest = t.strip_prefix('[')?;
    let (inner, _) = rest.split_once(']')?;
    Some(inner.trim())
}

fn key_of(line: &str) -> Option<(&str, &str)> {
    let t = line.trim_start();
    if t.starts_with(';') || t.starts_with('#') || t.starts_with('[') {
        return None;
    }
    let (k, v) = t.split_once('=')?;
    Some((k.trim(), v.trim()))
}

impl IniText {
    pub fn parse(text: &str) -> Self {
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let trailing_newline = text.ends_with('\n');
        let mut lines = Vec::new();
        let mut crlf = Vec::new();
        for raw in text.split_inclusive('\n') {
            let body = raw.strip_suffix('\n');
            let ends_crlf = match body {
                Some(b) => b.ends_with('\r'),
                None => newline == "\r\n",
            };
            let b = body.unwrap_or(raw);
            lines.push(b.strip_suffix('\r').unwrap_or(b).to_string());
            crlf.push(ends_crlf);
        }
        Self {
            lines,
            crlf,
            newline,
            trailing_newline,
        }
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        for (i, line) in self.lines.iter().enumerate() {
            out.push_str(line);
            if i + 1 < self.lines.len() || self.trailing_newline {
                out.push_str(if self.crlf[i] { "\r\n" } else { "\n" });
            }
        }
        out
    }

    fn ins(&mut self, at: usize, line: String) {
        let crlf = if at > 0 {
            self.crlf[at - 1]
        } else {
            self.newline == "\r\n"
        };
        self.lines.insert(at, line);
        self.crlf.insert(at, crlf);
    }

    fn del(&mut self, at: usize) {
        self.lines.remove(at);
        self.crlf.remove(at);
    }

    /// The `[section]` line range `(header, end)`, `end` exclusive.
    fn section(&self, name: &str) -> Result<Option<(usize, usize)>, String> {
        let mut found = None;
        for (i, line) in self.lines.iter().enumerate() {
            if header_of(line) != Some(name)
                && loose_header(line).is_some_and(|n| n.eq_ignore_ascii_case(name))
            {
                return Err(format!(
                    "the [{name}] header is written in a way EmuWiz can't match safely (case or a comment after the bracket)"
                ));
            }
            if header_of(line) == Some(name) {
                if found.is_some() {
                    return Err(format!("the file has two [{name}] sections"));
                }
                found = Some(i);
            }
        }
        Ok(found.map(|start| {
            let end = self.lines[start + 1..]
                .iter()
                .position(|l| header_of(l).is_some() || loose_header(l).is_some())
                .map_or(self.lines.len(), |p| start + 1 + p);
            (start, end)
        }))
    }

    fn key_line(&self, section: &str, key: &str) -> Result<Option<usize>, String> {
        let Some((start, end)) = self.section(section)? else {
            return Ok(None);
        };
        self.refuse_key_in_another_case(start, end, key)?;
        let hits: Vec<usize> = (start + 1..end)
            .filter(|&i| key_of(&self.lines[i]).is_some_and(|(k, _)| k == key))
            .collect();
        match hits.as_slice() {
            [] => Ok(None),
            [one] => Ok(Some(*one)),
            _ => Err(format!("[{section}] sets {key} more than once")),
        }
    }

    /// A key written in another case (`cross =`) would be read by the emulator
    /// as the same button: refuse rather than write a second, different line.
    fn refuse_key_in_another_case(
        &self,
        start: usize,
        end: usize,
        key: &str,
    ) -> Result<(), String> {
        let odd = (start + 1..end).any(|i| {
            key_of(&self.lines[i]).is_some_and(|(k, _)| k != key && k.eq_ignore_ascii_case(key))
        });
        if odd {
            return Err(format!(
                "{key} is written in another letter case in the settings file, which EmuWiz can't match safely"
            ));
        }
        Ok(())
    }

    pub fn get(&self, section: &str, key: &str) -> Result<Option<String>, String> {
        Ok(self
            .key_line(section, key)?
            .and_then(|i| key_of(&self.lines[i]).map(|(_, v)| v.to_string())))
    }

    pub fn set(&mut self, section: &str, key: &str, value: &str) -> Result<(), String> {
        let line = format!("{key} = {value}");
        if let Some(i) = self.key_line(section, key)? {
            self.lines[i] = line;
        } else if let Some((start, end)) = self.section(section)? {
            let mut at = end;
            while at > start + 1 && self.lines[at - 1].trim().is_empty() {
                at -= 1;
            }
            self.ins(at, line);
        } else {
            if self.lines.last().is_some_and(|l| !l.trim().is_empty()) {
                self.ins(self.lines.len(), String::new());
            }
            self.ins(self.lines.len(), format!("[{section}]"));
            self.ins(self.lines.len(), line);
        }
        self.trailing_newline = true;
        Ok(())
    }

    /// Every value of a key that may appear several times (`Enable`).
    pub fn values(&self, section: &str, key: &str) -> Result<Vec<String>, String> {
        let Some((start, end)) = self.section(section)? else {
            return Ok(Vec::new());
        };
        self.refuse_key_in_another_case(start, end, key)?;
        Ok((start + 1..end)
            .filter_map(|i| key_of(&self.lines[i]))
            .filter(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string())
            .collect())
    }

    /// Adds one more `key = value` line after the section's last line of that
    /// key (or at the section's end), creating the section when it is absent.
    /// True when the section had to be created.
    pub fn push_value(&mut self, section: &str, key: &str, value: &str) -> Result<bool, String> {
        let line = format!("{key} = {value}");
        if let Some((start, end)) = self.section(section)? {
            let after_last = (start + 1..end)
                .rev()
                .find(|&i| key_of(&self.lines[i]).is_some_and(|(k, _)| k == key))
                .map(|i| i + 1);
            let mut at = after_last.unwrap_or(end);
            while after_last.is_none() && at > start + 1 && self.lines[at - 1].trim().is_empty() {
                at -= 1;
            }
            self.ins(at, line);
            self.trailing_newline = true;
            return Ok(false);
        }
        if self.lines.last().is_some_and(|l| !l.trim().is_empty()) {
            self.ins(self.lines.len(), String::new());
        }
        self.ins(self.lines.len(), format!("[{section}]"));
        self.ins(self.lines.len(), line);
        self.trailing_newline = true;
        Ok(true)
    }

    /// Removes the last `key = value` line holding exactly this value.
    pub fn pop_value(&mut self, section: &str, key: &str, value: &str) -> Result<bool, String> {
        let Some((start, end)) = self.section(section)? else {
            return Ok(false);
        };
        let hit = (start + 1..end)
            .rev()
            .find(|&i| key_of(&self.lines[i]).is_some_and(|(k, v)| k == key && v == value));
        Ok(hit.map(|i| self.del(i)).is_some())
    }

    /// Removes a section that has nothing but blank lines left in it, with
    /// the blank line that was added before it.
    pub fn drop_section_if_empty(&mut self, section: &str) -> Result<(), String> {
        if let Some((start, end)) = self.section(section)?
            && self.lines[start + 1..end]
                .iter()
                .all(|l| l.trim().is_empty())
        {
            self.lines.drain(start..end);
            self.crlf.drain(start..end);
            while self.lines.last().is_some_and(|l| l.trim().is_empty()) {
                self.lines.pop();
                self.crlf.pop();
            }
        }
        Ok(())
    }

    pub fn remove(&mut self, section: &str, key: &str) -> Result<(), String> {
        if let Some(i) = self.key_line(section, key)? {
            self.del(i);
        }
        Ok(())
    }

    /// True when nothing but blank lines and empty section headers remain.
    pub fn is_effectively_empty(&self) -> bool {
        self.lines
            .iter()
            .all(|l| l.trim().is_empty() || header_of(l).is_some())
    }
}

// ----------------------------------------------------------------- files

/// A PCSX2 installation's data folder: where `inis/` and `gamesettings/`
/// live. Portable installs (a `portable.ini` or `portable.txt` beside the
/// program itself) keep them next to the program; others use PCSX2's
/// per-user folders. An AppImage is never portable by a marker beside the
/// `.AppImage` file: PCSX2 reads it only beside its own binary inside the
/// image (see `launch::installation_known::PCSX2`).
pub fn data_dir_for(executable: &Path, home: &Path, xdg_config_home: &Path) -> Option<PathBuf> {
    let resolved = fs::canonicalize(executable).unwrap_or_else(|_| executable.to_path_buf());
    let folder = resolved.parent()?;
    let appimage = resolved
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("AppImage"));
    if !appimage
        && ["portable.ini", "portable.txt"]
            .iter()
            .any(|marker| folder.join(marker).is_file())
    {
        return Some(folder.to_path_buf());
    }
    let flatpak = home.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    // A launcher that only runs the Flatpak (`flatpak run net.pcsx2.PCSX2`)
    // uses the Flatpak's folder, whatever the launcher itself is called.
    if (resolved.to_string_lossy().contains("flatpak") || launches_flatpak(&resolved))
        && flatpak.is_dir()
    {
        return Some(flatpak);
    }
    let native = xdg_config_home.join("PCSX2");
    native.is_dir().then_some(native)
}

/// Whether `executable` is a small launcher script that runs the PCSX2 Flatpak.
pub fn launches_flatpak(executable: &Path) -> bool {
    fs::metadata(executable).is_ok_and(|m| m.is_file() && m.len() <= 4096)
        && fs::read_to_string(executable).is_ok_and(|text| {
            text.starts_with("#!") && text.contains("flatpak") && text.contains("net.pcsx2.PCSX2")
        })
}

/// `gamesettings/<SERIAL>_<CRC>.ini`, from a verified serial and CRC.
pub fn game_ini_path(data_dir: &Path, serial: &str, crc: &str) -> Result<PathBuf, String> {
    let serial_ok = serial.len() <= 16
        && !serial.is_empty()
        && serial
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-');
    let crc_ok = crc.len() == 8 && crc.chars().all(|c| c.is_ascii_hexdigit());
    if !serial_ok || !crc_ok {
        return Err("EmuWiz could not verify this game's PlayStation 2 serial and checksum, so it cannot pick PCSX2's settings file for it. The game plays with PCSX2's own settings.".into());
    }
    Ok(data_dir
        .join("gamesettings")
        .join(format!("{}_{}.ini", serial, crc.to_ascii_uppercase())))
}

/// The graphics adapter name PCSX2 recorded in its own global settings.
pub fn recorded_adapter(data_dir: &Path) -> Option<String> {
    let text = read_text(&data_dir.join("inis/PCSX2.ini")).ok()?;
    IniText::parse(&text)
        .get(GS, "Adapter")
        .ok()
        .flatten()
        .filter(|v| !v.is_empty())
}

pub(crate) fn read_text(path: &Path) -> Result<String, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > MAX_INI_BYTES {
        return Err(format!("{} is unexpectedly large", path.display()));
    }
    String::from_utf8(fs::read(path).map_err(|e| e.to_string())?)
        .map_err(|_| format!("{} is not valid text", path.display()))
}

pub(crate) fn current_text(path: &Path) -> Result<Option<String>, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => read_text(path).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    let dir = path.parent().ok_or("no folder")?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    // Exclusively created with a unique name and never following a link, so a
    // pre-planted symlink can not redirect the write.
    use std::os::unix::fs::OpenOptionsExt;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("ini");
    let (tmp, mut file) = (0u32..16)
        .find_map(|attempt| {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            let tmp = dir.join(format!(
                ".{name}.apollo-tmp-{}-{nanos:x}-{attempt}",
                std::process::id()
            ));
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .custom_flags(libc::O_NOFOLLOW)
                .mode(0o600)
                .open(&tmp)
                .ok()
                .map(|f| (tmp, f))
        })
        .ok_or("could not create a private temporary file")?;
    // A file that already exists keeps its permissions (a settings file the
    // player made readable for others stays so); a new one stays private.
    let keep_mode = fs::symlink_metadata(path)
        .ok()
        .filter(std::fs::Metadata::is_file)
        .map(|m| {
            use std::os::unix::fs::PermissionsExt;
            m.permissions().mode() & 0o7777
        });
    let result = (|| {
        if let Some(mode) = keep_mode {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|e| e.to_string())
}

// --------------------------------------------------------------- preview

/// One row of the Preview: what changes, and what the person has now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewRow {
    pub section: &'static str,
    pub key: &'static str,
    pub current: Option<String>,
    pub new: String,
    /// True when the file already has a different value the person set.
    pub overrides_yours: bool,
    pub unchanged: bool,
}

/// Compares `plan` with the game's file. Read-only.
pub fn preview(
    stores: &Pcsx2Stores,
    game_ini: &Path,
    plan: &[KeyChange],
) -> Result<Vec<PreviewRow>, String> {
    let ini = IniText::parse(&current_text(game_ini)?.unwrap_or_default());
    let ours = values_we_wrote(stores, game_ini);
    plan.iter()
        .map(|c| {
            let current = ini.get(c.section, c.key)?;
            let unchanged = current.as_deref() == Some(c.value.as_str());
            let ours = is_ours(&ours, c, current.as_deref());
            Ok(PreviewRow {
                section: c.section,
                key: c.key,
                overrides_yours: current.is_some() && !unchanged && !ours,
                unchanged,
                current,
                new: c.value.clone(),
            })
        })
        .collect()
}

// ---------------------------------------------------------------- journal

/// The value EmuWiz last wrote for each key of this game file, from the
/// journal (empty when it cannot be read: then nothing counts as ours).
fn values_we_wrote(
    stores: &Pcsx2Stores,
    game_ini: &Path,
) -> std::collections::HashMap<(String, String), String> {
    let mut wrote = std::collections::HashMap::new();
    if let Ok(journal) = load_journal(&stores.journal) {
        for entry in journal.entries.iter().filter(|e| e.ini_path == game_ini) {
            for k in &entry.keys {
                wrote.insert((k.section.clone(), k.key.clone()), k.written.clone());
            }
        }
    }
    wrote
}

/// A value still exactly as EmuWiz wrote it is EmuWiz's, not the player's:
/// a later style may replace it even when "keep my own settings" is on.
fn is_ours(
    wrote: &std::collections::HashMap<(String, String), String>,
    c: &KeyChange,
    current: Option<&str>,
) -> bool {
    current.is_some()
        && wrote
            .get(&(c.section.to_string(), c.key.to_string()))
            .map(String::as_str)
            == current
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct KeyRecord {
    section: String,
    key: String,
    /// The value before Apply (`None` = the key was not in the file).
    previous: Option<String>,
    written: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct JournalEntry {
    game_file: String,
    ini_path: PathBuf,
    created_file: bool,
    backup: Option<PathBuf>,
    look: Option<Ps2Look>,
    keys: Vec<KeyRecord>,
    at_unix: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Journal {
    version: u32,
    entries: Vec<JournalEntry>,
}

fn load_journal(path: &Path) -> Result<Journal, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            let text = read_text(path)?;
            let journal: Journal =
                serde_json::from_str(&text).map_err(|e| format!("PCSX2 style journal: {e}"))?;
            if journal.version != JOURNAL_VERSION {
                return Err("PCSX2 style journal is from a different EmuWiz version".into());
            }
            Ok(journal)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Journal {
            version: JOURNAL_VERSION,
            entries: Vec::new(),
        }),
        Err(e) => Err(e.to_string()),
    }
}

fn save_journal(path: &Path, journal: &Journal) -> Result<(), String> {
    let text = serde_json::to_string_pretty(journal).map_err(|e| e.to_string())?;
    write_atomic(path, &text)
}

pub(crate) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Where EmuWiz keeps the journal and backups.
#[derive(Debug, Clone)]
pub struct Pcsx2Stores {
    pub journal: PathBuf,
    pub backups: PathBuf,
}

/// What Apply did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyReport {
    pub written: usize,
    pub already_set: usize,
    /// Keys left alone because the player's own value is there.
    pub kept_yours: Vec<&'static str>,
    pub backup: Option<PathBuf>,
}

/// Writes `plan` into the game's own settings file. Journals the previous
/// value of each key, backs the file up first, and writes atomically. Keys
/// outside [`TUNING_KEYS`] are refused. `keep_existing` leaves any key the
/// file already sets alone.
pub fn apply(
    stores: &Pcsx2Stores,
    game_ini: &Path,
    look: Option<Ps2Look>,
    plan: &[KeyChange],
    keep_existing: bool,
    run_state: &dyn Fn() -> controller::RunState,
) -> Result<ApplyReport, String> {
    if let Some(bad) = plan
        .iter()
        .find(|c| !TUNING_KEYS.contains(&(c.section, c.key)))
    {
        return Err(format!("{} is not a setting APOLLO may change", bad.key));
    }
    require_closed(run_state())?;
    let original = current_text(game_ini)?;
    let mut ini = IniText::parse(original.as_deref().unwrap_or_default());
    let mut records = Vec::new();
    let mut already = 0;
    let mut kept: Vec<&'static str> = Vec::new();
    let ours = values_we_wrote(stores, game_ini);
    for c in plan {
        let previous = ini.get(c.section, c.key)?;
        if previous.as_deref() == Some(c.value.as_str()) {
            already += 1;
            continue;
        }
        if keep_existing && previous.is_some() && !is_ours(&ours, c, previous.as_deref()) {
            kept.push(c.key);
            continue;
        }
        ini.set(c.section, c.key, &c.value)?;
        records.push(KeyRecord {
            section: c.section.into(),
            key: c.key.into(),
            previous,
            written: c.value.clone(),
        });
    }
    if records.is_empty() {
        return Ok(ApplyReport {
            written: 0,
            already_set: already,
            kept_yours: kept,
            backup: None,
        });
    }
    let mut journal = load_journal(&stores.journal)?;
    let backup = match &original {
        Some(text) => {
            // The backup never holds an [Achievements] section (it can hold a
            // RetroAchievements login); the file itself keeps it untouched.
            let (without_private, _) =
                super::private_section::split_private("PCSX2", "Achievements", text)?;
            fs::create_dir_all(&stores.backups).map_err(|e| e.to_string())?;
            let name = game_ini
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("bad file name")?;
            let path = stores.backups.join(format!("{name}.{}", now()));
            write_atomic(&path, &without_private)?;
            Some(path)
        }
        None => None,
    };
    // Ask again just before the write, and read the file again: PCSX2 may
    // have started and saved in between.
    let recheck = require_closed(run_state()).and_then(|()| {
        if current_text(game_ini)? == original {
            Ok(())
        } else {
            Err(
                "PCSX2's settings for this game changed while EmuWiz was preparing. Try again."
                    .to_string(),
            )
        }
    });
    if let Err(e) = recheck {
        if let Some(b) = &backup {
            let _ = fs::remove_file(b);
        }
        return Err(e);
    }
    write_atomic(game_ini, &ini.text())?;
    journal.entries.push(JournalEntry {
        game_file: game_ini
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string(),
        ini_path: game_ini.to_path_buf(),
        created_file: original.is_none(),
        backup: backup.clone(),
        look,
        keys: records.clone(),
        at_unix: now(),
    });
    if journal.entries.len() > MAX_JOURNAL_ENTRIES {
        let drop = journal.entries.len() - MAX_JOURNAL_ENTRIES;
        journal.entries.drain(..drop);
    }
    if let Err(error) = save_journal(&stores.journal, &journal) {
        // Never leave a change we cannot undo: put the file back.
        match &original {
            Some(text) => {
                let _ = write_atomic(game_ini, text);
            }
            None => {
                let _ = fs::remove_file(game_ini);
            }
        }
        return Err(error);
    }
    Ok(ApplyReport {
        written: records.len(),
        already_set: already,
        kept_yours: kept,
        backup,
    })
}

fn require_closed(state: controller::RunState) -> Result<(), String> {
    use controller::RunState;
    match state {
        RunState::Stopped => Ok(()),
        RunState::Running => Err("PCSX2 is running. Close it and try again.".into()),
        RunState::Unknown => Err("EmuWiz couldn't check whether PCSX2 is running, so it won't change its settings. Make sure PCSX2 is closed, then try again.".into()),
    }
}

/// What Undo did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoReport {
    pub restored: usize,
    /// Keys the person changed after Apply: left exactly as they set them.
    pub kept_as_you_set: Vec<String>,
    pub removed_file: bool,
}

/// Whether this game has an Apply that can be undone.
pub fn can_undo(stores: &Pcsx2Stores, game_ini: &Path) -> bool {
    load_journal(&stores.journal)
        .map(|j| j.entries.iter().any(|e| e.ini_path == game_ini))
        .unwrap_or(false)
}

/// The settings file Undo should act on for this game: the one in the
/// journal, which may be in a different PCSX2 than today's lookup finds (a
/// change made before the installation answer was unified). `None` when the
/// journal holds nothing for this game.
pub fn undo_target(stores: &Pcsx2Stores, game_ini: &Path) -> Option<PathBuf> {
    let journal = load_journal(&stores.journal).ok()?;
    let name = game_ini.file_name()?;
    journal
        .entries
        .iter()
        .rev()
        .find(|e| e.ini_path == game_ini)
        .or_else(|| {
            journal
                .entries
                .iter()
                .rev()
                .find(|e| e.ini_path.file_name() == Some(name))
        })
        .map(|e| e.ini_path.clone())
}

/// Undoes the latest Apply for this game, key by key.
pub fn undo(
    stores: &Pcsx2Stores,
    game_ini: &Path,
    run_state: &dyn Fn() -> controller::RunState,
) -> Result<Option<UndoReport>, String> {
    let mut journal = load_journal(&stores.journal)?;
    let Some(index) = journal.entries.iter().rposition(|e| e.ini_path == game_ini) else {
        return Ok(None);
    };
    require_closed(run_state())?;
    let entry = journal.entries[index].clone();
    let text = current_text(game_ini)?;
    let mut ini = IniText::parse(text.as_deref().unwrap_or_default());
    let mut restored = 0;
    let mut kept = Vec::new();
    for record in &entry.keys {
        let now = ini.get(&record.section, &record.key)?;
        if now.as_deref() != Some(record.written.as_str()) {
            kept.push(record.key.clone());
            continue;
        }
        match &record.previous {
            Some(previous) => ini.set(&record.section, &record.key, previous)?,
            None => ini.remove(&record.section, &record.key)?,
        }
        restored += 1;
    }
    let remove_file = entry.created_file && ini.is_effectively_empty();
    require_closed(run_state())?;
    if remove_file {
        fs::remove_file(game_ini).map_err(|e| e.to_string())?;
    } else if text.is_some() {
        write_atomic(game_ini, &ini.text())?;
    }
    journal.entries.remove(index);
    save_journal(&stores.journal, &journal)?;
    Ok(Some(UndoReport {
        restored,
        kept_as_you_set: kept,
        removed_file: remove_file,
    }))
}

pub mod controller;
pub mod installation;
pub mod patches;

#[cfg(test)]
mod tests;

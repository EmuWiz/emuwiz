//! From a cheat the person found to a Museum exhibit.
//!
//! The Cheat Finder writes a typed export of a saved cheat (see
//! [`CheatExport`]). Only a cheat at stage 3 (the person said "the game
//! changed") that has been run twice, once without and once with the cheat,
//! and kept both pictures, can become an exhibit. Anything else stays a lead:
//! it gets no Explore button and no "Verified" chip. The result is an entry in
//! the same format as the published list, meant for a separate list of the
//! person's own discoveries, so a refresh of the published list never
//! overwrites it. Nothing here touches a game, a save or an emulator.
use super::{KnownDiscovery, KnownLaunch};
use serde::Deserialize;

/// The stage the Cheat Finder gives a cheat the person confirmed.
pub const BEHAVIOUR_VERIFIED: u8 = 3;
const MAX_TEXT: usize = 600;
const MAX_STEPS: usize = 12;
const MAX_WRITES: usize = 33;

/// One memory write of a saved cheat.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MemoryWrite {
    pub region: String,
    pub address: u32,
    /// `u8`, `u16le`, `u16be`, `u32le` or `u32be`.
    pub ty: String,
    pub value: u32,
    /// `set-once` or `freeze`.
    pub kind: String,
}

/// The two runs that showed the cheat does something.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct VerificationRun {
    /// The script both runs followed; only the cheat differs.
    pub script: String,
    pub control_png: String,
    pub code_png: String,
    pub core_sha256: String,
    /// Unix seconds.
    pub at: u64,
}

/// What the Cheat Finder exports for one saved cheat.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CheatExport {
    pub version: u32,
    pub stage: u8,
    /// The system as the published list names it.
    pub system: String,
    pub game: String,
    #[serde(default)]
    pub revision: String,
    /// The catalogue hash of the exact game: N64 in z64 order, NES after the
    /// 16-byte header, the member's hash for a game inside a zip.
    pub rom_sha1: String,
    #[serde(default)]
    pub rom_member_sha1: String,
    pub core: String,
    pub core_sha256: String,
    pub emulator: String,
    /// A RetroArch cheat string, when the cheat is one.
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub memory: Vec<MemoryWrite>,
    pub short_title: String,
    pub unlocks: String,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub code_applied: String,
    #[serde(default)]
    pub restore: String,
    /// `developer-menu`, `level-select`, `unused-level` or `cheat-effect`.
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub verified_with: Option<VerificationRun>,
}

/// Why a saved cheat did not become an exhibit. All of them leave it a lead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExhibitRefusal {
    /// A format this EmuWiz does not read.
    Version(u32),
    /// Not confirmed by the person yet.
    NotConfirmed(u8),
    /// No control run and code run with both pictures.
    NotShown,
    /// A field is missing, too long or not what it should be.
    Field(&'static str),
    /// A memory write this version cannot carry (a type other than the five).
    Unsupported(String),
    /// The core is not one a launch can name.
    Core,
}

impl ExhibitRefusal {
    /// One plain sentence for the person.
    pub fn say(&self) -> String {
        match self {
            Self::Version(_) => "This cheat was saved by a newer EmuWiz.".into(),
            Self::NotConfirmed(_) => {
                "Tell EmuWiz that the game changed first; until then it stays in Your saved cheats."
                    .into()
            }
            Self::NotShown => {
                "Run it once without and once with the cheat, so both pictures can be kept.".into()
            }
            Self::Field(what) => format!("The {what} is missing or not usable."),
            Self::Unsupported(what) => {
                format!("This kind of cheat ({what}) cannot be an exhibit yet.")
            }
            Self::Core => "EmuWiz cannot open this emulator core from the Museum.".into(),
        }
    }
}

fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.chars().all(|c| c.is_ascii_hexdigit())
}

fn plain(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && text.chars().count() <= MAX_TEXT
        && !text.chars().any(|c| c.is_control() && c != '\n')
}

/// A bare picture name, as in the published list.
fn picture(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.is_empty()
        && name.len() <= 120
        && !name.contains(['/', '\\'])
        && !name.starts_with('.')
        && !name.chars().any(char::is_control)
        && [".png", ".jpg", ".jpeg"].iter().any(|e| lower.ends_with(e))
}

/// The Museum room a category belongs in.
fn section_of(category: &str) -> &'static str {
    match category {
        "developer-menu" => "Developer Secrets",
        "level-select" | "unused-level" => "Lost Levels",
        _ => "Easter Eggs",
    }
}

/// Turns a confirmed, shown cheat into a Museum entry; refuses anything else.
pub fn exhibit_from_export(export: &CheatExport) -> Result<KnownDiscovery, ExhibitRefusal> {
    if export.version != 1 {
        return Err(ExhibitRefusal::Version(export.version));
    }
    if export.stage != BEHAVIOUR_VERIFIED {
        return Err(ExhibitRefusal::NotConfirmed(export.stage));
    }
    let run = export
        .verified_with
        .as_ref()
        .ok_or(ExhibitRefusal::NotShown)?;
    if !picture(&run.control_png) || !picture(&run.code_png) || run.control_png == run.code_png {
        return Err(ExhibitRefusal::NotShown);
    }
    if !is_hex(&run.core_sha256, 64) || run.core_sha256 != export.core_sha256 {
        return Err(ExhibitRefusal::Field("emulator core fingerprint"));
    }
    for (text, what) in [
        (&export.system, "system"),
        (&export.game, "game name"),
        (&export.short_title, "title"),
        (&export.unlocks, "description"),
        (&export.emulator, "emulator"),
        (&run.script, "script"),
    ] {
        if !plain(text) {
            return Err(ExhibitRefusal::Field(what));
        }
    }
    if !is_hex(&export.rom_sha1, 40) {
        return Err(ExhibitRefusal::Field("game fingerprint"));
    }
    if !export.rom_member_sha1.is_empty() && !is_hex(&export.rom_member_sha1, 40) {
        return Err(ExhibitRefusal::Field("game fingerprint inside the zip"));
    }
    if !is_hex(&export.core_sha256, 64) {
        return Err(ExhibitRefusal::Field("emulator core fingerprint"));
    }
    if export.steps.is_empty()
        || export.steps.len() > MAX_STEPS
        || export.steps.iter().any(|step| !plain(step))
    {
        return Err(ExhibitRefusal::Field("steps"));
    }
    let code = export.code.trim();
    if code.is_empty() && export.memory.is_empty() {
        return Err(ExhibitRefusal::Field("cheat"));
    }
    if export.memory.len() > MAX_WRITES {
        return Err(ExhibitRefusal::Field("memory writes"));
    }
    for write in &export.memory {
        if !["u8", "u16le", "u16be", "u32le", "u32be"].contains(&write.ty.as_str()) {
            return Err(ExhibitRefusal::Unsupported(write.ty.clone()));
        }
        if !["set-once", "freeze"].contains(&write.kind.as_str()) || !plain(&write.region) {
            return Err(ExhibitRefusal::Field("memory write"));
        }
    }
    let rom_sha1 = export.rom_sha1.to_ascii_lowercase();
    // Memory writes Explore can apply by itself (a held value on a core it knows).
    let writes: Vec<super::launch_memory::LaunchMemory> = serde_json::from_value(
        serde_json::to_value(
            export
                .memory
                .iter()
                .map(|w| {
                    serde_json::json!({
                        "region": w.region, "address": w.address, "ty": w.ty,
                        "value": w.value, "kind": w.kind,
                    })
                })
                .collect::<Vec<_>>(),
        )
        .map_err(|_| ExhibitRefusal::Field("memory writes"))?,
    )
    .map_err(|_| ExhibitRefusal::Field("memory writes"))?;
    let by_memory = code.is_empty()
        && !writes.is_empty()
        && super::launch_memory::memory_support(&export.core, &writes).is_ok();
    // The exact game and the exact core, so a button only ever opens what was shown.
    let mut launch_json = serde_json::json!({
        "core": export.core,
        "core_sha256": export.core_sha256.to_ascii_lowercase(),
        "rom_sha1": rom_sha1,
        "verified_with": export.emulator,
        "steps": export.steps,
        "cheat_after_boot": export.code_applied != "power-on",
    });
    if by_memory {
        launch_json["memory"] = serde_json::json!(
            export
                .memory
                .iter()
                .map(|w| serde_json::json!({
                    "region": w.region, "address": w.address, "ty": w.ty,
                    "value": w.value, "kind": w.kind,
                }))
                .collect::<Vec<_>>()
        );
    }
    let launch: KnownLaunch =
        serde_json::from_value(launch_json.clone()).map_err(|_| ExhibitRefusal::Core)?;
    launch.validate().map_err(|_| ExhibitRefusal::Core)?;
    // A cheat string can be launched, and so can memory writes Explore knows how to
    // apply; any other memory write is kept in `text` and opens from the Cheat Finder.
    let button = !code.is_empty() || by_memory;
    let mut text = String::new();
    if !export.restore.trim().is_empty() {
        text.push_str(&format!("To undo: {}\n", export.restore.trim()));
    }
    if !button {
        text.push_str("This cheat is made of memory writes; it opens from the Cheat Finder.\n");
    }
    text.push_str("Found by you with the Cheat Finder.");
    let id = {
        let key = format!(
            "user|{}|{}|{}|{}",
            export.rom_sha1,
            export.core_sha256,
            code,
            export
                .memory
                .iter()
                .map(|w| format!("{}:{}:{}:{}", w.region, w.address, w.ty, w.value))
                .collect::<Vec<_>>()
                .join(",")
        );
        crate::folder_platform_check::sha1_hex(key.as_bytes())[..12].to_string()
    };
    let mut entry = serde_json::json!({
        "id": id,
        "system": export.system,
        "game": export.game,
        "revision": export.revision,
        "sha1": rom_sha1,
        "title": export.short_title,
        "tier": "verified",
        "kind": if code.is_empty() { "memory" } else { "code" },
        "category": export.category,
        "section": section_of(&export.category),
        "unlocks": export.unlocks,
        "story": "",
        "text": text,
        "tested": format!("by you on this computer, with {}", export.emulator),
        "evidence": [run.control_png, run.code_png],
        "loading": "retroarch",
        "exploration": "verified",
        "verification": "retroarch_verified",
        "activation_kind": if !code.is_empty() {
            "cheat_code"
        } else if by_memory {
            "memory_write"
        } else {
            "manual_steps"
        },
        "explore": "play",
        "enabled_by_default": false,
    });
    if button {
        if !code.is_empty() {
            entry["native"] = serde_json::json!({"format": "retroarch_cht", "code": code});
        }
        entry["launch"] = launch_json;
    }
    serde_json::from_value(entry).map_err(|_| ExhibitRefusal::Field("entry"))
}

#[cfg(test)]
#[path = "user_exhibit_tests.rs"]
mod tests;

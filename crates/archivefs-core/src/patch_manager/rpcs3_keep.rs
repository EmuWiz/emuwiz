//! Keeping a PlayStation 3 cheat after RPCS3 restarts (CALIBURN 2026-12-22).
//!
//! The Cheat Finder changes a running game's memory; that is gone when the
//! game stops. To keep a cheat, EmuWiz writes an RPCS3 patch: one entry, named
//! [`KEPT_DESCRIPTION`], in a file of EmuWiz's own, plus its switch in
//! `patch_config.yml`. Everything here is pure: it takes the files' current
//! text and the emulator's state and returns the new text, or refuses. The
//! writing (staged, backed up, journalled) is the caller's.
//!
//! Rules this module enforces:
//! - **Seen before, not after.** [`keep_class`] says before the player tries
//!   whether a cheat can be kept: a static patch is applied when the program
//!   loads, so only an address inside the program image can be kept; a value
//!   in the heap has no stable address after a restart and is "only while the
//!   game is running".
//! - **Never a guessed hash.** [`ProgramHash`] can only be made from a hash
//!   read from the log of a session EmuWiz started itself.
//! - **Emulator closed.** Nothing is planned unless the emulator is confirmed
//!   closed.
//! - **Only ours.** The player's own patches and settings are never edited. If
//!   the config already has a block for this program, the keep is refused
//!   (merging into it is not built). Undo removes only what EmuWiz added and
//!   refuses if either file was changed since.
//! - **One version.** The entry belongs to one version of the game; see
//!   [`other_version_note`].
//!
//! Unproven until the live RPCS3 run (2026-12): that RPCS3 loads the file
//! named by [`KEPT_PATCH_FILE`] and that a program-image value comes back
//! after a restart.

use super::*;
use sha2::{Digest, Sha256};
use std::result::Result;

/// The patch entry EmuWiz writes; the player sees this name in RPCS3.
pub const KEPT_DESCRIPTION: &str = "EmuWiz kept cheats";
/// Where the entry goes, relative to the RPCS3 config folder, for a title.
pub fn kept_patch_file(title_id: &str) -> String {
    format!("patches/EmuWiz-{title_id}.yml")
}
pub const KEPT_PATCH_FILE: &str = "patches/EmuWiz-<TITLEID>.yml";
const CONFIG_FILE: &str = "patch_config.yml";

/// The program image as the work session allows it (see `cheat_finder::write`).
const IMAGE: std::ops::Range<u32> = 0x1_0000..0x1000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeepClass {
    /// Inside the program image: a patch can bring it back after a restart.
    AfterRestart,
    /// Anywhere else (the heap): only while the game is running.
    SessionOnly,
}

/// Whether a cheat at `address` (`width` bytes) can be kept.
pub fn keep_class(address: u32, width: u8) -> KeepClass {
    let end = address.checked_add(u32::from(width));
    if matches!(width, 1 | 2 | 4)
        && address % u32::from(width) == 0
        && IMAGE.contains(&address)
        && end.is_some_and(|e| e <= IMAGE.end)
    {
        KeepClass::AfterRestart
    } else {
        KeepClass::SessionOnly
    }
}

/// What the player is told before trying to keep it.
pub fn keep_notice(class: KeepClass) -> &'static str {
    match class {
        KeepClass::AfterRestart => {
            "This value is in the game's program data, so EmuWiz can try to keep it for the next start. It counts as kept only once EmuWiz has seen it work after a restart."
        }
        KeepClass::SessionOnly => {
            "This one can only be used while the game is running. The game keeps this value in memory it sets up as it plays, so it cannot be kept for the next start."
        }
    }
}

/// What the player is told when the kept cheat belongs to another version.
pub fn other_version_note(kept_for: &str, game_is: &str) -> Option<String> {
    (kept_for != game_is && kept_for != "All").then(|| {
        format!(
            "This cheat was kept for version {kept_for} of the game; this is version {game_is}, so it does nothing here."
        )
    })
}

/// RPCS3's name for one version of a program, `PPU-` and 40 hex digits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramHash(String);

impl ProgramHash {
    /// Only a hash read from the log of a session EmuWiz started itself is
    /// accepted; anything else is a guess and is refused.
    pub fn from_own_session(
        hash: &str,
        session_started_by_emuwiz: bool,
    ) -> Result<Self, KeepError> {
        if !session_started_by_emuwiz {
            return Err(KeepError::NoHash(
                "the program's hash is read only from a game EmuWiz started itself".into(),
            ));
        }
        let ok = hash
            .strip_prefix("PPU-")
            .is_some_and(|h| h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()));
        if !ok {
            return Err(KeepError::NoHash("that is not a program hash".into()));
        }
        Ok(Self(hash.to_ascii_lowercase().replacen("ppu-", "PPU-", 1)))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmulatorState {
    Closed,
    Running,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeepError {
    /// Not closed (or not known to be): nothing is planned.
    EmulatorNotClosed(&'static str),
    NoHash(String),
    SessionOnly,
    Invalid(String),
    /// The player's own file is in the way; nothing is edited.
    Refused(String),
}

impl std::fmt::Display for KeepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmulatorNotClosed(s) => f.write_str(s),
            Self::Refused(s) | Self::Invalid(s) | Self::NoHash(s) => f.write_str(s),
            Self::SessionOnly => f.write_str(keep_notice(KeepClass::SessionOnly)),
        }
    }
}

fn need_closed(state: EmulatorState) -> Result<(), KeepError> {
    match state {
        EmulatorState::Closed => Ok(()),
        EmulatorState::Running => Err(KeepError::EmulatorNotClosed(
            "Close RPCS3 first: it would overwrite or ignore changes made while it runs.",
        )),
        EmulatorState::Unknown => Err(KeepError::EmulatorNotClosed(
            "EmuWiz cannot tell whether RPCS3 is closed, so it changes nothing.",
        )),
    }
}

/// One cheat to keep.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptCheat {
    pub hash: ProgramHash,
    pub title_id: String,
    /// The game's version (`01.00`), from its PARAM.SFO.
    pub app_version: String,
    pub address: u32,
    pub width: u8,
    pub value: u32,
}

fn operation(c: &KeptCheat) -> Result<Rpcs3PatchOperation, KeepError> {
    let (kind, max) = match c.width {
        1 => ("byte", u32::from(u8::MAX)),
        2 => ("be16", u32::from(u16::MAX)),
        4 => ("be32", u32::MAX),
        _ => return Err(KeepError::Invalid("only 8, 16 and 32 bit values".into())),
    };
    if c.value > max {
        return Err(KeepError::Invalid("the value does not fit".into()));
    }
    Ok(Rpcs3PatchOperation {
        kind: kind.into(),
        offset: format!("{:#010x}", c.address),
        value: format!("{:#0w$x}", c.value, w = 2 + 2 * usize::from(c.width)),
        understood: true,
    })
}

fn entry(c: &KeptCheat, operations: Vec<Rpcs3PatchOperation>) -> Rpcs3PatchEntryDefinition {
    Rpcs3PatchEntryDefinition {
        description: KEPT_DESCRIPTION.into(),
        title: Some(c.title_id.clone()),
        title_id: Some(c.title_id.clone()),
        versions: vec![c.app_version.clone()],
        patch_version: None,
        group: None,
        operations,
        opaque: false,
    }
}

fn file(c: &KeptCheat, operations: Vec<Rpcs3PatchOperation>) -> Rpcs3PatchFile {
    Rpcs3PatchFile {
        version: RPCS3_PATCH_ENGINE_VERSION.into(),
        groups: vec![Rpcs3PatchGroup {
            hash: c.hash.as_str().into(),
            entries: vec![entry(c, operations)],
        }],
    }
}

pub fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What was written, kept so Undo can take back exactly that.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeepRecord {
    pub title_id: String,
    pub hash: String,
    pub app_version: String,
    /// Relative to the RPCS3 config folder.
    pub patch_file: String,
    pub patch_sha256: String,
    /// The exact text added to `patch_config.yml`; None if it was already ours.
    pub config_block: Option<String>,
    /// `patch_config.yml` did not exist and was created whole.
    pub config_created: bool,
    pub addresses: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeepPlan {
    pub patch_file: String,
    pub patch_bytes: Vec<u8>,
    pub config_file: &'static str,
    pub config_bytes: Vec<u8>,
    pub record: KeepRecord,
}

/// Plans keeping `cheat`. `ours` is the current text of EmuWiz's own patch
/// file for the title (None if absent); `config` the current `patch_config.yml`.
pub fn plan_keep(
    state: EmulatorState,
    cheat: &KeptCheat,
    ours: Option<&[u8]>,
    config: Option<&[u8]>,
    previous: Option<&KeepRecord>,
) -> Result<KeepPlan, KeepError> {
    need_closed(state)?;
    if keep_class(cheat.address, cheat.width) != KeepClass::AfterRestart {
        return Err(KeepError::SessionOnly);
    }
    let mut operations = Vec::new();
    match ours {
        Some(bytes) => {
            // Only a file EmuWiz wrote and nobody changed is added to.
            let known = previous.is_some_and(|p| p.patch_sha256 == digest(bytes));
            if !known {
                return Err(KeepError::Refused(
                    "EmuWiz's patch file was changed or is not one EmuWiz wrote; it is left alone."
                        .into(),
                ));
            }
            let parsed = parse_rpcs3_patch_yaml(bytes).map_err(|i| {
                KeepError::Refused(format!("EmuWiz's patch file cannot be read: {}", i.message))
            })?;
            let group = parsed
                .groups
                .first()
                .filter(|g| g.hash == cheat.hash.as_str());
            let existing = group.and_then(|g| g.entries.first());
            let Some(existing) = existing.filter(|e| {
                e.description == KEPT_DESCRIPTION && e.versions == [cheat.app_version.clone()]
            }) else {
                return Err(KeepError::Refused(
                    "EmuWiz's patch file is for another program or version; it is left alone."
                        .into(),
                ));
            };
            operations = existing.operations.clone();
        }
        None => {}
    }
    let op = operation(cheat)?;
    // Replacing a cheat at the same address keeps one value per address.
    operations.retain(|o| o.offset != op.offset);
    operations.push(op);
    let new_file = file(cheat, operations);
    let patch_bytes = render_rpcs3_patch_yaml(&new_file);
    inspect_rpcs3_patch_subset(&patch_bytes).map_err(|e| KeepError::Invalid(format!("{e:?}")))?;

    let block = render_rpcs3_patch_activation_config(
        cheat.hash.as_str(),
        &new_file.groups[0].entries[0],
        &cheat.title_id,
        &cheat.app_version,
        Rpcs3PatchState::Enabled,
    )
    .map_err(|e| KeepError::Invalid(format!("{e:?}")))?;
    let block = String::from_utf8(block).expect("rendered text");
    let (config_bytes, added, created) = match (config, previous) {
        (None, _) => (block.clone().into_bytes(), Some(block), true),
        (Some(text), Some(p)) if p.config_block.is_some() || p.config_created => {
            // Already ours from an earlier keep: unchanged.
            let _ = text;
            (text.to_vec(), p.config_block.clone(), p.config_created)
        }
        (Some(text), _) => {
            let existing = String::from_utf8_lossy(text);
            if existing.contains(cheat.hash.as_str()) {
                return Err(KeepError::Refused(
                    "RPCS3's settings already have entries for this program; EmuWiz does not edit them.".into(),
                ));
            }
            let mut out = text.to_vec();
            if !out.ends_with(b"\n") && !out.is_empty() {
                out.push(b'\n');
            }
            out.extend_from_slice(block.as_bytes());
            (out, Some(block), false)
        }
    };
    let mut addresses = previous.map(|p| p.addresses.clone()).unwrap_or_default();
    addresses.retain(|a| *a != cheat.address);
    addresses.push(cheat.address);
    Ok(KeepPlan {
        patch_file: kept_patch_file(&cheat.title_id),
        record: KeepRecord {
            title_id: cheat.title_id.clone(),
            hash: cheat.hash.as_str().into(),
            app_version: cheat.app_version.clone(),
            patch_file: kept_patch_file(&cheat.title_id),
            patch_sha256: digest(&patch_bytes),
            config_block: added,
            config_created: created,
            addresses,
        },
        patch_bytes,
        config_file: CONFIG_FILE,
        config_bytes,
    })
}

/// What Undo does to the two files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoPlan {
    /// None: delete EmuWiz's patch file (no cheats left).
    pub patch_bytes: Option<Vec<u8>>,
    /// None: delete `patch_config.yml` (EmuWiz created it and nothing else is in it).
    pub config_bytes: Option<Vec<u8>>,
    pub record: Option<KeepRecord>,
}

/// Plans taking back the cheat at `address`. Refuses unless the emulator is
/// closed and both files are exactly as EmuWiz left them.
pub fn plan_undo(
    state: EmulatorState,
    record: &KeepRecord,
    address: u32,
    patch: &[u8],
    config: &[u8],
) -> Result<UndoPlan, KeepError> {
    need_closed(state)?;
    if digest(patch) != record.patch_sha256 {
        return Err(KeepError::Refused(
            "EmuWiz's patch file was changed since EmuWiz wrote it, so EmuWiz does not touch it."
                .into(),
        ));
    }
    if !record.addresses.contains(&address) {
        return Err(KeepError::Refused(
            "EmuWiz did not keep a cheat at that address.".into(),
        ));
    }
    let parsed = parse_rpcs3_patch_yaml(patch).map_err(|i| {
        KeepError::Refused(format!("EmuWiz's patch file cannot be read: {}", i.message))
    })?;
    let group = parsed
        .groups
        .first()
        .ok_or_else(|| KeepError::Refused("nothing to take back".into()))?;
    let mut kept = group
        .entries
        .first()
        .cloned()
        .ok_or_else(|| KeepError::Refused("nothing to take back".into()))?;
    let offset = format!("{address:#010x}");
    let before = kept.operations.len();
    kept.operations.retain(|o| o.offset != offset);
    if kept.operations.len() == before {
        return Err(KeepError::Refused(
            "EmuWiz did not keep a cheat at that address.".into(),
        ));
    }
    if kept.operations.is_empty() {
        // The last one: take EmuWiz's additions out of both files.
        let config_text = String::from_utf8_lossy(config).into_owned();
        let config_bytes = match &record.config_block {
            None => Some(config.to_vec()),
            Some(block) if record.config_created => {
                if config_text == *block {
                    None
                } else {
                    return Err(KeepError::Refused("RPCS3's settings were changed since EmuWiz wrote them, so EmuWiz does not touch them.".into()));
                }
            }
            Some(block) => match config_text.matches(block.as_str()).count() {
                1 => Some(config_text.replacen(block.as_str(), "", 1).into_bytes()),
                _ => {
                    return Err(KeepError::Refused("RPCS3's settings were changed since EmuWiz wrote them, so EmuWiz does not touch them.".into()));
                }
            },
        };
        return Ok(UndoPlan {
            patch_bytes: None,
            config_bytes,
            record: None,
        });
    }
    let mut next_record = record.clone();
    let patch_file = Rpcs3PatchFile {
        version: parsed.version.clone(),
        groups: vec![Rpcs3PatchGroup {
            hash: group.hash.clone(),
            entries: vec![kept],
        }],
    };
    let bytes = render_rpcs3_patch_yaml(&patch_file);
    next_record.patch_sha256 = digest(&bytes);
    next_record.addresses.retain(|a| *a != address);
    Ok(UndoPlan {
        patch_bytes: Some(bytes),
        config_bytes: Some(config.to_vec()),
        record: Some(next_record),
    })
}

#[cfg(test)]
mod tests;

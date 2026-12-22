//! Phase 2 W2: the custom cheat store (design rev 3 §9.2, D1 journaled file
//! store). Saved cheats are records only: nothing here writes to a game, and
//! nothing applies a saved cheat by itself (owner 2026-11-27).
//!
//! Layout, under `<EmuWiz data dir>/cheat-workshop/` (0700, real folders,
//! links never followed):
//! - `games/<content-sha256>.json`: one versioned file per game, with a
//!   SHA-256 over its canonical form (keys sorted, no whitespace, the
//!   `checksum` field left out). At most [`MAX_CHEATS`] cheats and
//!   [`MAX_FILE_BYTES`] bytes. A file failing its checks is never used and
//!   is reported, never repaired.
//! - `journal/<time>-<id>-<op>.json` and its `…-done` / `…-abandoned`
//!   marker: every update writes the journal first (old and new content and
//!   hashes, fsynced), then a `create_new` temp file, then renames it over
//!   the target, then marks the entry done.
//! - `.lock`: one writer at a time (`flock(LOCK_EX | LOCK_NB)`), released
//!   by the kernel when the holder exits.
//!
//! W5 (§9.2 B5): rename, delete and the verification of an imported cheat
//! go through the same journaled update; export writes a standalone
//! checksummed file; import validates everything and stores cheats at
//! stage 1 ("imported, not verified here"), never enabled.
//!
//! The recovery pass runs under the lock when the store opens and again
//! before every change (another window may have been stopped part way): an
//! incomplete entry whose new hash is the current file is marked done; one
//! whose old hash is the current file is marked abandoned; its temp file
//! (named in the entry) is removed only then. Anything else makes the store
//! read-only, with the reason.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};

use super::core_ram;

pub const FORMAT: &str = "emuwiz-cheat-workshop";
/// Design rev 3 §9.3 (owner 2026-11-28): shown, and nothing is written, when
/// a saved cheat's core fingerprint is not the running core's.
pub const NOT_OFFERED: &str = "Recorded for a different emulator version; not offered.";

/// §9.3: core builds MEASURED to keep the same memory layout, as groups of
/// core-file SHA-256 (hex). A cheat recorded with one build is offered with
/// another only when both are in one group. Entries are added only from a
/// measurement, in code, never inferred; none is recorded yet.
pub const MEASURED_COMPATIBLE_CORES: &[&[&str]] = &[];

/// §9.3: may a cheat recorded with core `saved` be offered while `running`
/// runs? Exact match, or both in one measured group. A missing or malformed
/// fingerprint on either side is never offered. The saved value is only
/// read, never rewritten.
pub fn core_compatible(saved: &str, running: Option<&str>) -> bool {
    core_compatible_in(saved, running, MEASURED_COMPATIBLE_CORES)
}

fn core_compatible_in(saved: &str, running: Option<&str>, measured: &[&[&str]]) -> bool {
    let fingerprint = |h: &str| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit());
    let Some(running) = running else {
        return false;
    };
    if !fingerprint(saved) || !fingerprint(running) {
        return false;
    }
    saved.eq_ignore_ascii_case(running)
        || measured.iter().any(|group| {
            group.iter().any(|g| g.eq_ignore_ascii_case(saved))
                && group.iter().any(|g| g.eq_ignore_ascii_case(running))
        })
}

/// W5: a standalone export file.
pub const EXPORT_FORMAT: &str = "emuwiz-cheat-export";
pub const VERSION: u64 = 1;
/// O3: at most 64 cheats per game.
pub const MAX_CHEATS: usize = 64;
/// O3: at most 256 KiB per game file.
pub const MAX_FILE_BYTES: u64 = 256 * 1024;
/// The longest cheat name, in bytes.
pub const MAX_NAME_BYTES: usize = 48;
/// Stage B: the longest description, in bytes.
pub const MAX_DESCRIPTION_BYTES: usize = 512;
/// Stage B: a whole-collection backup file.
pub const COLLECTION_FORMAT: &str = "emuwiz-cheat-collection";
/// Stage B: the largest backup file read or written.
pub const MAX_COLLECTION_BYTES: u64 = 32 * 1024 * 1024;
/// Stage B: the most games one backup holds.
pub const MAX_COLLECTION_GAMES: usize = 20_000;
/// Stage B: the evidence of a cheat whose value or kind was changed here.
pub const EDITED_PREFIX: &str = "Changed here from";
/// W5: the longest evidence text accepted from a file, in bytes.
pub const MAX_EVIDENCE_BYTES: usize = 1024;
/// The longest carried evidence: that text behind its "stage N: ".
const MAX_CARRIED_BYTES: usize = MAX_EVIDENCE_BYTES + "stage N: ".len();
/// A journal entry holds both sides of a game file as JSON text, which at
/// most doubles each (quotes, backslashes and line ends), and a few names.
const MAX_JOURNAL_BYTES: u64 = 4 * MAX_FILE_BYTES + 64 * 1024;
/// W6 (F-w6-reverify): at most this many other core builds one cheat was
/// re-verified on.
pub const MAX_CORE_RECORDS: usize = 4;

/// W6: one cheat re-verified here on another core build: that build's
/// fingerprint and what was seen. For this cheat only; the cheat's own
/// recorded core and evidence stay as they were.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreRecord {
    pub core_sha256: String,
    pub evidence: String,
    pub at: u64,
}

fn is_fingerprint(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())
}

/// What a saved cheat belongs to: the content file's identity, never a
/// path or database row (a basename is kept only as a hint).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameKey {
    pub sha256: [u8; 32],
    pub crc32: u32,
    pub size: u64,
    pub basename_hint: String,
}

impl GameKey {
    /// Reads `content` once (read only) for its SHA-256, CRC32 and size.
    pub fn of_file(content: &Path) -> Result<Self, String> {
        let mut f =
            File::open(content).map_err(|e| format!("the game file could not be read: {e}"))?;
        let mut sha = Sha256::new();
        let mut crc = flate2::Crc::new();
        let mut size = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("the game file could not be read: {e}"))?;
            if n == 0 {
                break;
            }
            sha.update(&buf[..n]);
            crc.update(&buf[..n]);
            size += n as u64;
        }
        Ok(Self {
            sha256: sha.finalize().into(),
            crc32: crc.sum(),
            size,
            basename_hint: content
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        })
    }

    /// CALIBURN: a disc game keyed by its own identity
    /// ([`super::disc_key`]), never by hashing the whole image. `crc32` is 0
    /// (no whole-file CRC is read); `size` is the file's size.
    pub fn of_disc(content: &Path, key: &super::disc_key::DiscKey) -> Result<Self, String> {
        let size = std::fs::metadata(content)
            .map_err(|e| format!("the game file could not be read: {e}"))?
            .len();
        Ok(Self {
            sha256: key.sha256(),
            crc32: 0,
            size,
            basename_hint: content
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        })
    }

    pub fn sha_hex(&self) -> String {
        hex(&self.sha256)
    }

    fn to_json(&self) -> Json {
        json!({
            "sha256": self.sha_hex(),
            "crc32": format!("{:08x}", self.crc32),
            "size": self.size,
            "basename_hint": self.basename_hint,
        })
    }
}

/// How far a cheat was proved (design §8). A memory write that read back is
/// stage 2 and is labelled by what it does in memory; only the person's
/// explicit "yes, the game changed" makes it stage 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// W5: imported from a file, not verified here. Only a write here and
    /// the person's explicit Yes move it on.
    Imported = 1,
    WriteTested = 2,
    BehaviourVerified = 3,
}

/// A cheat written once when applied (W2).
pub const KIND_SET_ONCE: &str = "set-once";
/// A cheat held while the session runs, once applied (W3).
pub const KIND_FREEZE: &str = "freeze";

/// One saved cheat. `enabled` (Stage B) puts it in this game's cheat
/// profile: it is used when the person presses Play with cheats on, never
/// otherwise. A new, imported or changed cheat is off; only a cheat the
/// person saw working can be turned on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedCheat {
    /// Random 128-bit id, as 32 hex digits.
    pub id: String,
    pub name: String,
    /// Stage B: the person's own note (may be empty). Stored only when not
    /// empty, so older files keep their bytes.
    pub description: String,
    pub stage: Stage,
    /// What was seen, in words (for people).
    pub evidence: String,
    pub profile: String,
    pub region: String,
    pub address: u32,
    /// `u8` or `u16le`.
    pub ty: String,
    pub value: u32,
    /// [`KIND_SET_ONCE`] or [`KIND_FREEZE`].
    pub kind: String,
    pub enabled: bool,
    /// The core file's SHA-256 when it was saved, hex.
    pub core_sha256: String,
    pub saved_at: u64,
    /// W5: for an imported cheat, what the file claimed (stage and
    /// evidence), kept read-only for display; never trusted.
    pub carried: Option<String>,
    /// W6: other core builds this cheat was re-verified on here (oldest
    /// first). Stored as `verified_on_cores` only when present, so older
    /// files keep their bytes.
    pub also_verified: Vec<CoreRecord>,
    /// CALIBURN: the further changes of a cheat that makes several (a
    /// multi-line published code), applied, verified, enabled, exported and
    /// deleted together with the first (`address`/`ty`/`value`). Stored as
    /// `operations` only when present, so other files keep their bytes.
    pub more: Vec<Op>,
}

/// CALIBURN: one further change of a multi-change cheat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub address: u32,
    /// `u8`, `u16le`, `u16be`, `u32le` or `u32be`.
    pub ty: String,
    pub value: u32,
}

/// At most this many changes in one cheat (the first and `more`).
pub const MAX_OPS: usize = 32;

/// The width in bytes of a stored value type, if it is known.
pub fn type_width(ty: &str) -> Option<u32> {
    match ty {
        "u8" => Some(1),
        "u16le" | "u16be" => Some(2),
        "u32le" | "u32be" => Some(4),
        _ => None,
    }
}

impl SavedCheat {
    /// Every change this cheat makes, the first one first.
    pub fn ops(&self) -> Vec<Op> {
        let mut all = vec![Op {
            address: self.address,
            ty: self.ty.clone(),
            value: self.value,
        }];
        all.extend(self.more.iter().cloned());
        all
    }

    /// §9.3 + W6: offered with the running core: the core it was recorded
    /// with (or a measured-compatible one), or a core THIS cheat was
    /// re-verified on here. Never another cheat's record.
    pub fn verified_for(&self, running: Option<&str>) -> bool {
        core_compatible(&self.core_sha256, running)
            || running.is_some_and(|r| {
                is_fingerprint(r)
                    && self
                        .also_verified
                        .iter()
                        .any(|c| c.core_sha256.eq_ignore_ascii_case(r))
            })
    }

    /// Stage B: its value or kind was changed here and not tried since.
    pub fn edited(&self) -> bool {
        self.stage == Stage::Imported && self.evidence.starts_with(EDITED_PREFIX)
    }

    pub fn new_id() -> Result<String, String> {
        let mut b = [0u8; 16];
        // SAFETY: getrandom(2) into a buffer we own, of its length.
        let n = unsafe { libc::getrandom(b.as_mut_ptr().cast(), b.len(), 0) };
        if n != b.len() as isize {
            return Err("no random id could be made".into());
        }
        Ok(hex(&b))
    }

    /// "Sets 0x85cc to 2" for stage 2; the name only becomes a behaviour
    /// label once the person confirmed it.
    pub fn memory_label(&self) -> String {
        if !self.more.is_empty() {
            let list: Vec<String> = self
                .ops()
                .iter()
                .map(|o| format!("{:#06x} to {}", o.address, o.value))
                .collect();
            let verb = if self.kind == KIND_FREEZE {
                "Holds"
            } else {
                "Sets"
            };
            return format!("{verb} {} places together: {}", list.len(), list.join(", "));
        }
        if self.kind == KIND_FREEZE {
            format!("Holds {:#06x} at {}", self.address, self.value)
        } else {
            format!("Sets {:#06x} to {}", self.address, self.value)
        }
    }

    fn to_json(&self) -> Json {
        let mut v = json!({
            "id": self.id,
            "name": self.name,
            "stage": self.stage as u8,
            "evidence": self.evidence,
            "profile": self.profile,
            "region": self.region,
            "address": self.address,
            "type": self.ty,
            "value": self.value,
            "kind": self.kind,
            "enabled": self.enabled,
            "core_sha256": self.core_sha256,
            "saved_at": self.saved_at,
        });
        if !self.description.is_empty() {
            v["description"] = json!(self.description);
        }
        // Only when present, so files saved before W5 keep their bytes.
        if let Some(c) = &self.carried {
            v["carried_evidence"] = json!(c);
        }
        if !self.more.is_empty() {
            v["operations"] = json!(
                self.more
                    .iter()
                    .map(|o| json!({"address": o.address, "type": o.ty, "value": o.value}))
                    .collect::<Vec<_>>()
            );
        }
        if !self.also_verified.is_empty() {
            v["verified_on_cores"] = json!(
                self.also_verified
                    .iter()
                    .map(
                        |c| json!({"core_sha256": c.core_sha256, "evidence": c.evidence,
                                    "at": c.at})
                    )
                    .collect::<Vec<_>>()
            );
        }
        v
    }

    /// Words for the stage, for people.
    pub fn stage_words(&self) -> &'static str {
        match self.stage {
            Stage::Imported if self.edited() => "changed, not verified yet",
            Stage::Imported => "imported, not verified here",
            Stage::WriteTested => "memory effect only",
            Stage::BehaviourVerified => {
                if self.kind == KIND_FREEZE {
                    "seen to stay fixed in the game"
                } else {
                    "seen to change the game"
                }
            }
        }
    }

    fn from_json(v: &Json) -> Result<Self, String> {
        let s = |k: &str| {
            v[k].as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("cheat field {k} is missing"))
        };
        let n = |k: &str| {
            v[k].as_u64()
                .ok_or_else(|| format!("cheat field {k} is missing"))
        };
        let id = s("id")?;
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("a cheat id is not 32 hex digits".into());
        }
        let name = s("name")?;
        check_name(&name)?;
        let description = match &v["description"] {
            Json::Null => String::new(),
            Json::String(d) => {
                check_description(d)?;
                d.clone()
            }
            _ => return Err("cheat field description is not valid".into()),
        };
        let stage = match n("stage")? {
            1 => Stage::Imported,
            2 => Stage::WriteTested,
            3 => Stage::BehaviourVerified,
            other => return Err(format!("cheat stage {other} is not known")),
        };
        let ty = s("type")?;
        let value = n("value")?;
        fits(&ty, value)?;
        let address = n("address")?;
        let profile = s("profile")?;
        // A RetroArch work-RAM cheat must lie where its machine may be
        // written; every other machine has 16-bit addresses.
        let in_range = |address: u64, ty: &str| {
            let width = u64::from(type_width(ty).unwrap_or(1));
            match core_ram::binding(&profile) {
                // A RetroArch work-RAM value is one aligned run (CALIBURN).
                Some(b) => {
                    let span = b.proved_span();
                    address >= u64::from(span.start)
                        && address.saturating_add(width) <= span.end
                        && address.is_multiple_of(width)
                }
                // A standalone emulator whose machine is larger than 16
                // bits (PCSX2, xemu): the cheat lies where that machine may
                // be written, one aligned run. Machines with 16-bit
                // addresses keep the rule their saved cheats were made under.
                None if super::write::write_allowlist(&profile)
                    .iter()
                    .any(|span| span.end > 0x1_0000) =>
                {
                    super::write::write_allowlist(&profile).iter().any(|span| {
                        address >= u64::from(span.start)
                            && address.saturating_add(width) <= span.end
                    }) && address.is_multiple_of(width)
                }
                None => address.saturating_add(width) <= 0x1_0000,
            }
        };
        if !in_range(address, &ty) {
            return Err("a cheat address is out of range".into());
        }
        let more: Vec<Op> = match &v["operations"] {
            Json::Null => Vec::new(),
            Json::Array(rows) if !rows.is_empty() && rows.len() < MAX_OPS => rows
                .iter()
                .map(|r| {
                    let (Some(a), Some(t), Some(val)) = (
                        r["address"].as_u64(),
                        r["type"].as_str(),
                        r["value"].as_u64(),
                    ) else {
                        return Err("cheat field operations is not valid".to_string());
                    };
                    fits(t, val)?;
                    if !in_range(a, t) {
                        return Err("a cheat address is out of range".to_string());
                    }
                    Ok(Op {
                        address: a as u32,
                        ty: t.to_string(),
                        value: val as u32,
                    })
                })
                .collect::<Result<_, _>>()?,
            _ => return Err("cheat field operations is not valid".into()),
        };
        // No two changes of one cheat touch the same byte.
        let mut spans: Vec<(u64, u64)> = std::iter::once((address, ty.as_str()))
            .chain(more.iter().map(|o| (u64::from(o.address), o.ty.as_str())))
            .map(|(a, t)| (a, a + u64::from(type_width(t).unwrap_or(1))))
            .collect();
        spans.sort_unstable();
        if spans.windows(2).any(|w| w[1].0 < w[0].1) {
            return Err("two changes of one cheat overlap".into());
        }
        let kind = s("kind")?;
        if kind != KIND_SET_ONCE && kind != KIND_FREEZE {
            return Err(format!("cheat kind {kind} is not known"));
        }
        let enabled = v["enabled"]
            .as_bool()
            .ok_or("cheat field enabled is missing")?;
        if enabled && stage != Stage::BehaviourVerified {
            return Err("a cheat not seen working cannot be on".into());
        }
        Ok(Self {
            id,
            name,
            description,
            stage,
            evidence: s("evidence")?,
            profile,
            region: s("region")?,
            address: address as u32,
            ty,
            value: value as u32,
            kind,
            enabled,
            core_sha256: s("core_sha256")?,
            saved_at: n("saved_at")?,
            carried: match &v["carried_evidence"] {
                Json::Null => None,
                Json::String(c) if c.len() <= MAX_CARRIED_BYTES => Some(c.clone()),
                _ => return Err("cheat field carried_evidence is not valid".into()),
            },
            also_verified: match &v["verified_on_cores"] {
                Json::Null => Vec::new(),
                Json::Array(rows) if rows.len() <= MAX_CORE_RECORDS => rows
                    .iter()
                    .map(
                        |r| match (&r["core_sha256"], &r["evidence"], r["at"].as_u64()) {
                            (Json::String(c), Json::String(e), Some(at))
                                if is_fingerprint(c) && e.len() <= MAX_EVIDENCE_BYTES =>
                            {
                                Ok(CoreRecord {
                                    core_sha256: c.clone(),
                                    evidence: e.clone(),
                                    at,
                                })
                            }
                            _ => Err("cheat field verified_on_cores is not valid".to_string()),
                        },
                    )
                    .collect::<Result<_, _>>()?,
                _ => return Err("cheat field verified_on_cores is not valid".into()),
            },
            more,
        })
    }
}

/// The value fits the stored type, and the type is known.
fn fits(ty: &str, value: u64) -> Result<(), String> {
    let max: u64 = match type_width(ty) {
        Some(1) => 0xff,
        Some(2) => 0xffff,
        Some(4) => 0xffff_ffff,
        _ => return Err(format!("cheat type {ty} is not known")),
    };
    if value > max {
        return Err("a cheat value does not fit its type".into());
    }
    Ok(())
}

/// A name people can read: 1 to [`MAX_NAME_BYTES`] bytes, no control
/// characters.
pub fn check_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("give the cheat a name".into());
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(format!("a cheat name is at most {MAX_NAME_BYTES} bytes"));
    }
    if name.chars().any(char::is_control) {
        return Err("a cheat name cannot hold control characters".into());
    }
    Ok(())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn sha_hex(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

/// Canonical JSON: object keys sorted, no insignificant whitespace.
/// Stage B: a description: up to [`MAX_DESCRIPTION_BYTES`] bytes, no
/// control characters other than line breaks.
pub fn check_description(d: &str) -> Result<(), String> {
    if d.len() > MAX_DESCRIPTION_BYTES {
        return Err(format!(
            "the description is longer than {MAX_DESCRIPTION_BYTES} bytes"
        ));
    }
    if d.chars().any(|c| c.is_control() && c != '\n') {
        return Err("the description has a control character".into());
    }
    Ok(())
}

/// Stage B: what an edit changes (`None`: leave as it is).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Edit {
    pub name: Option<String>,
    pub description: Option<String>,
    pub value: Option<u32>,
    pub kind: Option<String>,
}

/// Stage B: what a collection restore did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CollectionReport {
    /// The backup was made by this store (its seal checked): cheats keep
    /// how far they were proved. Otherwise they come in as imported.
    pub sealed: bool,
    pub games: usize,
    pub added: usize,
    pub skipped: usize,
    /// (game hint, cheat name, why).
    pub refused: Vec<(String, String, String)>,
}

/// HMAC-SHA256 (RFC 2104), for the backup seal.
fn hmac_sha256(key: &[u8; 32], msg: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    block[..32].copy_from_slice(key);
    let mut inner = Sha256::new();
    inner.update(block.map(|b| b ^ 0x36));
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(block.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// Compares two equal-length byte strings in time that does not depend on
/// where they differ.
fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn key_from_json(game: &Json) -> Result<GameKey, String> {
    let sha = game["sha256"].as_str().ok_or("a game has no sha256")?;
    let crc = game["crc32"].as_str().ok_or("a game has no crc32")?;
    let size = game["size"].as_u64().ok_or("a game has no size")?;
    let hint = game["basename_hint"].as_str().unwrap_or_default();
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("a game's sha256 is not 64 hex digits".into());
    }
    if hint.len() > 255 || hint.contains('/') || hint.chars().any(char::is_control) {
        return Err("a game's name hint is not valid".into());
    }
    let mut sha256 = [0u8; 32];
    for (i, b) in sha256.iter_mut().enumerate() {
        *b = u8::from_str_radix(&sha[2 * i..2 * i + 2], 16)
            .map_err(|_| "a game's sha256 is not hex".to_string())?;
    }
    Ok(GameKey {
        sha256,
        crc32: u32::from_str_radix(crc, 16).map_err(|_| "a game's crc32 is not hex")?,
        size,
        basename_hint: hint.to_string(),
    })
}

pub fn canonical(v: &Json) -> String {
    match v {
        Json::Object(map) => {
            let sorted: BTreeMap<&String, &Json> = map.iter().collect();
            let parts: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| format!("{}:{}", Json::String(k.clone()), canonical(v)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Json::Array(items) => {
            format!(
                "[{}]",
                items.iter().map(canonical).collect::<Vec<_>>().join(",")
            )
        }
        other => other.to_string(),
    }
}

/// The file text for a game's cheats, with its checksum.
fn render(key: &GameKey, cheats: &[SavedCheat]) -> String {
    let mut v = json!({
        "format": FORMAT,
        "version": VERSION,
        "game": key.to_json(),
        "cheats": cheats.iter().map(SavedCheat::to_json).collect::<Vec<_>>(),
    });
    let sum = sha_hex(canonical(&v).as_bytes());
    v["checksum"] = json!(sum);
    canonical(&v)
}

/// Checks a game file's text: format, version, checksum, bounds, game and
/// every field. Never repairs.
fn parse(key: &GameKey, text: &[u8]) -> Result<Vec<SavedCheat>, String> {
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err("the saved cheats file is larger than allowed".into());
    }
    let mut v: Json = serde_json::from_slice(text)
        .map_err(|_| "the saved cheats file is not valid JSON".to_string())?;
    let Some(map) = v.as_object_mut() else {
        return Err("the saved cheats file is not an object".into());
    };
    let Some(Json::String(sum)) = map.remove("checksum") else {
        return Err("the saved cheats file has no checksum".into());
    };
    if sha_hex(canonical(&v).as_bytes()) != sum {
        return Err("the saved cheats file failed its checksum".into());
    }
    if v["format"] != FORMAT || v["version"] != VERSION {
        return Err("the saved cheats file is of another format or version".into());
    }
    if v["game"]["sha256"] != key.sha_hex() {
        return Err("the saved cheats file belongs to another game".into());
    }
    let cheats = v["cheats"]
        .as_array()
        .ok_or("the saved cheats file has no cheat list")?;
    if cheats.len() > MAX_CHEATS {
        return Err("the saved cheats file holds more cheats than allowed".into());
    }
    cheats.iter().map(SavedCheat::from_json).collect()
}

/// W5: what an import did, by cheat name.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub added: Vec<String>,
    pub skipped: Vec<String>,
    pub refused: Vec<(String, String)>,
}

const NOTHING_ADDED: &str = "\u{0}nothing added";

/// Same cheat: every field that says what it does and how it was proved.
fn same_cheat(a: &SavedCheat, b: &SavedCheat) -> bool {
    let strip = |c: &SavedCheat| {
        let mut v = c.to_json();
        if let Some(m) = v.as_object_mut() {
            m.remove("enabled");
            m.remove("saved_at");
            m.remove("carried_evidence");
            // What this store learned on other cores is not the file's.
            m.remove("verified_on_cores");
        }
        v
    };
    a.id == b.id
        && (strip(a) == strip(b)
            // Imported here before (and maybe verified here since): the
            // same file's cheat, whatever this store has learned about it.
            || (a.carried.as_deref() == Some(&format!("stage {}: {}", b.stage as u8, b.evidence)) && {
                    let (mut x, mut y) = (strip(a), strip(b));
                    for v in [&mut x, &mut y] {
                        if let Some(m) = v.as_object_mut() {
                            m.remove("stage");
                            m.remove("evidence");
                        }
                    }
                    x == y
                }))
}

/// Checks an export file's text: bounds, checksum, format, version, this
/// game, every field. Never repairs.
fn parse_export(key: &GameKey, text: &[u8]) -> Result<Vec<SavedCheat>, String> {
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err("the file is larger than a cheat file may be".into());
    }
    let mut v: Json =
        serde_json::from_slice(text).map_err(|_| "the file is not a cheat file".to_string())?;
    let Some(map) = v.as_object_mut() else {
        return Err("the file is not a cheat file".into());
    };
    let Some(Json::String(sum)) = map.remove("checksum") else {
        return Err("the file has no checksum".into());
    };
    if sha_hex(canonical(&v).as_bytes()) != sum {
        return Err("the file failed its checksum (it was changed or damaged)".into());
    }
    if v["format"] != EXPORT_FORMAT || v["version"] != VERSION {
        return Err("the file is not an EmuWiz cheat export of a known version".into());
    }
    if v["game"]["sha256"] != key.sha_hex() {
        return Err(format!(
            "the file is for another game ({}), not this one; nothing was imported",
            v["game"]["basename_hint"].as_str().unwrap_or("unknown")
        ));
    }
    let cheats = v["cheats"].as_array().ok_or("the file has no cheat list")?;
    if cheats.is_empty() || cheats.len() > MAX_CHEATS {
        return Err(format!("the file must hold 1 to {MAX_CHEATS} cheats"));
    }
    cheats
        .iter()
        .map(|c| {
            let c = SavedCheat::from_json(c)?;
            if c.evidence.len() > MAX_EVIDENCE_BYTES
                || c.profile.len() > 64
                || c.region.len() > 64
                || c.core_sha256.len() > 64
            {
                return Err("a cheat in the file has a field longer than allowed".into());
            }
            Ok(c)
        })
        .collect()
}

/// W5 (owner 2026-11-28): the library folders recorded in the library
/// database at `database` (opened read-only; never created or changed). A
/// database that is missing or cannot be read is an error, so an export is
/// refused rather than assumed safe.
pub fn database_library_roots(database: &Path) -> Result<Vec<PathBuf>, String> {
    let why =
        |e: String| format!("the library's game folders could not be read from its database ({e})");
    let db = crate::Database::open_read_only(database).map_err(|e| why(e.to_string()))?;
    crate::database::organisation_paths::recorded_source_roots(&db).map_err(why)
}

/// W5 (owner 2026-11-28): every protected library folder: the configured
/// game folders and every folder the library database recorded. Fails
/// (and the export is refused) when either cannot be established.
pub fn protected_library_folders() -> Result<Vec<PathBuf>, String> {
    let mut roots = crate::recovery::storage::library_folders()?;
    let database = crate::database::default_database_path()
        .map_err(|e| format!("the library database could not be found ({e})"))?;
    roots.extend(database_library_roots(&database)?);
    Ok(roots)
}

/// W5: where an export goes when only a file name is given:
/// `<EmuWiz data dir>/cheat-exports`, beside the store (0700, a real folder).
pub fn default_export_dir(store_root: &Path) -> Result<PathBuf, String> {
    let dir = store_root
        .parent()
        .ok_or("the cheat store has no parent folder")?
        .join("cheat-exports");
    real_dir(&dir)?;
    Ok(dir)
}

/// W5 (owner 2026-11-28): the one rule for where an export may be written,
/// shared by the GUI and the command line. A bare file name goes into
/// `default_dir`. Otherwise the folder is resolved through every link to its
/// real path, and refused if it is inside (or is) any protected folder: by
/// real path, and by device and inode of each folder above it, so a link,
/// alias or bind mount of a game folder is refused too. Returns the file's
/// path in the real folder. The file itself is created new later (never
/// replaces anything, never follows a link).
/// The export file text for `cheats` of this game, exactly as
/// [`CheatStore::export`] writes it (checksummed). Used to bring cheats from
/// another source (a published code) through the same import checks.
pub fn export_text(key: &GameKey, cheats: &[SavedCheat]) -> String {
    let mut v = json!({
        "format": EXPORT_FORMAT,
        "version": VERSION,
        "game": key.to_json(),
        "exported_at": now_secs(),
        "cheats": cheats.iter().map(SavedCheat::to_json).collect::<Vec<_>>(),
    });
    let sum = sha_hex(canonical(&v).as_bytes());
    v["checksum"] = json!(sum);
    canonical(&v)
}

pub fn export_destination(
    path: &Path,
    default_dir: &Path,
    protected: &[PathBuf],
) -> Result<PathBuf, String> {
    use std::os::unix::fs::MetadataExt;
    let name = match path.file_name() {
        Some(n)
            if path
                .components()
                .next_back()
                .is_some_and(|c| matches!(c, std::path::Component::Normal(_))) =>
        {
            n.to_owned()
        }
        _ => return Err(format!("{} does not name a file", path.display())),
    };
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => default_dir.to_path_buf(),
    };
    let real = fs::canonicalize(&parent)
        .ok()
        .filter(|r| r.is_dir())
        .ok_or_else(|| format!("{} is not a folder that exists", parent.display()))?;
    let refuse = || {
        Err(format!(
            "{} is inside a game library folder; exports are never written there. Choose \
             another folder (a file name alone goes to {})",
            parent.display(),
            default_dir.display()
        ))
    };
    // Every folder from the destination up to /, by identity.
    let mut above = Vec::new();
    let mut at = Some(real.as_path());
    while let Some(dir) = at {
        let m = fs::metadata(dir)
            .map_err(|e| format!("{} could not be checked: {e}", dir.display()))?;
        above.push((m.dev(), m.ino()));
        at = dir.parent();
    }
    for root in protected {
        if let Ok(root_real) = fs::canonicalize(root) {
            if real.starts_with(&root_real) {
                return refuse();
            }
            if fs::metadata(&root_real).is_ok_and(|m| above.contains(&(m.dev(), m.ino()))) {
                return refuse();
            }
        }
        // A protected folder that cannot be resolved now (an unmounted
        // disk) still protects its spelled path.
        if real.starts_with(root) || parent.starts_with(root) {
            return refuse();
        }
    }
    Ok(real.join(name))
}

/// W5: writes an export file as a new file (an existing file or link is
/// never replaced), 0600, synced. The folder must be a real one. Call
/// [`export_destination`] first.
pub fn write_export_file(path: &Path, text: &[u8]) -> Result<(), String> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    match fs::symlink_metadata(parent) {
        Ok(m) if m.file_type().is_dir() => {}
        _ => return Err(format!("{} is not a real folder", parent.display())),
    }
    match write_new_synced(path, text) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(format!(
            "{} already exists; choose a new name (nothing is ever replaced)",
            path.display()
        )),
        Err(e) => Err(format!("{} could not be written: {e}", path.display())),
    }
}

/// W5: reads a file to import: a plain file (no link), at most
/// [`MAX_FILE_BYTES`].
fn read_plain_file(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let f =
        open_nofollow(path).map_err(|e| format!("{} could not be opened: {e}", path.display()))?;
    let m = f
        .metadata()
        .map_err(|e| format!("{} could not be read: {e}", path.display()))?;
    if !m.is_file() {
        return Err(format!("{} is not a plain file", path.display()));
    }
    if m.len() > limit {
        return Err("the file is larger than a cheat file may be".into());
    }
    let mut out = Vec::new();
    f.take(limit + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("{} could not be read: {e}", path.display()))?;
    Ok(out)
}

pub fn read_import_file(path: &Path) -> Result<Vec<u8>, String> {
    read_plain_file(path, MAX_FILE_BYTES)
}

/// Stage B: reads a whole-collection backup (a plain file, never followed
/// through a link, at most [`MAX_COLLECTION_BYTES`]).
pub fn read_backup_file(path: &Path) -> Result<Vec<u8>, String> {
    read_plain_file(path, MAX_COLLECTION_BYTES)
}

/// The store. Opening it creates the folders and runs the recovery pass.
#[derive(Debug)]
pub struct CheatStore {
    root: PathBuf,
    /// `Some(reason)`: recovery found something it could not explain;
    /// nothing is written until a person has looked.
    read_only: Option<String>,
}

/// The writer lock; released when dropped (and by the kernel on exit).
struct Lock(#[allow(dead_code)] File);

pub(crate) fn real_dir(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_dir() => Ok(()),
        Ok(_) => Err(format!("{} is not a real folder", path.display())),
        Err(_) => fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|e| format!("{} could not be created: {e}", path.display())),
    }
}

/// EmuWiz's data folder, made (private) when this is the first thing kept in it.
pub(super) fn data_folder(data: &Path) -> Result<(), String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(data)
        .map_err(|e| format!("{} could not be created: {e}", data.display()))
}

/// Opens without waiting: a named pipe opens at once, and callers refuse
/// whatever is not a plain file.
fn open_nofollow(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

fn read_bounded(path: &Path) -> Result<Option<Vec<u8>>, String> {
    read_up_to(path, MAX_FILE_BYTES)
}

fn read_up_to(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, String> {
    match open_nofollow(path) {
        Ok(f) => {
            let plain = f.metadata().is_ok_and(|m| m.is_file());
            if !plain {
                return Err(format!("{} is not a plain file", path.display()));
            }
            let mut out = Vec::new();
            f.take(limit + 1)
                .read_to_end(&mut out)
                .map_err(|e| format!("{} could not be read: {e}", path.display()))?;
            Ok(Some(out))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} could not be read: {e}", path.display())),
    }
}

fn write_new_synced(path: &Path, text: &[u8]) -> std::io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    f.write_all(text)?;
    f.sync_all()
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    File::open(dir)?.sync_all()
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

pub fn now_secs() -> u64 {
    (now_nanos() / 1_000_000_000) as u64
}

impl CheatStore {
    /// `<EmuWiz data dir>/cheat-workshop`.
    pub fn default_root() -> Result<PathBuf, String> {
        crate::app_dirs::data_dir()
            .map(|d| d.join("cheat-workshop"))
            .map_err(|e| format!("no EmuWiz data folder: {e}"))
    }

    pub fn open(root: &Path) -> Result<Self, String> {
        if let Some(data) = root.parent() {
            data_folder(data)?;
        }
        real_dir(root)?;
        real_dir(&root.join("games"))?;
        real_dir(&root.join("journal"))?;
        let store = Self {
            root: root.to_path_buf(),
            read_only: None,
        };
        let lock = store.lock()?;
        let read_only = store.recover();
        drop(lock);
        Ok(Self { read_only, ..store })
    }

    /// Why the store refuses to write, if it does.
    pub fn read_only(&self) -> Option<&str> {
        self.read_only.as_deref()
    }

    fn lock(&self) -> Result<Lock, String> {
        let path = self.root.join(".lock");
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|e| format!("the cheat store lock could not be opened: {e}"))?;
        // A child process being started elsewhere in EmuWiz holds a copy of
        // every descriptor until it runs its program, so a lock just
        // released can look held for a moment: retry briefly (200 ms).
        for _ in 0..20 {
            // SAFETY: flock on a descriptor we own.
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(Lock(f));
            }
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EWOULDBLOCK)
                && e.kind() != std::io::ErrorKind::Interrupted
            {
                return Err(format!("the cheat store lock could not be taken: {e}"));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Err("another EmuWiz window is saving cheats, so nothing was saved".into())
    }

    fn game_path(&self, key: &GameKey) -> PathBuf {
        self.root
            .join("games")
            .join(format!("{}.json", key.sha_hex()))
    }

    /// The cheats saved for this game (none if there is no file yet).
    pub fn list(&self, key: &GameKey) -> Result<Vec<SavedCheat>, String> {
        match read_bounded(&self.game_path(key))? {
            None => Ok(Vec::new()),
            Some(text) => parse(key, &text),
        }
    }

    /// Adds one cheat through the journaled update.
    pub fn add(&self, key: &GameKey, cheat: SavedCheat) -> Result<(), String> {
        check_name(&cheat.name)?;
        // Design rev 3: only a cheat the person saw change the game is saved.
        if cheat.stage != Stage::BehaviourVerified {
            return Err("only a cheat you saw change the game can be saved".into());
        }
        // What is saved must read back: the same check as loading.
        SavedCheat::from_json(&cheat.to_json())
            .map_err(|why| format!("this cheat was not saved: {why}"))?;
        self.modify(key, "add", |cheats| {
            if cheats.len() >= MAX_CHEATS {
                return Err(format!("this game already has {MAX_CHEATS} saved cheats"));
            }
            if cheats.iter().any(|c| c.id == cheat.id) {
                return Err("a cheat with this id is already saved".into());
            }
            cheats.push(cheat);
            Ok(())
        })
    }

    /// W5: renames one cheat; its id, stage, evidence and everything else
    /// stay as they are.
    pub fn rename(&self, key: &GameKey, id: &str, name: &str) -> Result<(), String> {
        check_name(name)?;
        self.modify(key, "rename", |cheats| {
            let c = cheats
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or("that cheat is no longer saved")?;
            c.name = name.to_string();
            Ok(())
        })
    }

    /// W5: deletes one cheat (journaled: the old file is in the journal).
    pub fn delete(&self, key: &GameKey, id: &str) -> Result<(), String> {
        self.modify(key, "delete", |cheats| {
            let before = cheats.len();
            cheats.retain(|c| c.id != id);
            if cheats.len() == before {
                return Err("that cheat is no longer saved".into());
            }
            Ok(())
        })
    }

    /// W5: an imported cheat was written here and the person answered Yes:
    /// stage 1 -> 3 with this session's evidence. The carried text stays.
    pub fn verify(&self, key: &GameKey, id: &str, evidence: &str) -> Result<(), String> {
        self.modify(key, "verify", |cheats| {
            let c = cheats
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or("that cheat is no longer saved")?;
            if c.stage != Stage::Imported {
                return Err("that cheat is not an imported one waiting to be verified".into());
            }
            c.stage = Stage::BehaviourVerified;
            c.evidence = evidence.to_string();
            Ok(())
        })
    }

    /// W6 (F-w6-reverify): a cheat recorded for another core build was
    /// written here on the running one and the person answered Yes under
    /// the usual rules: adds a record for THIS cheat and that core. A
    /// verified cheat keeps its own core, stage and evidence exactly. An
    /// imported one (owner 2026-11-28) also becomes verified here (stage
    /// 1 -> 3 with this session's evidence, as `verify`); its recorded core
    /// and the file's claim (`carried`) stay.
    pub fn reverify(
        &self,
        key: &GameKey,
        id: &str,
        core: &str,
        evidence: &str,
    ) -> Result<(), String> {
        if !is_fingerprint(core) {
            return Err("the running emulator's fingerprint is not known".into());
        }
        if evidence.len() > MAX_EVIDENCE_BYTES {
            return Err("the evidence is too long".into());
        }
        self.modify(key, "reverify", |cheats| {
            let c = cheats
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or("that cheat is no longer saved")?;
            if c.stage == Stage::WriteTested {
                return Err("only a verified or imported cheat can be verified here".into());
            }
            if c.verified_for(Some(core)) {
                return Err("that cheat is already offered for this emulator version".into());
            }
            if c.also_verified.len() >= MAX_CORE_RECORDS {
                return Err(format!(
                    "that cheat was already re-verified on {MAX_CORE_RECORDS} other versions"
                ));
            }
            c.also_verified.push(CoreRecord {
                core_sha256: core.to_ascii_lowercase(),
                evidence: evidence.to_string(),
                at: now_secs(),
            });
            if c.stage == Stage::Imported {
                c.stage = Stage::BehaviourVerified;
                c.evidence = evidence.to_string();
            }
            Ok(())
        })
    }

    /// W5: the text of an export file for these cheats of this game (all
    /// when `ids` is empty).
    pub fn export(&self, key: &GameKey, ids: &[String]) -> Result<(String, usize), String> {
        let cheats: Vec<SavedCheat> = self
            .list(key)?
            .into_iter()
            .filter(|c| ids.is_empty() || ids.contains(&c.id))
            .collect();
        if cheats.is_empty() {
            return Err("there is no saved cheat to export".into());
        }
        let mut v = json!({
            "format": EXPORT_FORMAT,
            "version": VERSION,
            "game": key.to_json(),
            "exported_at": now_secs(),
            "cheats": cheats.iter().map(SavedCheat::to_json).collect::<Vec<_>>(),
        });
        let sum = sha_hex(canonical(&v).as_bytes());
        v["checksum"] = json!(sum);
        Ok((canonical(&v), cheats.len()))
    }

    /// W5 (§9.2 B5): imports an export file's cheats for this game. Checks
    /// size, checksum (intact, not who made it), format, version, game and
    /// every field; a file for another game is refused whole. Each cheat is
    /// stored at stage 1, never enabled, its claimed stage and evidence kept
    /// read-only; an id already here with the same content is skipped, with
    /// other content refused (never overwritten). One journaled update.
    pub fn import(&self, key: &GameKey, text: &[u8]) -> Result<ImportReport, String> {
        let incoming = parse_export(key, text)?;
        let mut report = ImportReport::default();
        self.modify(key, "import", |cheats| {
            for c in incoming {
                if let Some(here) = cheats.iter().find(|h| h.id == c.id) {
                    if same_cheat(here, &c) {
                        report.skipped.push(c.name.clone());
                    } else {
                        report.refused.push((
                            c.name.clone(),
                            "a different cheat with the same id is already saved here".into(),
                        ));
                    }
                    continue;
                }
                if !crate::cheat_finder::write::profile_may_write(&c.profile) {
                    report.refused.push((
                        c.name.clone(),
                        format!("made for {}, which cannot be changed here", c.profile),
                    ));
                    continue;
                }
                // Every change of the cheat, or none of it.
                let max = crate::cheat_finder::write::profile_max_width(&c.profile);
                let allow = crate::cheat_finder::write::write_allowlist(&c.profile);
                let bad = c.ops().iter().find_map(|o| {
                    let width = type_width(&o.ty).unwrap_or(u32::MAX);
                    if width > max {
                        return Some(if max == 1 {
                            "this machine changes single bytes only".to_string()
                        } else {
                            "a value in it is wider than this machine changes".to_string()
                        });
                    }
                    let inside = allow.iter().any(|s| {
                        s.start <= o.address && u64::from(o.address) + u64::from(width) <= s.end
                    });
                    (!inside)
                        .then(|| format!("{:#06x} is not a place that may be changed", o.address))
                });
                if let Some(why) = bad {
                    report.refused.push((c.name.clone(), why));
                    continue;
                }
                if cheats.len() >= MAX_CHEATS {
                    report.refused.push((
                        c.name.clone(),
                        format!("this game already has {MAX_CHEATS} saved cheats"),
                    ));
                    continue;
                }
                let claimed = format!("stage {}: {}", c.stage as u8, c.evidence);
                cheats.push(SavedCheat {
                    stage: Stage::Imported,
                    evidence: "Imported from a file; not verified here.".into(),
                    enabled: false,
                    carried: Some(claimed),
                    // Another store's re-verifications are not checked
                    // here: never carried over.
                    also_verified: Vec::new(),
                    saved_at: now_secs(),
                    ..c
                });
                report
                    .added
                    .push(cheats.last().map(|c| c.name.clone()).unwrap_or_default());
            }
            if report.added.is_empty() {
                return Err(NOTHING_ADDED.into());
            }
            Ok(())
        })
        .or_else(|e| if e == NOTHING_ADDED { Ok(()) } else { Err(e) })?;
        Ok(report)
    }

    /// Stage B: changes a cheat's name, description, value or kind. A new
    /// value or kind is a different cheat in the game: it becomes "changed,
    /// not verified yet" (stage 1, its old label kept in the evidence),
    /// turned off, and its re-verifications on other cores are dropped.
    /// Trying it and answering Yes verifies it again.
    pub fn edit(&self, key: &GameKey, id: &str, edit: &Edit) -> Result<(), String> {
        if let Some(n) = &edit.name {
            check_name(n)?;
        }
        if let Some(d) = &edit.description {
            check_description(d)?;
        }
        if let Some(k) = &edit.kind
            && k != KIND_SET_ONCE
            && k != KIND_FREEZE
        {
            return Err(format!("cheat kind {k} is not known"));
        }
        self.modify(key, "edit", |cheats| {
            let c = cheats
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or("that cheat is no longer saved")?;
            let before = c.memory_label();
            if let Some(v) = edit.value {
                let max = if c.ty == "u16le" { 0xffff } else { 0xff };
                if v > max {
                    return Err(format!("{v} does not fit this cheat (0 to {max})"));
                }
                c.value = v;
            }
            if let Some(k) = &edit.kind {
                c.kind = k.clone();
            }
            if c.memory_label() != before {
                c.stage = Stage::Imported;
                c.evidence = format!("{EDITED_PREFIX} \"{before}\"; not verified yet.");
                c.enabled = false;
                c.carried = None;
                c.also_verified.clear();
            }
            if let Some(n) = &edit.name {
                c.name = n.clone();
            }
            if let Some(d) = &edit.description {
                c.description = d.clone();
            }
            Ok(())
        })
    }

    /// Stage B: turns a cheat on or off in this game's cheat profile. Only
    /// a cheat the person saw working can be turned on.
    pub fn set_enabled(&self, key: &GameKey, id: &str, on: bool) -> Result<(), String> {
        self.modify(key, if on { "enable" } else { "disable" }, |cheats| {
            let c = cheats
                .iter_mut()
                .find(|c| c.id == id)
                .ok_or("that cheat is no longer saved")?;
            if on && c.stage != Stage::BehaviourVerified {
                return Err(format!(
                    "\"{}\" is {}: try it and answer Yes before turning it on",
                    c.name,
                    c.stage_words()
                ));
            }
            c.enabled = on;
            Ok(())
        })
    }

    /// Stage B: every game that has saved cheats, with its cheats. A game
    /// file that fails its checks is reported, never skipped silently.
    pub fn all_games(&self) -> Result<Vec<(GameKey, Vec<SavedCheat>)>, String> {
        let dir = self.root.join("games");
        let mut names: Vec<String> = fs::read_dir(&dir)
            .map_err(|e| format!("the cheat store could not be listed: {e}"))?
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .filter(|n| n.len() == 69 && n.ends_with(".json"))
            .collect();
        names.sort();
        if names.len() > MAX_COLLECTION_GAMES {
            return Err(format!(
                "the cheat store holds more than {MAX_COLLECTION_GAMES} games"
            ));
        }
        let mut out = Vec::new();
        for n in names {
            let text = read_bounded(&dir.join(&n))?
                .ok_or_else(|| format!("{n} disappeared while being read"))?;
            let v: Json =
                serde_json::from_slice(&text).map_err(|_| format!("{n} is not valid JSON"))?;
            let key = key_from_json(&v["game"]).map_err(|e| format!("{n}: {e}"))?;
            if format!("{}.json", key.sha_hex()) != n {
                return Err(format!("{n} holds another game's cheats"));
            }
            let cheats = parse(&key, &text).map_err(|e| format!("{n}: {e}"))?;
            if !cheats.is_empty() {
                out.push((key, cheats));
            }
        }
        Ok(out)
    }

    /// Stage B: the file sizes of the games that have saved cheats. A game
    /// file of another size cannot have cheats here, so it is never read
    /// (no speculative reads of large or remote-backed files).
    pub fn game_sizes(&self) -> Result<std::collections::BTreeSet<u64>, String> {
        Ok(self.all_games()?.into_iter().map(|(k, _)| k.size).collect())
    }

    /// The seal key of this store, made once (32 random bytes, 0600).
    fn seal_key(&self) -> Result<[u8; 32], String> {
        let path = self.root.join("backup-seal.key");
        if let Some(bytes) = read_up_to(&path, 32)? {
            return bytes
                .try_into()
                .map_err(|_| "the backup seal key is damaged".to_string());
        }
        let mut k = [0u8; 32];
        // SAFETY: getrandom(2) into a buffer we own, of its length.
        let n = unsafe { libc::getrandom(k.as_mut_ptr().cast(), k.len(), 0) };
        if n != 32 {
            return Err("no backup seal key could be made".into());
        }
        match write_new_synced(&path, &k) {
            Ok(()) => Ok(k),
            // Made by another window just now: use that one.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => self.seal_key(),
            Err(e) => Err(format!("the backup seal key could not be saved: {e}")),
        }
    }

    /// Stage B: the text of a backup of every saved cheat, and its counts
    /// (games, cheats). Sealed with this store's key, so restoring it here
    /// keeps how far each cheat was proved and which are on.
    pub fn export_collection(&self) -> Result<(String, usize, usize), String> {
        let games = self.all_games()?;
        if games.is_empty() {
            return Err("there are no saved cheats to back up".into());
        }
        let count = games.iter().map(|(_, c)| c.len()).sum();
        let mut v = json!({
            "format": COLLECTION_FORMAT,
            "version": VERSION,
            "exported_at": now_secs(),
            "games": games
                .iter()
                .map(|(k, c)| json!({
                    "game": k.to_json(),
                    "cheats": c.iter().map(SavedCheat::to_json).collect::<Vec<_>>(),
                }))
                .collect::<Vec<_>>(),
        });
        let body = canonical(&v);
        v["seal"] = json!(hex(&hmac_sha256(&self.seal_key()?, body.as_bytes())));
        let sum = sha_hex(canonical(&v).as_bytes());
        v["checksum"] = json!(sum);
        let text = canonical(&v);
        if text.len() as u64 > MAX_COLLECTION_BYTES {
            return Err("the backup would be larger than allowed".into());
        }
        Ok((text, games.len(), count))
    }

    /// Stage B: restores a backup into this store, game by game (each one
    /// journaled). Nothing here is overwritten: the same cheat is skipped,
    /// a different cheat with the same id is refused. A backup sealed by
    /// this store keeps each cheat's proof and on/off; any other file is
    /// treated as an import (off, "imported, not verified here", and only
    /// for machines and places that may be changed).
    pub fn import_collection(&self, text: &[u8]) -> Result<CollectionReport, String> {
        if text.len() as u64 > MAX_COLLECTION_BYTES {
            return Err("the file is larger than a cheat backup may be".into());
        }
        let mut v: Json = serde_json::from_slice(text)
            .map_err(|_| "the file is not an EmuWiz cheat backup".to_string())?;
        let Some(map) = v.as_object_mut() else {
            return Err("the file is not an EmuWiz cheat backup".into());
        };
        let Some(Json::String(sum)) = map.remove("checksum") else {
            return Err("the file has no checksum".into());
        };
        if sha_hex(canonical(&v).as_bytes()) != sum {
            return Err("the file failed its checksum (it was changed or damaged)".into());
        }
        let seal = v
            .as_object_mut()
            .and_then(|m| m.remove("seal"))
            .and_then(|s| s.as_str().map(str::to_string));
        if v["format"] != COLLECTION_FORMAT || v["version"] != VERSION {
            return Err("the file is not an EmuWiz cheat backup of a known version".into());
        }
        let sealed = match seal {
            Some(s) => {
                let want = hex(&hmac_sha256(&self.seal_key()?, canonical(&v).as_bytes()));
                same_bytes(s.as_bytes(), want.as_bytes())
            }
            None => false,
        };
        let games = v["games"].as_array().ok_or("the file has no game list")?;
        if games.len() > MAX_COLLECTION_GAMES {
            return Err(format!(
                "the file holds more than {MAX_COLLECTION_GAMES} games"
            ));
        }
        // Check everything before changing anything.
        let mut parsed = Vec::with_capacity(games.len());
        for g in games {
            let key = key_from_json(&g["game"])?;
            let cheats = g["cheats"].as_array().ok_or("a game has no cheat list")?;
            if cheats.is_empty() || cheats.len() > MAX_CHEATS {
                return Err(format!("each game must hold 1 to {MAX_CHEATS} cheats"));
            }
            let cheats = cheats
                .iter()
                .map(SavedCheat::from_json)
                .collect::<Result<Vec<_>, _>>()?;
            parsed.push((key, cheats));
        }
        let mut report = CollectionReport {
            sealed,
            games: parsed.len(),
            ..CollectionReport::default()
        };
        for (key, incoming) in parsed {
            if sealed {
                let mut added = 0;
                let mut skipped = 0;
                let mut refused = Vec::new();
                let r = self.modify(&key, "restore", |cheats| {
                    for c in incoming {
                        match cheats.iter().find(|h| h.id == c.id) {
                            Some(h) if *h == c => skipped += 1,
                            Some(h) if same_cheat(h, &c) => skipped += 1,
                            Some(_) => refused.push((
                                c.name.clone(),
                                "a different cheat with the same id is already saved here"
                                    .to_string(),
                            )),
                            None if cheats.len() >= MAX_CHEATS => refused.push((
                                c.name.clone(),
                                format!("this game already has {MAX_CHEATS} saved cheats"),
                            )),
                            None => {
                                cheats.push(c);
                                added += 1;
                            }
                        }
                    }
                    if added == 0 {
                        return Err(NOTHING_ADDED.into());
                    }
                    Ok(())
                });
                match r {
                    Ok(()) => {}
                    Err(e) if e == NOTHING_ADDED => {}
                    Err(e) => return Err(format!("{}: {e}", key.basename_hint)),
                }
                report.added += added;
                report.skipped += skipped;
                let hint = key.basename_hint.clone();
                report
                    .refused
                    .extend(refused.into_iter().map(|(n, w)| (hint.clone(), n, w)));
            } else {
                let export = {
                    let mut e = json!({
                        "format": EXPORT_FORMAT,
                        "version": VERSION,
                        "game": key.to_json(),
                        "exported_at": 0,
                        "cheats": incoming.iter().map(SavedCheat::to_json).collect::<Vec<_>>(),
                    });
                    let s = sha_hex(canonical(&e).as_bytes());
                    e["checksum"] = json!(s);
                    canonical(&e)
                };
                let r = self
                    .import(&key, export.as_bytes())
                    .map_err(|e| format!("{}: {e}", key.basename_hint))?;
                report.added += r.added.len();
                report.skipped += r.skipped.len();
                let hint = key.basename_hint.clone();
                report
                    .refused
                    .extend(r.refused.into_iter().map(|(n, w)| (hint.clone(), n, w)));
            }
        }
        Ok(report)
    }

    /// Read, change, check bounds, journaled update (§9.2 B5), under the
    /// lock. `f` refusing leaves everything as it was.
    fn modify(
        &self,
        key: &GameKey,
        op: &str,
        f: impl FnOnce(&mut Vec<SavedCheat>) -> Result<(), String>,
    ) -> Result<(), String> {
        if let Some(why) = &self.read_only {
            return Err(format!("the cheat store is read-only: {why}"));
        }
        let _lock = self.lock()?;
        // Another window may have been stopped part way through a change
        // since this one opened the store: settle that first.
        if let Some(why) = self.recover() {
            return Err(format!("the cheat store is read-only: {why}"));
        }
        let target = self.game_path(key);
        let old = read_bounded(&target)?;
        let mut cheats = match &old {
            None => Vec::new(),
            Some(text) => parse(key, text)?,
        };
        f(&mut cheats)?;
        let new = render(key, &cheats);
        if new.len() as u64 > MAX_FILE_BYTES {
            return Err("this game's saved cheats would be larger than allowed".into());
        }
        self.update(&target, old.as_deref(), new.as_bytes(), op)
    }

    /// Journal, temp file, rename, done (§9.2 B5).
    fn update(
        &self,
        target: &Path,
        old: Option<&[u8]>,
        new: &[u8],
        op: &str,
    ) -> Result<(), String> {
        let journal_dir = self.root.join("journal");
        let games = self.root.join("games");
        let id = SavedCheat::new_id()?;
        let stem = format!("{}-{}-{op}", now_nanos(), &id[..8]);
        let temp_name = loop {
            let t = format!(
                "{}.tmp-{}",
                target.file_name().unwrap_or_default().to_string_lossy(),
                &SavedCheat::new_id()?[..12]
            );
            if fs::symlink_metadata(games.join(&t)).is_err() {
                break t;
            }
        };
        let entry = json!({
            "target": target.file_name().unwrap_or_default().to_string_lossy(),
            "temp": temp_name,
            "old_hash": old.map(sha_hex),
            "old": old.map(|o| String::from_utf8_lossy(o).into_owned()),
            "new_hash": sha_hex(new),
            "new": String::from_utf8_lossy(new),
        });
        let io = |what: &str, e: std::io::Error| format!("the cheat store could not {what}: {e}");
        let entry_path = journal_dir.join(format!("{stem}.json"));
        write_new_synced(&entry_path, canonical(&entry).as_bytes())
            .map_err(|e| io("write its journal", e))?;
        sync_dir(&journal_dir).map_err(|e| io("sync its journal", e))?;
        let temp = games.join(&temp_name);
        write_new_synced(&temp, new).map_err(|e| io("write the new file", e))?;
        fs::rename(&temp, target).map_err(|e| io("replace the file", e))?;
        sync_dir(&games).map_err(|e| io("sync its folder", e))?;
        write_new_synced(&journal_dir.join(format!("{stem}.json-done")), b"done\n")
            .map_err(|e| io("mark its journal done", e))?;
        sync_dir(&journal_dir).map_err(|e| io("sync its journal", e))?;
        Ok(())
    }

    /// The recovery pass; `Some(reason)` makes the store read-only.
    fn recover(&self) -> Option<String> {
        let journal = self.root.join("journal");
        let games = self.root.join("games");
        let entries = match fs::read_dir(&journal) {
            Ok(e) => e,
            Err(e) => return Some(format!("the journal could not be read: {e}")),
        };
        let mut names: Vec<String> = entries
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();
        names.sort();
        let mut problems = Vec::new();
        for name in names.iter().filter(|n| n.ends_with(".json")) {
            if names.contains(&format!("{name}-done"))
                || names.contains(&format!("{name}-abandoned"))
            {
                continue;
            }
            let entry: Json = match read_up_to(&journal.join(name), MAX_JOURNAL_BYTES)
                .ok()
                .flatten()
                .and_then(|t| serde_json::from_slice(&t).ok())
            {
                Some(e) => e,
                None => {
                    problems.push(format!("journal entry {name} cannot be read"));
                    continue;
                }
            };
            let (Some(target), Some(temp)) = (entry["target"].as_str(), entry["temp"].as_str())
            else {
                problems.push(format!("journal entry {name} is incomplete"));
                continue;
            };
            if target.contains('/') || temp.contains('/') {
                problems.push(format!(
                    "journal entry {name} names a path outside the store"
                ));
                continue;
            }
            let current = match read_bounded(&games.join(target)) {
                Ok(c) => c.map(|c| sha_hex(&c)),
                Err(e) => {
                    problems.push(e);
                    continue;
                }
            };
            let marker = if current.as_deref() == entry["new_hash"].as_str() {
                "done"
            } else if current.as_deref() == entry["old_hash"].as_str() {
                "abandoned"
            } else {
                problems.push(format!(
                    "{target} matches neither side of journal entry {name}"
                ));
                continue;
            };
            let temp_path = games.join(temp);
            if fs::symlink_metadata(&temp_path).is_ok_and(|m| m.file_type().is_file()) {
                // Named by this entry, which is now settled: its leftover.
                if let Err(e) = fs::remove_file(&temp_path) {
                    problems.push(format!("{temp} could not be removed: {e}"));
                    continue;
                }
            }
            if let Err(e) =
                write_new_synced(&journal.join(format!("{name}-{marker}")), b"recovered\n")
            {
                problems.push(format!("journal entry {name} could not be marked: {e}"));
            }
        }
        // A temp file no entry names is reported, not removed.
        if let Ok(files) = fs::read_dir(&games) {
            for f in files.flatten() {
                let n = f.file_name().to_string_lossy().into_owned();
                if n.contains(".tmp-") {
                    let named = names.iter().any(|j| {
                        j.ends_with(".json")
                            && read_up_to(&journal.join(j), MAX_JOURNAL_BYTES)
                                .ok()
                                .flatten()
                                .is_some_and(|t| String::from_utf8_lossy(&t).contains(&n))
                    });
                    if !named {
                        problems.push(format!("{n} is a leftover no journal entry names"));
                    }
                }
            }
        }
        (!problems.is_empty()).then(|| problems.join("; "))
    }
}

#[cfg(test)]
#[path = "cheat_store/tests.rs"]
mod tests;

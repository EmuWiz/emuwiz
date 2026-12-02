//! Which game a disc image is, for keying saved cheats (PS1, PS2, PSP,
//! Dreamcast, GameCube).
//!
//! A whole-file hash is wrong for discs: it reads hundreds of megabytes (or
//! gigabytes, possibly from remote-backed storage), a `.cue` hashes only its
//! text, and the same game as ISO, CHD or RVZ would get different keys. The
//! disc's own identity is used instead, read by the existing bounded
//! inspector [`crate::game_identity`] (SYSTEM.CNF serial, PCSX2 executable
//! CRC, PARAM.SFO DISC_ID, IP.BIN product number, GameCube game ID with disc
//! number and revision). Only verified facts from the disc's own structures
//! count; filename or catalogue guesses never do.
//!
//! Reads stay bounded: at most [`BUDGET`] bytes through the inspector, which
//! reads a CHD in place (header, map and only the hunks holding the sectors
//! identity needs), so a CHD gets the same key as the ISO or CUE/BIN of the
//! same disc. Without verified disc identity there is no disc key: the
//! caller keys by the file's own fingerprint instead
//! ([`super::cheat_store::GameKey::of_file`]). A container's header hash is
//! never used: it is a hint written by whoever made the file, not evidence
//! read from the disc (review 2026-12-02).

use std::path::Path;

use sha2::{Digest, Sha256};

use crate::game_identity::{IdentityConfidence, IdentityKind, IdentityStatus};
use crate::safe_read::TrustedRoots;

/// The most the inspector may read for one disc.
pub const BUDGET: u64 = 64 << 20;

/// A disc's identity as cheats are keyed by it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscKey {
    /// `disc:ps2|SLUS-21041`: platform, then the facts that name the game
    /// (serial or game ID, GameCube disc number). The revision is not part
    /// of it, so every revision of a game finds the same cheats.
    pub canonical: String,
    /// For people: what identified it.
    pub how: String,
    /// The disc's revision. A cheat proven on one revision is only a
    /// candidate on another or an unreadable one (owner 2026-12-02).
    pub revision: Revision,
}

/// What is known of a disc's revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Revision {
    /// The platform has no revision evidence here (PSP, Dreamcast): the
    /// serial or product code alone names the disc and the revision rule
    /// does not apply.
    NotApplicable,
    /// Read from the disc (PS1 boot-executable CRC, PS2 executable CRC,
    /// GameCube revision).
    Known(String),
    /// The platform has revisions, but this disc's could not be read: its
    /// cheats stay candidates (fails closed).
    Unreadable,
}

impl Revision {
    /// For the workshop's rule: `None` = does not apply, `Some(None)` =
    /// unreadable, `Some(Some(r))` = known.
    pub fn as_rule(&self) -> Option<Option<String>> {
        match self {
            Self::NotApplicable => None,
            Self::Known(r) => Some(Some(r.clone())),
            Self::Unreadable => Some(None),
        }
    }

    fn of(value: Option<String>) -> Self {
        value.map_or(Self::Unreadable, Self::Known)
    }
}

impl DiscKey {
    /// SHA-256 of [`Self::canonical`], the store's game key.
    pub fn sha256(&self) -> [u8; 32] {
        Sha256::digest(self.canonical.as_bytes()).into()
    }
}

/// The disc platforms this module keys, by the finder binding's `system`.
pub fn platform_hint(system: &str) -> Option<&'static str> {
    Some(match system {
        "ps1" => "ps1",
        "ps2" => "ps2",
        "psp" => "psp",
        "dreamcast" => "dreamcast",
        "gamecube" => "gamecube",
        _ => return None,
    })
}

/// The disc key for `path` played as `system`, or why there is none.
pub fn identify(path: &Path, system: &str) -> Result<DiscKey, String> {
    let hint = platform_hint(system).ok_or("not a disc machine")?;
    // The platform comes from the finder profile the person chose for this
    // game (an explicit assignment), never from the file name.
    let report = crate::game_identity::inspect_catalogued_game_identity_in_roots_with_budget(
        path,
        Some(hint),
        &TrustedRoots::none(),
        BUDGET,
    );
    let fact = |kind: IdentityKind| -> Option<String> {
        report
            .evidence
            .iter()
            .find(|e| {
                e.kind == kind
                    && e.status == IdentityStatus::Verified
                    && matches!(
                        e.confidence,
                        IdentityConfidence::ExactBytes | IdentityConfidence::StructuredMetadata
                    )
            })
            .and_then(|e| e.value.clone())
    };
    if let Some(key) = from_facts(system, &fact) {
        return Ok(key);
    }
    Err(format!(
        "this disc's own identity could not be read (the {hint} serial or game ID), so its \
         cheats cannot be kept"
    ))
}

/// The key from verified facts, platform by platform, with the revision
/// beside it where the disc has one.
fn from_facts(system: &str, fact: &dyn Fn(IdentityKind) -> Option<String>) -> Option<DiscKey> {
    let clean = |v: String| -> Option<String> {
        let v = v.trim().to_string();
        (!v.is_empty()
            && v.len() <= 32
            && v.chars().all(|c| c.is_ascii_graphic())
            && !v.contains('|'))
        .then_some(v)
    };
    let (canonical, how, revision) = match system {
        "ps1" => {
            let s = clean(fact(IdentityKind::Ps1Serial)?)?;
            let rev = fact(IdentityKind::Ps1BootExecutableCrc32)
                .and_then(clean)
                .map(|c| format!("exe-crc32={}", c.to_ascii_lowercase()));
            (
                format!("disc:ps1|{s}"),
                format!("PlayStation serial {s}"),
                Revision::of(rev),
            )
        }
        "ps2" => {
            let s = clean(fact(IdentityKind::Ps2Serial)?)?;
            let rev = fact(IdentityKind::Pcsx2ExecutableCrc)
                .and_then(clean)
                .map(|c| format!("elf-crc={}", c.to_ascii_uppercase()));
            (
                format!("disc:ps2|{s}"),
                format!("PlayStation 2 serial {s}"),
                Revision::of(rev),
            )
        }
        "psp" => {
            let s = clean(fact(IdentityKind::PspDiscId)?)?;
            (
                format!("disc:psp|{s}"),
                format!("PSP disc ID {s}"),
                Revision::NotApplicable,
            )
        }
        "dreamcast" => {
            let s = clean(fact(IdentityKind::DreamcastProductCode)?)?;
            (
                format!("disc:dreamcast|{s}"),
                format!("Dreamcast product {s}"),
                Revision::NotApplicable,
            )
        }
        "gamecube" => {
            let id = clean(fact(IdentityKind::DolphinGameId)?)?;
            let disc = fact(IdentityKind::DolphinDiscNumber).and_then(clean)?;
            let rev = fact(IdentityKind::DolphinRevision)
                .and_then(clean)
                .map(|r| format!("rev={r}"));
            (
                format!("disc:gamecube|{id}|disc={disc}"),
                format!("GameCube game {id}, disc {disc}"),
                Revision::of(rev),
            )
        }
        _ => return None,
    };
    Some(DiscKey {
        canonical,
        how,
        revision,
    })
}

#[cfg(test)]
mod tests;

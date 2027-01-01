//! A private, read-only list of known game discoveries: cheat codes, debug
//! menus, level selects, passwords, controller sequences, notes and leads.
//!
//! The list is the user's own file (`index.json`, version 1 = a published
//! list, version 2 = the fuller list made by `scripts/known_discoveries_from_
//! rosetta.py`), read in place and never copied into the repository, a build
//! or an emulator. Every entry has a [`Tier`] that says how far it is
//! established, and *nothing* is ever switched on or installed from here: it
//! is only shown, searched and copied as text. Which entries belong to a
//! library game, and how sure that is, is decided in [`matching`]: only a
//! complete checksum makes a verified match, anything else is shown as a
//! possible one with what is missing. Executable
//! cheats are installed only through the cheat-file import, which requires the
//! exact game file (see `user_cheat_import` and `local_cheat_install`).
use super::launch_activation::{ActivationMethod, LaunchMethod, MAME, methods_problem, usable};

use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Deserializer};

mod matching;
mod restoration;

pub use matching::{DiscoveryMatch, KnownGame, MatchGap, discovery_serial};
pub use restoration::{
    KnownRestoration, RestorationOrigin, RestorationRoom, RestorationVersion, TrySaves,
};

/// The most bytes read from a discoveries file.
pub const KNOWN_DISCOVERIES_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// The most entries kept from one file.
pub const KNOWN_DISCOVERIES_MAX_ENTRIES: usize = 200_000;

/// What the entry is, in words for a player.
pub const NOT_TESTED_LABEL: &str = "Known, not tested";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct KnownDiscoveryNative {
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub code: String,
}

/// A text field that may arrive as one string or a list of strings; kept as a
/// short, size-capped list so one entry can never flood the screen.
fn text_list<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let cap = |s: &str| s.chars().take(2000).collect::<String>();
    Ok(match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::String(s) => vec![cap(&s)],
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|v| v.as_str().map(cap))
            .take(16)
            .collect(),
        _ => Vec::new(),
    })
}

/// A rank as a whole number, whether the file wrote it as 7 or 7.0; anything
/// else counts as 0.
/// A short plain string; anything else becomes empty (never refuses an entry).
fn lenient_text<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) if s.len() <= 64 && !s.chars().any(char::is_control) => s,
        _ => String::new(),
    })
}

/// Longer prose, cut to a readable length; anything else becomes empty.
fn lenient_words<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) => s
            .chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .take(600)
            .collect(),
        _ => String::new(),
    })
}

fn lenient_rank<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value
        .as_i64()
        .or_else(|| value.as_f64().map(|f| f.round() as i64))
        .unwrap_or(0))
}

/// An unfinished discovery's permanent card (ROSETTA's `mystery` block). The
/// `solved_by` and `contributions` fields are placeholders for later: they
/// are shown only when they have content, and nothing here submits anything.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct KnownMystery {
    #[serde(default, deserialize_with = "text_list")]
    pub what_we_know: Vec<String>,
    #[serde(default, deserialize_with = "text_list")]
    pub attempted: Vec<String>,
    #[serde(default, deserialize_with = "text_list")]
    pub revision: Vec<String>,
    #[serde(default, deserialize_with = "text_list")]
    pub next_leads: Vec<String>,
    #[serde(default, deserialize_with = "text_list")]
    pub solved_by: Vec<String>,
    #[serde(default, deserialize_with = "text_list")]
    pub contributions: Vec<String>,
}

/// Where an entry comes from: our own finding, or a public reference kept as
/// a link only.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct KnownProvenance {
    #[serde(default)]
    pub class: String,
    #[serde(default, deserialize_with = "text_list")]
    pub reuse: Vec<String>,
}

/// A Museum filter. Independent: one entry can be in several (playable with
/// an unsolved side, or playable on one emulator with a known limit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MuseumKind {
    /// Verified, with a launch recipe, and nothing known to stop it working.
    Playable,
    /// Findings, notes and published codes to read.
    Documented,
    /// An unfinished discovery with its own card.
    Mystery,
    /// A known emulator compatibility limit: Explore is not offered.
    Limited,
}

impl MuseumKind {
    pub const ALL: [Self; 4] = [
        Self::Playable,
        Self::Documented,
        Self::Mystery,
        Self::Limited,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Playable => "Playable",
            Self::Documented => "Documented",
            Self::Mystery => "Unsolved mysteries",
            Self::Limited => "Emulator limits",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct KnownDiscovery {
    #[serde(default)]
    pub id: String,
    pub system: String,
    pub game: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub native: Option<KnownDiscoveryNative>,
    #[serde(default)]
    pub status: String,
    /// Version 2: verified / research_note / lead / known_untested.
    #[serde(default)]
    pub tier: String,
    /// code, instruction, button_sequence, memory, patch, note.
    #[serde(default)]
    pub kind: String,
    /// Readable steps, password or note text.
    #[serde(default)]
    pub text: String,
    /// The revision the entry was made for, in words.
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub sha1: String,
    #[serde(default)]
    pub sha256: String,
    /// Who tested it and how, when stated.
    #[serde(default)]
    pub tested: String,
    /// The full file name this revision has, when it differs from `game`.
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub identity_note: String,
    #[serde(default)]
    pub limitations: String,
    /// Bare screenshot file names kept beside the list (see
    /// [`KnownDiscovery::evidence_files`]).
    #[serde(default)]
    pub evidence: Vec<String>,
    /// "retroarch", "headless" or "none": where loading it was verified.
    #[serde(default)]
    pub loading: String,
    /// "verified", "partly", "not_reproduced" or "untested": playable exploration.
    #[serde(default)]
    pub exploration: String,
    /// Structured instructions for the research launcher, validated before use.
    #[serde(default)]
    pub launch: Option<KnownLaunch>,
    /// Why this cannot be explored in the emulator yet (e.g. a black screen).
    #[serde(default)]
    pub compat_issue: String,
    /// Higher = developer menus, test rooms and hidden content above ordinary cheats.
    #[serde(default, deserialize_with = "lenient_rank")]
    pub rank: i64,
    #[serde(default)]
    pub mystery: Option<KnownMystery>,
    #[serde(default)]
    pub provenance: Option<KnownProvenance>,
    /// Producer hints, display only: `retroarch_verified`, `emulator_verified`,
    /// `verified_no_launch`, `published_untested`, `documented`, `lead`.
    #[serde(default, deserialize_with = "lenient_text")]
    pub verification: String,
    /// `cheat_code`, `manual_steps` or `none`.
    #[serde(default, deserialize_with = "lenient_text")]
    pub activation_kind: String,
    /// Present on Restoration Vault entries only.
    #[serde(default, deserialize_with = "restoration::optional")]
    pub restoration: Option<KnownRestoration>,
    /// The Museum room this is an exhibit in; empty for an ordinary entry.
    #[serde(default, deserialize_with = "lenient_text")]
    pub section: String,
    /// What visiting it shows, in a sentence or two.
    #[serde(default, deserialize_with = "lenient_words")]
    pub unlocks: String,
    /// The story behind it, when one is written.
    #[serde(default, deserialize_with = "lenient_words")]
    pub story: String,
    /// `play` or `straight_in`: how Explore gets there.
    #[serde(default, deserialize_with = "lenient_text")]
    pub explore: String,
    /// Set by the loader, never read from the list: the entry's launch block
    /// was written for a newer EmuWiz and could not be read, so the entry is
    /// shown without a button instead of being dropped.
    #[serde(skip)]
    pub launch_unreadable: bool,
}

/// A bare picture file name that is safe to join to the evidence folder.
fn safe_picture(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.is_empty()
        && name.len() <= 120
        && !name.contains(['/', '\\'])
        && !name.starts_with('.')
        && !name.chars().any(char::is_control)
        && [".png", ".jpg", ".jpeg"].iter().any(|e| lower.ends_with(e))
}

/// Structured, data-only launch instructions. Never a script: every field is
/// checked by [`KnownLaunch::validate`] before anything uses it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct KnownLaunch {
    #[serde(default)]
    pub core: String,
    #[serde(default)]
    pub core_version: String,
    #[serde(default)]
    pub core_options: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub rom_sha1: String,
    /// The cheat stops the game booting if on from the start: Explore loads
    /// it switched off and the player switches it on with a key.
    #[serde(default)]
    pub cheat_after_boot: bool,
    /// SHA-256 of a saved starting point inside the discovery, kept as
    /// `evidence/<id>/session.state` beside the list. Empty when there is none.
    #[serde(default)]
    pub state_sha256: String,
    /// The complete SHA-256 of the exact core file it was verified with.
    #[serde(default)]
    pub core_sha256: String,
    #[serde(default)]
    pub verified_with: String,
    /// Fixed controller bindings (single-key objects), checked at launch.
    #[serde(default)]
    pub input_bindings: Vec<std::collections::BTreeMap<String, String>>,
    /// A list, or one text with a step on each line.
    #[serde(default, deserialize_with = "steps_or_text")]
    pub steps: Vec<String>,
    /// Ids of other entries (cheats) the exploration needs.
    #[serde(default)]
    pub needs: Vec<String>,
    /// The MAME machine (set) name, when `core` is `mame`. MAME itself checks
    /// every file of that exact set, so it takes the place of `rom_sha1`.
    #[serde(default)]
    pub machine: String,
    /// How the hidden feature is switched on, best first. Empty: the older
    /// behaviour, the fixed cheat file and the written steps.
    #[serde(default)]
    pub methods: Vec<LaunchMethod>,
    /// Memory changes Explore applies itself (verified cores only; see
    /// `launch_memory`). Older versions ignore this field.
    #[serde(default)]
    pub memory: Vec<super::launch_memory::LaunchMemory>,
}

/// A recipe written with one text in place of a list of steps is still read:
/// otherwise the whole entry would disappear from the list.
fn steps_or_text<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Steps {
        List(Vec<String>),
        Text(String),
    }
    Ok(match Steps::deserialize(from)? {
        Steps::List(steps) => steps,
        Steps::Text(text) => text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(String::from)
            .collect(),
    })
}

/// Why a launch block was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchRefusal {
    CoreName,
    OptionKey(String),
    OptionValue(String),
    TooManyOptions,
    RomHash,
    TooMuchText,
    /// The machine name of an arcade recipe is missing or not plain.
    Machine,
    /// The way it is switched on is malformed; says why.
    Method(String),
}

const MAX_LAUNCH_OPTIONS: usize = 16;
/// Steps are written instructions shown to a person, never run: long ones are fine.
const MAX_LAUNCH_TEXT: usize = 2000;

impl KnownLaunch {
    /// A core name is `name_libretro` in lowercase letters, digits and `_`;
    /// option keys and values are short plain words (no spaces, quotes,
    /// `=`, `/` or control characters); the ROM hash is a complete SHA-1.
    pub fn validate(&self) -> Result<(), LaunchRefusal> {
        let plain = |s: &str, extra: &str| {
            !s.is_empty()
                && s.len() <= 48
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
        };
        // The standalone programs a recipe may name; the rest are cores.
        let arcade = self.core == MAME;
        let standalone = arcade || ["pcsx2", "scummvm"].contains(&self.core.as_str());
        if !((standalone || self.core.ends_with("_libretro")) && plain(&self.core, "_")) {
            return Err(LaunchRefusal::CoreName);
        }
        if self.core_options.len() > MAX_LAUNCH_OPTIONS {
            return Err(LaunchRefusal::TooManyOptions);
        }
        for (key, value) in &self.core_options {
            if !plain(key, "_-") {
                return Err(LaunchRefusal::OptionKey(key.clone()));
            }
            if !plain(value, "_-.") {
                return Err(LaunchRefusal::OptionValue(value.clone()));
            }
        }
        let sha = self.rom_sha1.trim();
        if arcade {
            if !crate::arcade_mame_routing::is_probe_safe_set_name(&self.machine)
                || !plain(&self.core_version, ".")
            {
                return Err(LaunchRefusal::Machine);
            }
        } else if !(sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err(LaunchRefusal::RomHash);
        }
        if self
            .steps
            .iter()
            .chain(&self.needs)
            .any(|s| s.len() > MAX_LAUNCH_TEXT || s.chars().any(char::is_control))
            || self.steps.len() > 64
            || self.needs.len() > 16
        {
            return Err(LaunchRefusal::TooMuchText);
        }
        methods_problem(&self.methods).map_or(Ok(()), |why| Err(LaunchRefusal::Method(why)))
    }

    /// The way this build can switch the feature on by itself, if any.
    #[must_use]
    pub fn activation(&self) -> Option<&ActivationMethod> {
        usable(&self.core, &self.methods)
    }

    /// Whether the verification ran in real RetroArch, from the stated tool.
    pub fn verified_in_retroarch(&self) -> bool {
        self.verified_with.trim_start().starts_with("RetroArch")
    }
}

/// Where loading a discovery was verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadingLevel {
    RetroArch,
    Headless,
    NotStated,
}

/// How far playable exploration is verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplorationLevel {
    Verified,
    Partly,
    NotReproduced,
    Untested,
}

/// How an entry's revision relates to the user's game file. Only `Exact`
/// confirms compatibility; nothing else is ever applied or offered as
/// compatible, but all of it can be shown, labelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fit {
    /// The entry's complete SHA-1 is the file's complete SHA-1.
    Exact,
    /// The entry carries only a partial hash and it is the start of the
    /// file's SHA-1: a possible match, unverified.
    Partial,
    /// The entry names no hash, or the file's hash is not known: the same
    /// title, compatibility not established.
    Unchecked,
    /// The hashes differ: another revision of the game, incompatible.
    Other,
}

/// How much of the way into a discovery EmuWiz does for the player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ActivationWay {
    /// Explore switches the code on, starts the game and opens the feature.
    Automatic,
    /// Explore switches the code on and starts the game; the player takes the
    /// last steps shown on the card.
    Assisted,
    /// Steps to follow in the player's own emulator; Explore is not offered.
    Manual,
}

impl ActivationWay {
    pub const ALL: [Self; 3] = [Self::Automatic, Self::Assisted, Self::Manual];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "Automatic",
            Self::Assisted => "Assisted",
            Self::Manual => "Manual",
        }
    }

    /// One plain sentence for a card or a filter tooltip.
    #[must_use]
    pub fn explain(self) -> &'static str {
        match self {
            Self::Automatic => "Explore does everything: it opens the feature for you.",
            Self::Assisted => "Explore starts the game with the code on; you take the last steps.",
            Self::Manual => "You follow the steps in your own emulator.",
        }
    }
}

/// The numbers the Museum quotes, always counted the same way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MuseumCounts {
    /// Every discovery in the list, however far it is established.
    pub documented: usize,
    /// Those that were tested and shown to work.
    pub verified: usize,
    /// Those Explore can open (verified, with a recipe this EmuWiz can run).
    pub launchable: usize,
    /// Verified for the exact file the player owns.
    pub verified_for_you: usize,
    /// Of those, the ones Explore can open.
    pub playable_for_you: usize,
    /// Same game or a partial hash match, not yet shown to fit the player's copy.
    pub possible_for_you: usize,
    /// Entries to be followed by hand.
    pub manual: usize,
    /// Entries Explore starts (Automatic or Assisted).
    pub needs_no_manual_start: usize,
}

impl MuseumCounts {
    /// The one sentence for the top of the Museum.
    #[must_use]
    pub fn sentence(&self) -> String {
        format!(
            "{} discoveries are documented; {} are verified and {} of those can be opened by Explore. {} are verified for your own copies ({} playable now).",
            self.documented,
            self.verified,
            self.launchable,
            self.verified_for_you,
            self.playable_for_you
        )
    }
}

/// How a discovery can be experienced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Explore opens it in a disposable session.
    OpensByItself,
    /// Written steps a person follows in their own emulator.
    Guided,
    /// Described only; launch support is still to come.
    Documented,
}

impl Access {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::OpensByItself => "Explore opens this for you",
            Self::Guided => "Guided: follow the steps in your own emulator",
            Self::Documented => "Documented: waiting for launch support",
        }
    }
}

/// How far an entry is established, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Verified,
    ResearchNote,
    Lead,
    KnownUntested,
}

impl Tier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Verified => "Verified",
            Self::ResearchNote => "Research finding",
            Self::Lead => "Unresolved lead",
            Self::KnownUntested => NOT_TESTED_LABEL,
        }
    }
}

/// Whether an entry was seen working. The one pair of words every page uses
/// for a discovery: only the verified tier is [`Proof::Verified`]; a research
/// finding, a lead, a published code nobody tested here and an entry of an
/// unknown tier are all [`Proof::Experimental`]. Whether an entry fits the
/// player's own copy is a separate fact ([`Fit`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Proof {
    Verified,
    Experimental,
}

impl Proof {
    pub fn label(self) -> &'static str {
        match self {
            Self::Verified => "Verified",
            Self::Experimental => "Experimental",
        }
    }

    /// The heading of a list of such entries.
    pub fn heading(self) -> &'static str {
        match self {
            Self::Verified => "Verified",
            Self::Experimental => "Experimental (not verified)",
        }
    }
}

impl Tier {
    pub fn proof(self) -> Proof {
        match self {
            Self::Verified => Proof::Verified,
            Self::ResearchNote | Self::Lead | Self::KnownUntested => Proof::Experimental,
        }
    }
}

impl KnownDiscovery {
    /// Verified only for the verified tier; anything else, an unknown tier
    /// included, is experimental.
    pub fn proof(&self) -> Proof {
        self.tier().map_or(Proof::Experimental, Tier::proof)
    }

    /// Version 1 entries carry only a status; those marked untested are the
    /// "known, not tested" tier.
    pub fn tier(&self) -> Option<Tier> {
        match (self.tier.as_str(), self.status.as_str()) {
            ("verified", _) => Some(Tier::Verified),
            ("research_note", _) => Some(Tier::ResearchNote),
            ("lead", _) => Some(Tier::Lead),
            ("known_untested", _) | ("", "published_untested") => Some(Tier::KnownUntested),
            _ => None,
        }
    }

    /// Compares the entry's revision hash with the file's SHA-1, case ignored.
    /// A partial hash (8 or more hex digits) is never `Exact`: it can only be
    /// `Partial` (a possible match) or `Other` (it is not the file's prefix).
    pub fn fit(&self, file_sha1: Option<&str>) -> Fit {
        fn hex(hash: &str, min: usize) -> Option<String> {
            let hash = hash.trim().to_ascii_lowercase();
            (hash.len() >= min && hash.len() <= 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
                .then_some(hash)
        }
        match (hex(&self.sha1, 8), file_sha1.and_then(|f| hex(f, 40))) {
            (Some(entry), Some(file)) if entry.len() == 40 => {
                if entry == file {
                    Fit::Exact
                } else {
                    Fit::Other
                }
            }
            (Some(entry), Some(file)) => {
                if file.starts_with(&entry) {
                    Fit::Partial
                } else {
                    Fit::Other
                }
            }
            _ => Fit::Unchecked,
        }
    }

    /// Screenshot names that are safe to join to the evidence folder: bare
    /// file names ending png/jpg/jpeg, no directories, no `..`, no control
    /// characters.
    pub fn evidence_files(&self) -> Vec<&str> {
        self.evidence
            .iter()
            .map(String::as_str)
            .filter(|name| safe_picture(name))
            .take(24)
            .collect()
    }

    /// Whether the entry belongs to a Museum group. The groups are
    /// independent filters: a discovery can be playable and still have an
    /// unsolved side, and is found under either.
    pub fn has_kind(&self, kind: MuseumKind) -> bool {
        let limited = !self.compat_issue.trim().is_empty();
        let playable = !limited && self.playable_gap().is_none();
        let mystery = self.mystery.is_some() || self.tier() == Some(Tier::Lead);
        match kind {
            MuseumKind::Limited => limited,
            MuseumKind::Playable => playable,
            MuseumKind::Mystery => mystery,
            MuseumKind::Documented => !limited && !playable && !mystery,
        }
    }

    /// Every group this entry belongs to (at least one).
    pub fn kinds(&self) -> Vec<MuseumKind> {
        MuseumKind::ALL
            .into_iter()
            .filter(|k| self.has_kind(*k))
            .collect()
    }

    /// The most important group, for places that show only one.
    pub fn kind(&self) -> MuseumKind {
        [
            MuseumKind::Limited,
            MuseumKind::Playable,
            MuseumKind::Mystery,
        ]
        .into_iter()
        .find(|k| self.has_kind(*k))
        .unwrap_or(MuseumKind::Documented)
    }

    /// Whether the discovery's recipe was verified in real RetroArch. A
    /// complete recipe alone does not say activation worked through EmuWiz.
    pub fn recipe_verified_in_retroarch(&self) -> bool {
        self.verification == "retroarch_verified"
            || self
                .launch
                .as_ref()
                .is_some_and(KnownLaunch::verified_in_retroarch)
    }

    /// Why a verified entry cannot be opened from the Museum yet, or `None`
    /// when it can (verified, with a complete, valid launch recipe). Not
    /// verified entries have no such gap: they are simply not playable.
    pub fn playable_gap(&self) -> Option<&'static str> {
        if self.tier() != Some(Tier::Verified) {
            return Some("Not verified yet");
        }
        let by_itself = self
            .launch
            .as_ref()
            .is_some_and(|l| l.validate().is_ok() && l.activation().is_some());
        // A recipe that needs steps this build cannot carry out.
        if !by_itself
            && let Some(launch) = &self.launch
            && (launch.core == MAME || !launch.methods.is_empty())
        {
            return Some("EmuWiz cannot open this one by itself yet");
        }
        // Checked in the test host only: shown as verified, never as openable.
        if self.verification == "emulator_verified" && !by_itself {
            return Some("Verified in the test host, not launchable yet");
        }
        if self.launch_unreadable {
            return Some("Needs a newer EmuWiz to open it");
        }
        match &self.launch {
            None => Some("No launch recipe yet"),
            Some(launch) => match launch.validate() {
                Ok(()) => None,
                Err(LaunchRefusal::CoreName) => {
                    Some("Needs an emulator this EmuWiz does not know yet")
                }
                Err(LaunchRefusal::RomHash) => {
                    Some("The launch recipe is incomplete (no game-file hash yet)")
                }
                Err(_) => Some("The launch recipe could not be read by this EmuWiz"),
            },
        }
    }

    /// How this discovery can be experienced today.
    #[must_use]
    pub fn access(&self) -> Access {
        if self.has_kind(MuseumKind::Playable) {
            Access::OpensByItself
        } else if self.launch.as_ref().is_some_and(|l| !l.steps.is_empty())
            || (!self.text.trim().is_empty() && self.tier() == Some(Tier::Verified))
        {
            Access::Guided
        } else {
            Access::Documented
        }
    }

    /// How much of the way into this discovery EmuWiz does for the player, in
    /// the words the Museum shows. Explore uses the same rule, so the label
    /// never promises more than the button does.
    #[must_use]
    pub fn activation_way(&self) -> ActivationWay {
        if self.has_kind(MuseumKind::Playable) {
            // Memory changes Explore applies itself, with nothing left for the player to do.
            let by_memory = self.launch.as_ref().is_some_and(|l| {
                !l.memory.is_empty()
                    && l.steps.is_empty()
                    && super::launch_memory::memory_support(&l.core, &l.memory).is_ok()
            });
            // Only a shipped starting point (or a start number) lands inside the
            // feature; a code switched on at boot still leaves steps to the player.
            let starts_there = by_memory
                || self.explore == "straight_in"
                || self.launch.as_ref().is_some_and(|l| {
                    !l.state_sha256.trim().is_empty() || l.core_options.contains_key("start-number")
                });
            if starts_there {
                ActivationWay::Automatic
            } else {
                ActivationWay::Assisted
            }
        } else {
            ActivationWay::Manual
        }
    }

    /// The label for this machine: a saved starting point only loads in the
    /// core build it was made with, so with a different (or unknown) installed
    /// core an exhibit that is Automatic elsewhere is Assisted here, and Explore
    /// then says plainly that the game starts from the beginning.
    #[must_use]
    pub fn activation_way_on(&self, installed_core_sha256: Option<&str>) -> ActivationWay {
        let way = self.activation_way();
        let Some(launch) = self.launch.as_ref() else {
            return way;
        };
        let by_state = !launch.state_sha256.trim().is_empty();
        let core_fits = installed_core_sha256
            .is_some_and(|c| c.trim().eq_ignore_ascii_case(launch.core_sha256.trim()));
        if way == ActivationWay::Automatic && by_state && !core_fits {
            ActivationWay::Assisted
        } else {
            way
        }
    }

    /// The compatibility limit, when Explore must not be offered.
    pub fn compat_limit(&self) -> Option<&str> {
        Some(self.compat_issue.trim()).filter(|s| !s.is_empty())
    }

    pub fn loading_level(&self) -> LoadingLevel {
        match self.loading.as_str() {
            "retroarch" => LoadingLevel::RetroArch,
            "headless" => LoadingLevel::Headless,
            _ if self
                .launch
                .as_ref()
                .is_some_and(KnownLaunch::verified_in_retroarch) =>
            {
                LoadingLevel::RetroArch
            }
            _ if self.status.starts_with("verified_in_") => LoadingLevel::Headless,
            _ => LoadingLevel::NotStated,
        }
    }

    pub fn exploration_level(&self) -> ExplorationLevel {
        match self.exploration.as_str() {
            "verified" => ExplorationLevel::Verified,
            "partly" => ExplorationLevel::Partly,
            "not_reproduced" => ExplorationLevel::NotReproduced,
            _ => ExplorationLevel::Untested,
        }
    }

    /// Where to put the code, in plain words, for the formats the Cheats side does not
    /// already explain (ZX Spectrum POKEs, WHDLoad settings, the VICE monitor). RetroArch,
    /// GameShark, Action Replay and memory codes are explained by `cheat_placement`.
    pub fn where_it_goes_here(&self) -> Option<&'static str> {
        let format = self.native.as_ref()?.format.as_str();
        match format {
            "zx_poke" => Some(
                "In your ZX Spectrum emulator, load the game, then open its Poke or Cheat \
                 window (in Fuse: Machine, then Poke Memory) and enter each POKE line. \
                 Some games need the POKE entered after the loading screen.",
            ),
            "whdload_tooltype" => Some(
                "Add this to the game's WHDLoad launcher as a tool type: select the game's \
                 icon, choose Information, then New under Tool Types, and type it in as one line.",
            ),
            "whdload_ws_config" => Some(
                "Add this line to the game's WHDLoad configuration (the .slave settings \
                 file the launcher reads), then start the game again.",
            ),
            "vice_monitor" => Some(
                "In VICE, open the monitor (Alt+H), type these commands one line at a time, \
                 then leave the monitor to carry on playing.",
            ),
            _ => None,
        }
    }

    /// The code text, when there is one (some entries are notes only).
    pub fn code(&self) -> Option<&str> {
        self.native
            .as_ref()
            .map(|native| native.code.as_str())
            .filter(|code| !code.is_empty())
    }
}

#[derive(Debug, Deserialize)]
struct DiscoveriesFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    entries: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownDiscoveries {
    entries: Vec<KnownDiscovery>,
    /// Entries in the file that were not understood.
    pub skipped: usize,
    index: matching::MatchIndex,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KnownDiscoveriesError {
    Unreadable(String),
    TooLarge,
    NotADiscoveriesFile(String),
    UnsupportedVersion(u32),
}

impl std::fmt::Display for KnownDiscoveriesError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(why) => write!(formatter, "the file could not be read: {why}"),
            Self::TooLarge => write!(formatter, "the file is too large to be a discoveries list"),
            Self::NotADiscoveriesFile(why) => {
                write!(formatter, "this is not a discoveries list: {why}")
            }
            Self::UnsupportedVersion(version) => {
                write!(
                    formatter,
                    "discoveries list version {version} is not supported"
                )
            }
        }
    }
}

impl std::error::Error for KnownDiscoveriesError {}

/// Reads the file at `path` in place. Never writes, never follows a link out
/// of a plain file, and keeps every entry with a tier it understands.
pub fn load_known_discoveries(path: &Path) -> Result<KnownDiscoveries, KnownDiscoveriesError> {
    parse_known_discoveries(&read_list_bytes(path)?)
}

fn read_list_bytes(path: &Path) -> Result<Vec<u8>, KnownDiscoveriesError> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| KnownDiscoveriesError::Unreadable(error.to_string()))?;
    if !metadata.is_file() {
        return Err(KnownDiscoveriesError::Unreadable(
            "not a plain file".to_string(),
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|error| KnownDiscoveriesError::Unreadable(error.to_string()))?
        .take(KNOWN_DISCOVERIES_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| KnownDiscoveriesError::Unreadable(error.to_string()))?;
    if bytes.len() as u64 > KNOWN_DISCOVERIES_MAX_BYTES {
        return Err(KnownDiscoveriesError::TooLarge);
    }
    Ok(bytes)
}

/// What a refresh changed, for showing before and after.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshReport {
    /// Entries per group (see [`MuseumKind::ALL`]) in the file replaced, when
    /// there was a readable one.
    pub before: Option<(usize, [usize; 4])>,
    /// Whether a list was in place and is now kept as the previous list
    /// (true even when it could not be read as a list).
    pub previous_kept: bool,
    pub after: (usize, [usize; 4]),
    pub skipped: usize,
    /// Screenshots brought over from beside the new list.
    pub pictures: usize,
}

/// The name of the kept copy of the list a refresh replaced.
pub const PREVIOUS_LIST_NAME: &str = "index.json.previous";

/// Create `folder/<stem>.<pid>.<nanos>.tmp` exclusively (never following or
/// truncating an existing path, so a planted link cannot be written through),
/// fill it, flush it and return its path. The caller renames it into place.
fn stage_private(
    folder: &Path,
    stem: &str,
    bytes: &[u8],
) -> Result<std::path::PathBuf, KnownDiscoveriesError> {
    use std::io::Write;
    let io = |e: std::io::Error| KnownDiscoveriesError::Unreadable(e.to_string());
    for attempt in 0..8u32 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let path = folder.join(format!(
            ".{stem}.{}.{nanos}.{attempt}.tmp",
            std::process::id()
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&path) {
            Ok(mut file) => {
                let done = file.write_all(bytes).and_then(|()| file.sync_all());
                if let Err(error) = done {
                    let _ = std::fs::remove_file(&path);
                    return Err(io(error));
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io(error)),
        }
    }
    Err(KnownDiscoveriesError::Unreadable(
        "could not create a private staging file".to_string(),
    ))
}

/// Replace the list at `dest` with the list at `source`, but only if `source`
/// loads cleanly and has entries. Whatever is at `dest` now (even a list that
/// no longer parses) is first kept byte for byte as [`PREVIOUS_LIST_NAME`]
/// beside it (one step of Undo), and the new list is put in place atomically,
/// so a failure leaves the old list untouched.
pub fn refresh_known_discoveries(
    source: &Path,
    dest: &Path,
) -> Result<RefreshReport, KnownDiscoveriesError> {
    let io = |e: std::io::Error| KnownDiscoveriesError::Unreadable(e.to_string());
    let bytes = read_list_bytes(source)?;
    let new = parse_known_discoveries(&bytes)?;
    if new.is_empty() {
        return Err(KnownDiscoveriesError::NotADiscoveriesFile(
            "it has no usable entries".to_string(),
        ));
    }
    let folder = dest
        .parent()
        .ok_or_else(|| KnownDiscoveriesError::Unreadable("the list has no folder".to_string()))?;
    std::fs::create_dir_all(folder).map_err(io)?;
    // A missing list is a first install; anything else that cannot be read
    // as a plain file is refused rather than replaced.
    let old_bytes = match std::fs::symlink_metadata(dest) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io(e)),
        Ok(_) => Some(read_list_bytes(dest)?),
    };
    let before = old_bytes
        .as_deref()
        .and_then(|b| parse_known_discoveries(b).ok())
        .map(|old| (old.len(), old.kind_counts()));
    let staged = stage_private(folder, "index.json", &bytes)?;
    if let Some(old_bytes) = &old_bytes {
        let previous_staged = match stage_private(folder, "index.json.previous", old_bytes) {
            Ok(path) => path,
            Err(error) => {
                let _ = std::fs::remove_file(&staged);
                return Err(error);
            }
        };
        if let Err(error) = std::fs::rename(&previous_staged, folder.join(PREVIOUS_LIST_NAME)) {
            let _ = std::fs::remove_file(&previous_staged);
            let _ = std::fs::remove_file(&staged);
            return Err(io(error));
        }
    }
    if let Err(error) = std::fs::rename(&staged, dest) {
        let _ = std::fs::remove_file(&staged);
        return Err(io(error));
    }
    let pictures = copy_evidence(source, folder, &new);
    Ok(RefreshReport {
        pictures,
        before,
        previous_kept: old_bytes.is_some(),
        after: (new.len(), new.kind_counts()),
        skipped: new.skipped,
    })
}

/// The largest screenshot brought over by a refresh.
const MAX_EVIDENCE_COPY: u64 = 8 * 1024 * 1024;
/// The file name of a saved starting point, from its SHA-256. Named after its
/// contents so a refresh never replaces one that Undo's list still names.
pub fn session_state_name(sha256: &str) -> Option<String> {
    let hash = sha256.trim().to_ascii_lowercase();
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("session-{}.state", &hash[..16]))
}
/// The largest saved starting point copied or loaded.
pub const MAX_SESSION_STATE_BYTES: u64 = 64 * 1024 * 1024;

/// Copies the screenshots and saved starting points the new list names, from `evidence/<id>/<name>`
/// beside `source` to the same place beside the installed list. Best effort:
/// a picture that is missing or not a plain file inside that folder is left
/// out, links are never followed or written through, and nothing is deleted.
fn copy_evidence(source: &Path, folder: &Path, list: &KnownDiscoveries) -> usize {
    let Some(from) = source
        .parent()
        .and_then(|p| std::fs::canonicalize(p.join("evidence")).ok())
    else {
        return 0;
    };
    // Makes `path` a real folder and holds it open. Writes go through the
    // handle, so swapping the folder for a link afterwards cannot redirect them.
    let real_folder = |path: &Path| {
        let _ = std::fs::create_dir(path);
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        std::os::unix::fs::OpenOptionsExt::custom_flags(
            &mut options,
            libc::O_DIRECTORY | libc::O_NOFOLLOW,
        );
        options.open(path).ok()
    };
    let held = |dir: &std::fs::File| {
        use std::os::fd::AsRawFd as _;
        std::path::PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
    };
    let to = folder.join("evidence");
    let mut copied = 0;
    for entry in &list.entries {
        let id = entry.id.as_str();
        let safe_id = !id.is_empty()
            && id.len() <= 64
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !safe_id {
            continue;
        }
        let state = entry
            .launch
            .as_ref()
            .and_then(|l| session_state_name(&l.state_sha256))
            .map(|name| (name, MAX_SESSION_STATE_BYTES, false));
        let pictures = entry
            .evidence_files()
            .into_iter()
            .map(|name| (name.to_string(), MAX_EVIDENCE_COPY, true));
        for (name, cap, picture) in pictures.chain(state) {
            let name = name.as_str();
            let path = from.join(id).join(name);
            let plain = std::fs::symlink_metadata(&path)
                .is_ok_and(|m| m.file_type().is_file() && m.len() <= cap);
            if !plain || !std::fs::canonicalize(&path).is_ok_and(|p| p.starts_with(&from)) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let Some(parent) = real_folder(&to) else {
                continue;
            };
            let Some(opened) = real_folder(&held(&parent).join(id)) else {
                continue;
            };
            let dest = held(&opened);
            let Ok(staged) = stage_private(&dest, "picture", &bytes) else {
                continue;
            };
            if std::fs::rename(&staged, dest.join(name)).is_ok() {
                copied += usize::from(picture);
            } else {
                let _ = std::fs::remove_file(&staged);
            }
        }
    }
    copied
}

/// Put the list kept by the last refresh back. The list being replaced is
/// not kept: this is one step of Undo.
pub fn undo_refresh(dest: &Path) -> Result<(), KnownDiscoveriesError> {
    let io = |e: std::io::Error| KnownDiscoveriesError::Unreadable(e.to_string());
    let folder = dest
        .parent()
        .ok_or_else(|| KnownDiscoveriesError::Unreadable("the list has no folder".to_string()))?;
    let previous = folder.join(PREVIOUS_LIST_NAME);
    // The kept list is the person's own earlier file, restored as it was
    // even if it is one this version cannot read; it only has to be a plain file.
    read_list_bytes(&previous)?;
    std::fs::rename(&previous, dest).map_err(io)
}

/// An entry that only fails to read because of its `launch` block, read again
/// without it and marked `launch_unreadable`. `None` when the launch is not the
/// cause (then the entry really is unreadable).
fn unreadable_launch(mut value: serde_json::Value) -> Option<KnownDiscovery> {
    value.as_object_mut()?.remove("launch")?;
    let mut entry = serde_json::from_value::<KnownDiscovery>(value).ok()?;
    entry.launch_unreadable = true;
    Some(entry)
}

pub fn parse_known_discoveries(bytes: &[u8]) -> Result<KnownDiscoveries, KnownDiscoveriesError> {
    let file: DiscoveriesFile = serde_json::from_slice(bytes)
        .map_err(|error| KnownDiscoveriesError::NotADiscoveriesFile(error.to_string()))?;
    if !(1..=2).contains(&file.version) {
        return Err(KnownDiscoveriesError::UnsupportedVersion(file.version));
    }
    let mut kept = Vec::new();
    let mut skipped = 0usize;
    for value in file.entries {
        let entry = match serde_json::from_value::<KnownDiscovery>(value.clone()) {
            Ok(entry) => Some(entry),
            // A launch block in a shape this version does not know (a newer
            // list): keep the exhibit, minus its launch, with its button off.
            Err(_) => unreadable_launch(value),
        };
        match entry {
            Some(entry) if entry.tier().is_some() && kept.len() < KNOWN_DISCOVERIES_MAX_ENTRIES => {
                kept.push(entry)
            }
            _ => skipped += 1,
        }
    }
    Ok(KnownDiscoveries {
        index: matching::MatchIndex::build(&kept),
        entries: kept,
        skipped,
    })
}

/// Game-file extensions that may trail a loose, unidentified file's name.
const GAME_FILE_EXTENSIONS: &[&str] = &[
    "md", "smd", "gen", "bin", "32x", "sms", "gg", "gb", "gbc", "gba", "nes", "fds", "sfc", "smc",
    "snes", "z64", "n64", "v64", "ndd", "nds", "3ds", "iso", "cue", "chd", "gcm", "rvz", "wbfs",
    "pce", "a26", "a78", "lnx", "j64", "ws", "wsc", "ngp", "ngc", "vb", "d64", "t64", "tap", "tzx",
    "z80", "sna", "adf", "adz", "dsk", "ipf", "trd", "scl", "st", "stx", "msa", "crt", "lha",
    "lzx", "hdf", "zip", "7z", "rar",
];

/// The name without one trailing known game-file extension ("Comix Zone
/// (USA).md" -> "Comix Zone (USA)"). Only an allowlisted extension after a
/// non-empty name is cut; any other dot in a title is part of the title.
fn without_game_extension(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext))
            if !stem.trim().is_empty()
                && GAME_FILE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) =>
        {
            stem
        }
        _ => name,
    }
}

fn normalise(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

impl KnownDiscoveries {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Entries whose game, title, system or category contains every word of
    /// `query` (any order, any case). An empty query lists the first `limit`.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&KnownDiscovery> {
        self.browse(query, None, limit)
    }

    /// The numbers every Museum page quotes, from one place. `fits` is each
    /// entry's fit with the player's library (entries not in it: `Other`).
    pub fn counts(&self, fits: &dyn Fn(&KnownDiscovery) -> Fit) -> MuseumCounts {
        let mut c = MuseumCounts {
            documented: self.entries.len(),
            ..MuseumCounts::default()
        };
        for e in &self.entries {
            let verified = e.tier() == Some(Tier::Verified);
            c.verified += usize::from(verified);
            let launchable = e.has_kind(MuseumKind::Playable);
            c.launchable += usize::from(launchable);
            match fits(e) {
                Fit::Exact if verified => {
                    c.verified_for_you += 1;
                    c.playable_for_you += usize::from(launchable);
                }
                Fit::Partial | Fit::Unchecked => c.possible_for_you += 1,
                _ => {}
            }
            match e.activation_way() {
                ActivationWay::Manual => c.manual += 1,
                _ => c.needs_no_manual_start += 1,
            }
        }
        c
    }

    /// How many entries fall in each Museum group.
    pub fn kind_counts(&self) -> [usize; 4] {
        let mut counts = [0; 4];
        for entry in &self.entries {
            for (i, kind) in MuseumKind::ALL.iter().enumerate() {
                if entry.has_kind(*kind) {
                    counts[i] += 1;
                }
            }
        }
        counts
    }

    /// The systems in the list with their entry counts, biggest first.
    pub fn systems(&self) -> Vec<(String, usize)> {
        let mut counts: std::collections::BTreeMap<&str, usize> = Default::default();
        for entry in &self.entries {
            if !entry.system.trim().is_empty() {
                *counts.entry(entry.system.as_str()).or_default() += 1;
            }
        }
        let mut list: Vec<(String, usize)> = counts
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        list
    }

    /// A few playable discoveries to show first: real-RetroArch ones before
    /// the rest, then by rank, one per game, spread over systems.
    pub fn featured(&self, limit: usize) -> Vec<&KnownDiscovery> {
        let mut playable: Vec<&KnownDiscovery> = self
            .entries
            .iter()
            .filter(|entry| entry.has_kind(MuseumKind::Playable))
            .collect();
        playable.sort_by_key(|entry| {
            (
                !entry
                    .launch
                    .as_ref()
                    .is_some_and(KnownLaunch::verified_in_retroarch),
                std::cmp::Reverse(entry.rank),
            )
        });
        let mut games = std::collections::HashSet::new();
        let mut per_system: std::collections::HashMap<&str, usize> = Default::default();
        let mut out = Vec::new();
        for entry in playable {
            let seen = per_system.entry(entry.system.as_str()).or_default();
            if *seen >= 2 || !games.insert((entry.system.as_str(), normalise(&entry.game))) {
                continue;
            }
            *seen += 1;
            out.push(entry);
            if out.len() >= limit {
                break;
            }
        }
        out
    }

    /// Entries matching every word of `query`, only those of `kind` when given.
    pub fn browse(
        &self,
        query: &str,
        kind: Option<MuseumKind>,
        limit: usize,
    ) -> Vec<&KnownDiscovery> {
        self.browse_in(query, kind, None, limit)
    }

    /// Every entry, in the list's own order.
    pub fn iter(&self) -> impl Iterator<Item = &KnownDiscovery> {
        self.entries.iter()
    }

    /// How many entries are verified and how many experimental: together,
    /// every entry of the list.
    pub fn proof_counts(&self) -> (usize, usize) {
        let verified = (self.entries.iter())
            .filter(|entry| entry.proof() == Proof::Verified)
            .count();
        (verified, self.entries.len() - verified)
    }

    /// Like [`Self::browse`], also only entries of one exact `system` name.
    pub fn browse_in(
        &self,
        query: &str,
        kind: Option<MuseumKind>,
        system: Option<&str>,
        limit: usize,
    ) -> Vec<&KnownDiscovery> {
        self.browse_proved(query, kind, system, None, limit)
    }

    /// Like [`Self::browse_in`], also only verified or only experimental
    /// entries.
    pub fn browse_proved(
        &self,
        query: &str,
        kind: Option<MuseumKind>,
        system: Option<&str>,
        proof: Option<Proof>,
        limit: usize,
    ) -> Vec<&KnownDiscovery> {
        let words: Vec<String> = query.split_whitespace().map(normalise).collect();
        let mut found: Vec<&KnownDiscovery> = self
            .entries
            .iter()
            .filter(|entry| kind.is_none_or(|k| entry.has_kind(k)))
            .filter(|entry| proof.is_none_or(|p| entry.proof() == p))
            .filter(|entry| system.is_none_or(|name| entry.system == name))
            .filter(|entry| {
                let hay = normalise(&format!(
                    "{} {} {} {} {} {} {}",
                    entry.game,
                    entry.title,
                    entry.system,
                    entry.category,
                    entry.text,
                    entry.revision,
                    entry.sha1
                ));
                words
                    .iter()
                    .all(|word| word.is_empty() || hay.contains(word))
            })
            .collect();
        found.sort_by_key(|entry| (entry.tier(), std::cmp::Reverse(entry.rank)));
        found.truncate(limit);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"{"version":1,"entries":[
      {"id":"a","system":"Sega - Mega Drive - Genesis","game":"Ristar (USA, Europe)","category":"level_select","title":"Round select","native":{"format":"retroarch_cht","code":"ATBT-AA5G+A4GA-L5EW"},"status":"published_untested"},
      {"id":"b","system":"Sega - Mega Drive - Genesis","game":"Ristar (Japan)","category":"debug_menu","title":"Debug","native":{"format":"retroarch_cht","code":""},"status":"published_untested"},
      {"id":"c","system":"Sega - Mega Drive - Genesis","game":"Sonic The Hedgehog 2 (World)","title":"x","status":"emulator_tested"},
      {"id":"d","game":"no system","status":"published_untested"}
    ]}"#;

    const V2: &str = r#"{"version":2,"entries":[
      {"id":"v","system":"Sega - Mega Drive - Genesis","game":"Addams Family, The (USA) (Beta)","tier":"verified","kind":"button_sequence","title":"Room warp","text":"Pause, then A+B.","revision":"USA beta","sha1":"34deb427aaaa","tested":"emulator"},
      {"id":"n","system":"Sega - Mega Drive - Genesis","game":"The Addams Family","file_name":"Addams Family, The (USA) (Beta)","tier":"research_note","kind":"note","title":"Summary","text":"Test string found."},
      {"id":"l","system":"Sega - Mega Drive - Genesis","game":"Addams Family, The (USA) (Beta)","tier":"lead","kind":"note","title":"Open","text":"Hint parser."},
      {"id":"u","system":"Sega - Mega Drive - Genesis","game":"Addams Family, The (USA) (Beta)","tier":"known_untested","kind":"code","title":"Published","native":{"format":"retroarch_cht","code":"1234"}},
      {"id":"x","system":"Sega - Mega Drive - Genesis","game":"G","tier":"made_up","title":"?"}
    ]}"#;

    fn find<'a>(
        list: &'a KnownDiscoveries,
        platform: &str,
        name: &str,
        sha1: Option<&str>,
    ) -> Vec<DiscoveryMatch<'a>> {
        list.for_game(&KnownGame {
            platform: platform.into(),
            file_name: name.into(),
            sha1s: sha1.map(str::to_string).into_iter().collect(),
            content_hashed: sha1.is_some(),
            ..KnownGame::default()
        })
    }

    fn list() -> KnownDiscoveries {
        parse_known_discoveries(FILE.as_bytes()).unwrap()
    }

    fn v2() -> KnownDiscoveries {
        parse_known_discoveries(V2.as_bytes()).unwrap()
    }

    #[test]
    fn only_the_verified_tier_is_verified_and_everything_else_is_experimental() {
        let proof = |tier: &str, status: &str| {
            let entry: KnownDiscovery = serde_json::from_value(serde_json::json!({
                "system": "S", "game": "G", "title": "T", "kind": "code",
                "tier": tier, "status": status, "verification": "retroarch_verified",
            }))
            .unwrap();
            entry.proof()
        };
        assert_eq!(proof("verified", ""), Proof::Verified);
        // A research finding, a lead, a published code, a tier this version
        // does not know, and an entry that only claims a verification.
        for (tier, status) in [
            ("research_note", ""),
            ("lead", ""),
            ("known_untested", ""),
            ("", "published_untested"),
            ("confirmed", ""),
            ("", "confirmed_by_owner"),
            ("", ""),
        ] {
            assert_eq!(proof(tier, status), Proof::Experimental, "{tier} {status}");
        }
        assert_eq!(Proof::Experimental.heading(), "Experimental (not verified)");
        assert!(Proof::Verified < Proof::Experimental);
    }

    #[test]
    fn every_entry_is_counted_once_and_can_be_browsed_by_its_proof() {
        let list = parse_known_discoveries(V2.as_bytes()).unwrap();
        let (verified, experimental) = list.proof_counts();
        assert_eq!((verified, experimental), (1, list.len() - 1));
        let ids = |proof| -> Vec<&str> {
            (list.browse_proved("", None, None, proof, 99).into_iter())
                .map(|entry| entry.id.as_str())
                .collect()
        };
        assert_eq!(ids(Some(Proof::Verified)), ["v"]);
        assert_eq!(ids(Some(Proof::Experimental)).len(), experimental);
        assert!(!ids(Some(Proof::Experimental)).contains(&"v"));
        assert_eq!(ids(None).len(), list.len());
        assert_eq!(list.iter().count(), list.len());
    }

    #[test]
    fn a_version_1_list_keeps_only_untested_entries_and_counts_the_rest() {
        let list = list();
        assert_eq!(list.len(), 2);
        assert_eq!(list.skipped, 2);
        assert!(
            list.search("", 10)
                .iter()
                .all(|entry| entry.tier() == Some(Tier::KnownUntested))
        );
    }

    #[test]
    fn a_game_gets_entries_only_for_its_title_and_system() {
        let list = list();
        let found = find(&list, "Mega Drive", "ristar (usa, europe)", None);
        // Its own edition first, then the other region's, said to be one.
        assert_eq!(found[0].entry.id, "a");
        assert_eq!(found[0].gap, Some(MatchGap::NoChecksum));
        assert_eq!(found[1].entry.id, "b");
        assert!(found[1].gap.as_ref().unwrap().other_version());
        assert_eq!(found.len(), 2);
        // A title that only begins the same, another system, or no system.
        assert!(find(&list, "Mega Drive", "Ristar 2 (USA)", None).is_empty());
        assert!(find(&list, "SNES", "Ristar (USA, Europe)", None).is_empty());
        assert!(find(&list, "not a system", "Ristar (USA, Europe)", None).is_empty());
    }

    #[test]
    fn search_needs_every_word_in_any_order_and_notes_have_no_code() {
        let list = list();
        assert_eq!(list.search("round ristar", 10).len(), 1);
        assert!(list.search("round zelda", 10).is_empty());
        let note = list.search("debug", 10);
        assert_eq!(note.len(), 1);
        assert_eq!(note[0].code(), None);
    }

    #[test]
    fn every_tier_is_kept_shown_best_first_and_an_unknown_tier_is_counted() {
        let list = v2();
        assert_eq!(list.len(), 4);
        assert_eq!(list.skipped, 1);
        let tiers: Vec<_> = find(&list, "Mega Drive", "Addams Family, The (USA) (Beta)", None)
            .iter()
            .map(|found| found.entry.tier().unwrap())
            .collect();
        // The research note names the game differently but carries the exact
        // file name, so it is found too; verified comes first, untested last.
        assert_eq!(
            tiers,
            [
                Tier::Verified,
                Tier::ResearchNote,
                Tier::Lead,
                Tier::KnownUntested
            ]
        );
    }

    #[test]
    fn readable_instructions_and_the_revision_survive_and_are_searchable() {
        let list = v2();
        let verified = list.search("room warp", 5);
        assert_eq!(verified[0].text, "Pause, then A+B.");
        assert_eq!(verified[0].revision, "USA beta");
        assert_eq!(verified[0].code(), None);
        // The revision hash and the steps are searchable too.
        assert_eq!(list.search("34deb427", 5).len(), 1);
        assert_eq!(list.search("pause then", 5).len(), 1);
        assert_eq!(Tier::Verified.label(), "Verified");
    }

    #[test]
    fn only_a_complete_matching_sha1_is_exact_and_a_partial_one_is_never_exact() {
        let entry = |sha1: &str| KnownDiscovery {
            sha1: sha1.to_string(),
            ..serde_json::from_str(r#"{"id":"x","system":"s","game":"g"}"#).unwrap()
        };
        let file = "34DEB427AAAA1111222233334444555566667777";
        let lower = file.to_lowercase();
        assert_eq!(entry(&lower).fit(Some(file)), Fit::Exact);
        assert_eq!(
            entry("34deb427aaaa1111222233334444555566667778").fit(Some(file)),
            Fit::Other
        );
        // A prefix of the file's hash is only a possible match; a different
        // prefix is another revision.
        assert_eq!(entry("34deb427").fit(Some(file)), Fit::Partial);
        assert_eq!(entry(&lower[..39]).fit(Some(file)), Fit::Partial);
        assert_eq!(entry("34deb428").fit(Some(file)), Fit::Other);
        // Too short, not hex, no entry hash or no (complete) file hash: unchecked.
        assert_eq!(entry("34deb4").fit(Some(file)), Fit::Unchecked);
        assert_eq!(entry(&"z".repeat(40)).fit(Some(file)), Fit::Unchecked);
        assert_eq!(entry("").fit(Some(file)), Fit::Unchecked);
        assert_eq!(entry(&lower).fit(None), Fit::Unchecked);
        assert_eq!(entry(&lower).fit(Some("34deb427")), Fit::Unchecked);
    }

    #[test]
    fn an_exhibit_with_a_launch_block_from_a_newer_list_stays_and_only_its_button_is_off() {
        let sha = "3837f44cda784b466c9a2d99df70d77c322b97a0";
        let list = parse_known_discoveries(
            format!(
                r#"{{"version":2,"entries":[
              {{"id":"new","system":"s","game":"Future","tier":"verified","sha1":"{sha}","title":"Secret","launch":"a format from a later EmuWiz"}},
              {{"id":"mu","system":"s","game":"Other","tier":"verified","sha1":"{sha}","title":"Menu","launch":{{"core":"futuremu","rom_sha1":"{sha}"}}}},
              {{"id":"ok","system":"s","game":"Plain","tier":"verified","title":"Fine"}},
              {{"id":"bad","system":"s","game":"Broken","tier":"verified","title":7,"launch":"x"}}
            ]}}"#
            )
            .as_bytes(),
        )
        .unwrap();
        // The unreadable launch only costs that exhibit its button; the entry
        // that is unreadable for another reason is still skipped.
        assert_eq!(list.len(), 3);
        assert_eq!(list.skipped, 1);
        let newer = list.entries.iter().find(|e| e.id == "new").unwrap();
        assert!(newer.launch_unreadable && newer.launch.is_none());
        assert_eq!(
            newer.playable_gap(),
            Some("Needs a newer EmuWiz to open it")
        );
        assert!(!newer.has_kind(MuseumKind::Playable));
        // A core this version does not know says so, not "no game-file hash".
        let unknown = list.entries.iter().find(|e| e.id == "mu").unwrap();
        assert_eq!(
            unknown.playable_gap(),
            Some("Needs an emulator this EmuWiz does not know yet")
        );
        assert!(
            !list
                .entries
                .iter()
                .find(|e| e.id == "ok")
                .unwrap()
                .launch_unreadable
        );
    }

    #[test]
    fn a_complete_hash_finds_an_entry_under_any_name_and_n64_names_may_be_truncated() {
        let sha = "3837f44cda784b466c9a2d99df70d77c322b97a0";
        let list = parse_known_discoveries(
            format!(
                r#"{{"version":2,"entries":[
              {{"id":"a","system":"Nintendo - Nintendo 64","game":"Paper Mario (USA)","tier":"verified","sha1":"{sha}","title":"Map"}},
              {{"id":"b","system":"Nintendo - Nintendo 64","game":"AERO FIGHTERS ASSAUL","tier":"research_note","title":"Stage select"}},
              {{"id":"c","system":"Sega - Mega Drive - Genesis","game":"Sonic The Hedgehog","tier":"lead","title":"x"}}
            ]}}"#
            )
            .as_bytes(),
        )
        .unwrap();
        // Same ROM under another library name: found by its complete SHA-1.
        let by_hash = find(&list, "Nintendo 64", "Super Paper Renamed", Some(sha));
        assert_eq!(by_hash.len(), 1);
        assert_eq!(by_hash[0].fit(), Fit::Exact);
        // Without the hash that name finds nothing.
        assert!(find(&list, "Nintendo 64", "Super Paper Renamed", None).is_empty());
        // A truncated N64 header name is a possible match for the full title,
        // but not for a different title that merely shares some letters.
        assert!(find(&list, "Nintendo 64", "Aero Fighters Rematch (USA)", None).is_empty());
        assert_eq!(
            find(&list, "Nintendo 64", "AERO FIGHTERS ASSAULT (USA)", None).len(),
            1
        );
        // The same shortcut is never used for another system.
        assert!(find(&list, "Mega Drive", "Sonic The Hedgehog 2 (World)", None).is_empty());
    }

    #[test]
    fn entries_fall_in_exactly_one_museum_group_and_a_limit_is_never_hidden() {
        let list = parse_known_discoveries(
            br#"{"version":2,"entries":[
              {"id":"a","system":"s","game":"g","tier":"verified","title":"play","launch":{"core":"c_libretro","rom_sha1":"3837f44cda784b466c9a2d99df70d77c322b97a0"}},
              {"id":"b","system":"s","game":"g","tier":"research_note","title":"doc"},
              {"id":"c","system":"s","game":"g","tier":"lead","title":"mys","mystery":{"what_we_know":"x","next_leads":["a","b"],"solved_by":null,"contributions":[]}},
              {"id":"d","system":"s","game":"g","tier":"verified","title":"lim","launch":{"core":"c_libretro"},"compat_issue":"black screen","mystery":{"what_we_know":"x"}},
              {"id":"e","system":"s","game":"g","tier":"verified","title":"partly","status":"verified_in_emulator_partly","mystery":{"what_we_know":["a"]}}
            ]}"#,
        )
        .unwrap();
        let kind = |id: &str| {
            list.search(id, 9)
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.kind())
        };
        assert_eq!(list.len(), 5);
        let by = |k| {
            list.browse("", Some(k), 9)
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(by(MuseumKind::Playable), ["a"]);
        assert_eq!(by(MuseumKind::Documented), ["b"]);
        // Independent filters: the limited entry d also has an unsolved card.
        assert_eq!(by(MuseumKind::Mystery).len(), 3);
        assert_eq!(by(MuseumKind::Limited), ["d"]);
        assert_eq!(list.kind_counts(), [1, 1, 3, 1]);
        assert_eq!(list.search("lim", 9)[0].kinds().len(), 2);
        let _ = kind;
        // A mystery keeps its own tier: the card never upgrades verification.
        let c = list.browse("mys", None, 9)[0];
        assert_eq!(c.tier(), Some(Tier::Lead));
        let m = c.mystery.as_ref().unwrap();
        assert_eq!(m.what_we_know, ["x"]);
        assert_eq!(m.next_leads, ["a", "b"]);
        assert!(m.solved_by.is_empty() && m.contributions.is_empty());
        assert_eq!(
            list.browse("lim", None, 9)[0].compat_limit(),
            Some("black screen")
        );
    }

    #[test]
    fn launch_blocks_are_data_only_and_refuse_anything_else() {
        let good = |f: &dyn Fn(&mut KnownLaunch)| {
            let mut launch = KnownLaunch {
                core: "parallel_n64_libretro".into(),
                core_version: "2.0-rc2".into(),
                core_options: [("parallel-n64-rspplugin".to_string(), "cxd4".to_string())].into(),
                rom_sha1: "3837f44cda784b466c9a2d99df70d77c322b97a0".into(),
                core_sha256: String::new(),
                cheat_after_boot: false,
                state_sha256: String::new(),
                input_bindings: vec![],
                verified_with: "RetroArch 1.22.2".into(),
                steps: vec!["Hold L+R".into()],
                needs: vec!["abc".into()],
                machine: String::new(),
                methods: vec![],
                memory: vec![],
            };
            f(&mut launch);
            launch.validate()
        };
        assert_eq!(good(&|_| {}), Ok(()));
        assert_eq!(
            good(&|l| l.core = "../evil.so".into()),
            Err(LaunchRefusal::CoreName)
        );
        assert_eq!(
            good(&|l| l.core = "fuse".into()),
            Err(LaunchRefusal::CoreName)
        );
        assert!(matches!(
            good(&|l| {
                l.core_options.insert("a b".into(), "x".into());
            }),
            Err(LaunchRefusal::OptionKey(_))
        ));
        assert!(matches!(
            good(&|l| {
                l.core_options.insert("k".into(), "x;rm -rf /".into());
            }),
            Err(LaunchRefusal::OptionValue(_))
        ));
        assert_eq!(
            good(&|l| l.rom_sha1 = "3837f44c".into()),
            Err(LaunchRefusal::RomHash)
        );
        assert_eq!(
            good(&|l| l.steps = vec!["a\nb".into()]),
            Err(LaunchRefusal::TooMuchText)
        );
    }

    #[test]
    fn evidence_names_are_bare_images_and_levels_are_read_apart() {
        let entry: KnownDiscovery = serde_json::from_str(
            r#"{"id":"x","system":"s","game":"g","status":"verified_in_emulator",
                "evidence":["a.png","../b.png","c/d.png","e.txt",".hidden.png","f.JPG"],
                "exploration":"partly"}"#,
        )
        .unwrap();
        assert_eq!(entry.evidence_files(), ["a.png", "f.JPG"]);
        assert_eq!(entry.loading_level(), LoadingLevel::Headless);
        assert_eq!(entry.exploration_level(), ExplorationLevel::Partly);
        let none: KnownDiscovery =
            serde_json::from_str(r#"{"id":"y","system":"s","game":"g"}"#).unwrap();
        assert_eq!(none.loading_level(), LoadingLevel::NotStated);
        assert_eq!(none.exploration_level(), ExplorationLevel::Untested);
    }

    #[test]
    fn a_wrong_version_or_a_non_list_is_refused_clearly() {
        assert_eq!(
            parse_known_discoveries(br#"{"version":3,"entries":[]}"#),
            Err(KnownDiscoveriesError::UnsupportedVersion(3))
        );
        assert!(matches!(
            parse_known_discoveries(b"not json"),
            Err(KnownDiscoveriesError::NotADiscoveriesFile(_))
        ));
    }

    #[test]
    fn loading_is_read_only_and_refuses_a_link_or_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("index.json");
        std::fs::write(&file, FILE).unwrap();
        let before = std::fs::read(&file).unwrap();
        assert_eq!(load_known_discoveries(&file).unwrap().len(), 2);
        assert_eq!(std::fs::read(&file).unwrap(), before);
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(load_known_discoveries(&link).is_err());
        assert!(load_known_discoveries(dir.path()).is_err());
    }

    /// Reads a real list when `KNOWN_DISCOVERIES_FILE` names one (run by hand:
    /// `cargo test ... -- --ignored`); nothing from it is kept in the repository.
    #[test]
    #[ignore]
    fn a_real_list_loads_with_nothing_skipped() {
        let Some(path) = std::env::var_os("KNOWN_DISCOVERIES_FILE") else {
            return;
        };
        let list = load_known_discoveries(Path::new(&path)).unwrap();
        assert!(!list.is_empty());
        assert_eq!(list.skipped, 0, "entries the loader did not understand");
    }

    fn entry_json(id: &str, game: &str, system: &str, tier: &str, extra: &str) -> String {
        format!(
            r#"{{"id":"{id}","game":"{game}","title":"{game} {id}","system":"{system}","tier":"{tier}","kind":"debug_menu","text":"t"{extra}}}"#
        )
    }

    const GOOD_LAUNCH: &str = r#","launch":{"core":"parallel_n64_libretro","rom_sha1":"3837f44cda784b466c9a2d99df70d77c322b97a0","verified_with":"RetroArch 1.22.2"}"#;

    fn list_of(entries: &[String]) -> KnownDiscoveries {
        let text = format!(r#"{{"version":2,"entries":[{}]}}"#, entries.join(","));
        parse_known_discoveries(text.as_bytes()).unwrap()
    }

    #[test]
    fn leads_are_unsolved_and_playable_needs_a_complete_recipe() {
        let list = list_of(&[
            entry_json(
                "a",
                "Paper Mario",
                "Nintendo - Nintendo 64",
                "verified",
                GOOD_LAUNCH,
            ),
            entry_json("b", "Zoom", "Sega - Mega Drive - Genesis", "verified", ""),
            entry_json(
                "c",
                "Disc",
                "Sony - PlayStation",
                "verified",
                r#","launch":{"core":"pcsx_rearmed_libretro","rom_sha1":""}"#,
            ),
            entry_json("d", "Ristar", "Sega - Mega Drive - Genesis", "lead", ""),
            entry_json(
                "e",
                "Note",
                "Sega - Mega Drive - Genesis",
                "research_note",
                "",
            ),
        ]);
        let kind = |id: &str| list.entries.iter().find(|e| e.id == id).unwrap().kind();
        assert_eq!(kind("a"), MuseumKind::Playable);
        assert_eq!(kind("b"), MuseumKind::Documented);
        assert_eq!(kind("c"), MuseumKind::Documented);
        assert_eq!(kind("d"), MuseumKind::Mystery);
        assert_eq!(kind("e"), MuseumKind::Documented);
        let gap = |id: &str| {
            list.entries
                .iter()
                .find(|e| e.id == id)
                .unwrap()
                .playable_gap()
        };
        assert_eq!(gap("a"), None);
        assert_eq!(gap("b"), Some("No launch recipe yet"));
        assert!(gap("c").unwrap().contains("incomplete"));
        assert_eq!(list.kind_counts(), [1, 3, 1, 0]);
        assert!(list.entries[0].recipe_verified_in_retroarch());
        assert!(!list.entries[1].recipe_verified_in_retroarch());
    }

    #[test]
    fn systems_filter_and_featured_one_per_game() {
        let list = list_of(&[
            entry_json(
                "a",
                "Paper Mario",
                "Nintendo - Nintendo 64",
                "verified",
                GOOD_LAUNCH,
            ),
            entry_json(
                "b",
                "Paper Mario",
                "Nintendo - Nintendo 64",
                "verified",
                GOOD_LAUNCH,
            ),
            entry_json("c", "Ristar", "Sega - Mega Drive - Genesis", "lead", ""),
            entry_json(
                "d",
                "Mario Kart 64",
                "Nintendo - Nintendo 64",
                "verified",
                GOOD_LAUNCH,
            ),
        ]);
        assert_eq!(list.systems()[0], ("Nintendo - Nintendo 64".to_string(), 3));
        assert_eq!(
            list.browse_in("", None, Some("Sega - Mega Drive - Genesis"), 9)
                .len(),
            1
        );
        assert_eq!(list.browse_in("", None, Some("Nope"), 9).len(), 0);
        let names: Vec<&str> = list.featured(9).iter().map(|e| e.game.as_str()).collect();
        assert_eq!(names.len(), 2, "one entry per game: {names:?}");
    }

    #[test]
    fn producer_hints_are_read_leniently() {
        let list = list_of(&[entry_json(
            "a",
            "G",
            "S",
            "lead",
            r#","verification":"lead","activation_kind":["not","a","string"]"#,
        )]);
        assert_eq!(list.entries[0].verification, "lead");
        assert_eq!(list.entries[0].activation_kind, "");
    }

    #[test]
    fn refresh_brings_the_named_screenshots_and_nothing_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("known-discoveries/index.json");
        let src = dir.path().join("rosetta/list.json");
        let shots = dir.path().join("rosetta/evidence/a");
        std::fs::create_dir_all(&shots).unwrap();
        std::fs::write(shots.join("shot.png"), b"a picture").unwrap();
        std::fs::write(dir.path().join("private"), b"not a picture").unwrap();
        std::os::unix::fs::symlink(dir.path().join("private"), shots.join("link.png")).unwrap();
        let entry = entry_json("a", "G", "S", "known_untested", "").replacen(
            '{',
            r#"{"evidence":["shot.png","link.png","../../private.png"],"#,
            1,
        );
        std::fs::write(&src, format!(r#"{{"version":2,"entries":[{entry}]}}"#)).unwrap();
        let report = refresh_known_discoveries(&src, &dest).unwrap();
        assert_eq!(report.pictures, 1);
        let copied = dest.parent().unwrap().join("evidence/a");
        assert_eq!(
            std::fs::read(copied.join("shot.png")).unwrap(),
            b"a picture"
        );
        assert!(!copied.join("link.png").exists());
        assert_eq!(
            session_state_name(&"AB".repeat(32)).unwrap(),
            "session-abababababababab.state"
        );
        assert_eq!(session_state_name("../x"), None);
    }

    #[test]
    fn refresh_replaces_atomically_keeps_the_old_list_and_undoes() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("known-discoveries/index.json");
        let src = dir.path().join("new.json");
        let write = |path: &Path, entries: &[String]| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                path,
                format!(r#"{{"version":2,"entries":[{}]}}"#, entries.join(",")),
            )
            .unwrap();
        };
        let one = entry_json("a", "G", "S", "known_untested", "");
        write(&dest, std::slice::from_ref(&one));
        let old_bytes = std::fs::read(&dest).unwrap();
        write(&src, &[one.clone(), entry_json("b", "H", "S", "lead", "")]);
        let report = refresh_known_discoveries(&src, &dest).unwrap();
        assert_eq!(report.before.unwrap().0, 1);
        assert_eq!(report.after, (2, [0, 1, 1, 0]));
        assert_eq!(load_known_discoveries(&dest).unwrap().len(), 2);
        assert_eq!(
            std::fs::read(dest.parent().unwrap().join(PREVIOUS_LIST_NAME)).unwrap(),
            old_bytes
        );
        undo_refresh(&dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), old_bytes);
        assert!(undo_refresh(&dest).is_err(), "one step of Undo");
        // A bad or empty source never touches the list.
        std::fs::write(&src, b"{not json").unwrap();
        assert!(refresh_known_discoveries(&src, &dest).is_err());
        write(&src, &[]);
        assert!(refresh_known_discoveries(&src, &dest).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), old_bytes);
        // First ever list: no "before".
        let fresh = dir.path().join("other/index.json");
        write(&src, &[one]);
        assert!(
            refresh_known_discoveries(&src, &fresh)
                .unwrap()
                .before
                .is_none()
        );
    }

    #[test]
    fn long_steps_are_accepted_and_playable_and_unsolved_are_independent() {
        let long = "x".repeat(900);
        let extra = format!(
            r#","launch":{{"core":"parallel_n64_libretro","rom_sha1":"3837f44cda784b466c9a2d99df70d77c322b97a0","steps":["{long}"]}},"mystery":{{"what_we_know":["part of it is unsolved"]}}"#
        );
        let list = list_of(&[entry_json("a", "Paper Mario", "S", "verified", &extra)]);
        let entry = &list.entries[0];
        assert_eq!(entry.launch.as_ref().unwrap().validate(), Ok(()));
        // Independent filters: found as Playable and as Unsolved.
        assert!(entry.has_kind(MuseumKind::Playable));
        assert!(entry.has_kind(MuseumKind::Mystery));
        assert!(!entry.has_kind(MuseumKind::Documented));
        assert!(entry.mystery.is_some(), "the card is still shown");
    }

    #[test]
    fn a_loose_file_name_matches_by_name_only_never_exact() {
        let list = list_of(&[
            entry_json(
                "a",
                "Comix Zone (USA)",
                "Sega - Mega Drive - Genesis",
                "lead",
                r#","sha1":"0123456789abcdef0123456789abcdef01234567""#,
            ),
            entry_json(
                "b",
                "Dr. Mario (USA)",
                "Nintendo - Nintendo Entertainment System",
                "lead",
                "",
            ),
        ]);
        let md = "Sega - Mega Drive - Genesis";
        let name_only = find(&list, md, "Comix Zone (USA).md", None);
        assert_eq!(name_only.len(), 1);
        assert_eq!(name_only[0].fit(), Fit::Unchecked, "name-only, never exact");
        assert_eq!(find(&list, md, "COMIX ZONE (USA).MD", None).len(), 1);
        // Exact still needs the complete hash.
        let file_sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(name_only[0].entry.fit(Some(file_sha)), Fit::Exact);
        assert_eq!(
            name_only[0]
                .entry
                .fit(Some("ffffffffffffffffffffffffffffffffffffffff")),
            Fit::Other
        );
        // Parts of a real title that look like extensions are kept.
        assert_eq!(without_game_extension("Dr. Mario (USA)"), "Dr. Mario (USA)");
        assert_eq!(
            without_game_extension("Sega Rally.Championship"),
            "Sega Rally.Championship"
        );
        assert_eq!(without_game_extension("Game.Gear Demo"), "Game.Gear Demo");
        assert_eq!(without_game_extension(".md"), ".md");
        assert_eq!(without_game_extension("Some Game.exe"), "Some Game.exe");
        let nes = "Nintendo - Nintendo Entertainment System";
        assert_eq!(find(&list, nes, "Dr. Mario (USA).nes", None).len(), 1);
        assert_eq!(find(&list, nes, "Dr. Mario (USA)", None).len(), 1);
    }

    #[test]
    fn a_recipe_with_its_steps_as_one_text_is_kept() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let read = |steps: serde_json::Value| {
            let text = serde_json::json!({"version": 2, "entries": [{
                "id": "s", "system": "Sony - PlayStation", "game": "Zed", "title": "Warp",
                "tier": "verified", "launch": {
                    "core": "pcsx_rearmed_libretro", "rom_sha1": sha, "steps": steps},
            }]});
            let list = parse_known_discoveries(text.to_string().as_bytes()).unwrap();
            assert_eq!(list.skipped, 0);
            list.search("", 9)[0].launch.as_ref().unwrap().steps.clone()
        };
        let both = vec!["Pause.".to_string(), "Open CHEAT MENU.".to_string()];
        assert_eq!(read(serde_json::json!(both)), both);
        assert_eq!(read("Pause.\n\n Open CHEAT MENU.\n".into()), both);
    }

    #[test]
    fn a_headless_only_verification_is_never_playable() {
        let list = list_of(&[
            entry_json(
                "h",
                "Zoom",
                "S",
                "verified",
                &format!(r#"{GOOD_LAUNCH},"verification":"emulator_verified""#),
            ),
            entry_json(
                "r",
                "Zoom",
                "S",
                "verified",
                &format!(r#"{GOOD_LAUNCH},"verification":"retroarch_verified""#),
            ),
        ]);
        assert!(!list.entries[0].has_kind(MuseumKind::Playable));
        assert_eq!(
            list.entries[0].playable_gap(),
            Some("Verified in the test host, not launchable yet")
        );
        assert!(list.entries[1].has_kind(MuseumKind::Playable));
    }

    #[test]
    fn every_exhibit_is_labelled_automatic_assisted_or_manual_and_the_counts_agree() {
        let state = "a".repeat(64);
        let list = list_of(&[
            // Explore opens the feature by itself: a saved starting point.
            entry_json(
                "auto",
                "Zoom",
                "S",
                "verified",
                &format!(
                    r#"{},"verification":"retroarch_verified""#,
                    GOOD_LAUNCH.replace(
                        r#""verified_with""#,
                        &format!(r#""state_sha256":"{state}","verified_with""#)
                    )
                ),
            ),
            // Explore starts the game with the code; the player takes the last steps.
            entry_json(
                "assist",
                "Zoom",
                "S",
                "verified",
                &format!(r#"{GOOD_LAUNCH},"verification":"retroarch_verified""#),
            ),
            // Only written steps.
            entry_json("manual", "Zoom", "S", "research_note", ""),
        ]);
        let way = |i: usize| list.entries[i].activation_way();
        assert_eq!(way(0), ActivationWay::Automatic);
        assert_eq!(way(1), ActivationWay::Assisted);
        assert_eq!(way(2), ActivationWay::Manual);
        // The same rule everywhere: no label promises more than Explore does.
        assert_eq!(
            [way(0), way(1), way(2)].map(ActivationWay::label),
            ["Automatic", "Assisted", "Manual"]
        );
        let c = list.counts(&|e| {
            if e.id == "auto" {
                Fit::Exact
            } else {
                Fit::Unchecked
            }
        });
        assert_eq!(c.documented, 3);
        assert_eq!(c.verified, 2);
        assert_eq!(c.launchable, 2);
        assert_eq!(c.verified_for_you, 1);
        assert_eq!(c.playable_for_you, 1);
        assert_eq!(c.possible_for_you, 2);
        assert_eq!((c.manual, c.needs_no_manual_start), (1, 2));
        assert!(
            c.sentence()
                .starts_with("3 discoveries are documented; 2 are verified and 2 of those")
        );
    }

    #[test]
    fn a_saved_start_is_automatic_only_on_the_core_build_it_was_made_with() {
        let core = "b".repeat(64);
        let list = list_of(&[entry_json(
            "auto",
            "Zoom",
            "S",
            "verified",
            &format!(
                r#"{},"verification":"retroarch_verified""#,
                GOOD_LAUNCH.replace(
                    r#""verified_with""#,
                    &format!(
                        r#""core_sha256":"{core}","state_sha256":"{}","verified_with""#,
                        "a".repeat(64)
                    )
                )
            ),
        )]);
        let e = &list.entries[0];
        assert_eq!(e.activation_way(), ActivationWay::Automatic);
        assert_eq!(e.activation_way_on(Some(&core)), ActivationWay::Automatic);
        let other = "c".repeat(64);
        assert_eq!(e.activation_way_on(Some(&other)), ActivationWay::Assisted);
        // Not knowing the installed build is never promised as Automatic.
        assert_eq!(e.activation_way_on(None), ActivationWay::Assisted);
    }

    #[test]
    fn formats_the_cheats_side_does_not_explain_say_where_their_code_goes() {
        let with = |format: &str| format!(r#","native":{{"format":"{format}","code":"POKE 1,2"}}"#);
        let list = list_of(&[
            entry_json("zx", "G", "S", "verified", &with("zx_poke")),
            entry_json("wh", "G", "S", "verified", &with("whdload_tooltype")),
            entry_json("ra", "G", "S", "verified", &with("retroarch_cht")),
            entry_json("none", "G", "S", "verified", ""),
        ]);
        assert!(
            list.entries[0]
                .where_it_goes_here()
                .unwrap()
                .contains("Poke")
        );
        assert!(
            list.entries[1]
                .where_it_goes_here()
                .unwrap()
                .contains("tool type")
        );
        assert!(
            list.entries[2].where_it_goes_here().is_none(),
            "RetroArch is explained elsewhere"
        );
        assert!(list.entries[3].where_it_goes_here().is_none());
    }

    #[test]
    fn a_supported_memory_recipe_with_nothing_left_to_do_is_automatic() {
        let nes = |steps: &str| {
            format!(
                r#","launch":{{"core":"fceumm_libretro","rom_sha1":"3837f44cda784b466c9a2d99df70d77c322b97a0","verified_with":"RetroArch 1.22.2","steps":{steps},"memory":[{{"region":"ram","address":117,"ty":"u8","value":9,"kind":"freeze"}}]}},"verification":"retroarch_verified""#
            )
        };
        let list = list_of(&[
            entry_json("none", "Zoom", "S", "verified", &nes("[]")),
            entry_json("steps", "Zoom", "S", "verified", &nes(r#"["Walk right."]"#)),
        ]);
        assert_eq!(list.entries[0].activation_way(), ActivationWay::Automatic);
        assert_eq!(list.entries[1].activation_way(), ActivationWay::Assisted);
    }

    #[test]
    fn refresh_never_writes_through_a_planted_link_and_keeps_an_unreadable_list() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("known-discoveries");
        std::fs::create_dir_all(&folder).unwrap();
        let dest = folder.join("index.json");
        let src = dir.path().join("new.json");
        let one = entry_json("a", "G", "S", "known_untested", "");
        std::fs::write(&src, format!(r#"{{"version":2,"entries":[{one}]}}"#)).unwrap();
        // Old predictable staging names planted as links to an unrelated file.
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, b"precious").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&victim, folder.join("index.json.new")).unwrap();
            std::os::unix::fs::symlink(&victim, folder.join("index.json.previous.new")).unwrap();
        }
        // The current list no longer parses: it must still be kept, not lost.
        std::fs::write(&dest, b"{this is not json").unwrap();
        let report = refresh_known_discoveries(&src, &dest).unwrap();
        assert!(report.before.is_none() && report.previous_kept);
        assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
        assert_eq!(
            std::fs::read(folder.join(PREVIOUS_LIST_NAME)).unwrap(),
            b"{this is not json"
        );
        assert_eq!(load_known_discoveries(&dest).unwrap().len(), 1);
        undo_refresh(&dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"{this is not json");
        // No staging files are left behind.
        let leftovers = std::fs::read_dir(&folder)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0);
    }
}

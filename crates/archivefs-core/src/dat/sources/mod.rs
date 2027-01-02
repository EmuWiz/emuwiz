//! A persistent registry of local DAT sources.
//!
//! Until now a DAT was a path typed on the command line: parsed once, reported
//! on, and forgotten (`dat/parsers/mod.rs` documents that deliberate CLI
//! exception). This module is the other half - a place to *keep* a DAT source,
//! so it can be named, enabled, assigned a platform, validated, and audited
//! from the GUI without retyping a path every time.
//!
//! # Separate from cheat sources, on purpose
//!
//! DAT sources live in their own file (`~/.config/archivefs/dat_sources.toml`)
//! and their own priority space. The two answer different questions - "which
//! catalogue is authoritative for this game's *identity*?" versus "which
//! catalogue provides its *cheats*?" - so a single ordering would be
//! meaningless, and a single file would have to be read by every build that
//! only understands one of them.
//!
//! Sharing `cheat_sources.toml` was considered and rejected: that file is
//! `deny_unknown_fields`, so adding any key to it makes it unreadable by every
//! already-released binary. A new file has no such constraint, and this one is
//! built from the start to keep what it does not understand (see
//! [`config`]).
//!
//! # What is policy and what is not
//!
//! Everything a user chose - the ID, the path, enabled state, platform,
//! priority - is policy and is persisted. Health is *runtime state*: it records
//! what a validation run observed. It is persisted too, because re-parsing
//! every registered DAT on page open would be worse, but it is always presented
//! with the time it was taken and, for file sources, with a marker when the file
//! has changed since (see [`DatSourceHealth::is_stale_for`]).
//!
//! # Nothing here writes to a DAT or a ROM
//!
//! This module reads DAT files and writes exactly one thing: its own
//! preferences file, through the shared durable-write path. Removing a source
//! removes a registry entry and nothing else.

pub(crate) mod archive_reads;
pub mod audit_cache;
pub mod audit_run;
pub mod audit_targets;
pub mod auto_validate;
pub mod change;
pub mod config;
pub mod recognition;
pub mod removed;
pub mod validation;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::dat::model::DatEcosystem;

pub use crate::dat::policy::{DatPolicyConfig, default_dat_policy};
pub use change::{ListChange, TakenOut};
pub use config::{
    DatSourceConfigEntry, DatSourcesConfig, DatSourcesRevision, DatSourcesSaveError,
    default_dat_sources_config_path, load_dat_sources_config_default, load_dat_sources_config_from,
    load_dat_sources_config_with_revision, save_dat_sources_config_default,
    save_dat_sources_config_if_unchanged, save_dat_sources_config_to,
};
pub use validation::{
    DatDiagnostic, DatFileOutcome, DatFileReport, DatPathRefusal, DatValidationReport,
    DuplicateDatIdentity, MAX_FOLDER_DAT_FILES, SkippedFolderEntry, discover_dat_files,
    sniff_dat_format, validate_dat_path, validate_dat_source,
};

/// What a registered path is: one DAT file, or a folder holding several.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DatSourceKind {
    File,
    Folder,
}

impl DatSourceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::File => "DAT file",
            Self::Folder => "DAT folder",
        }
    }
}

/// Who owns the bytes behind a DAT source input.
///
/// This is intentionally explicit.  In particular, a path, display name,
/// free-text origin, URL-looking origin, or parsed DAT header can never turn a
/// user-selected source into an EmuWiz-managed one.  A future updater must
/// additionally prove that a managed entry's snapshot is represented by the
/// typed state in [`crate::dat::updates`]; this enum alone is not replacement
/// authority.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DatSourceOwnership {
    /// A path selected or registered by the user.  It is never updateable by
    /// EmuWiz's managed-DAT updater.
    #[default]
    UserLocal,
    /// A read-only projection of a snapshot held below EmuWiz's managed DAT
    /// root and bound to typed managed-source state.
    EmuWizManaged,
    /// A local DAT registered by the TOSEC release-pack selection workflow.
    /// This is separate from a manually added local TOSEC DAT so later
    /// selection reconciliation can remove only entries it explicitly owns.
    ImportedTosecReleasePack {
        pack_id: String,
        relative_path: PathBuf,
    },
}

impl DatSourceOwnership {
    pub fn is_user_local(&self) -> bool {
        matches!(self, Self::UserLocal)
    }

    pub fn is_emuwiz_managed(&self) -> bool {
        matches!(self, Self::EmuWizManaged)
    }

    pub fn imported_tosec_release_pack(&self) -> Option<(&str, &Path)> {
        match self {
            Self::ImportedTosecReleasePack {
                pack_id,
                relative_path,
            } => Some((pack_id, relative_path)),
            _ => None,
        }
    }
}

/// A new DAT source's priority.
///
/// DAT priority is *platform-local*: it is only ever compared against other DAT
/// sources that are relevant to the same platform, and never against a cheat
/// source. So the absolute number carries no cross-space meaning - it only has
/// to leave room to move a source earlier or later, which `100` does. A user
/// with one DAT source per platform never needs to touch it, which is why
/// Stage 1 persists the field but does not offer an editor for it.
pub const DEFAULT_DAT_PRIORITY: u32 = 100;

/// The accepted priority range, matching the cheat space's range so a
/// hand-edited value behaves the same way in either file.
pub const MIN_DAT_PRIORITY: u32 = 1;
pub const MAX_DAT_PRIORITY: u32 = 999;

/// The longest a source ID may be, in bytes.
pub const MAX_SOURCE_ID_BYTES: usize = 128;

/// The longest a display name may be, in bytes.
///
/// A name is derived from a filename by default, and a filename can be as long
/// as the filesystem allows; this stops one turning into an unbounded string in
/// the preferences file.
pub const MAX_DISPLAY_NAME_BYTES: usize = 256;

/// What a validation run last observed about a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DatHealthState {
    /// Never validated by this build. Distinct from "checked and fine", and
    /// must never be rendered as either healthy or failed.
    NotChecked,
    /// Everything registered parsed cleanly.
    Valid,
    /// Everything parsed, but the parser had something to say about it.
    ValidWithWarnings,
    /// At least one registered DAT could not be parsed.
    Invalid,
    /// The path itself is gone, or is no longer the kind of thing registered.
    Unreadable,
}

impl DatHealthState {
    pub fn label(self) -> &'static str {
        match self {
            Self::NotChecked => "Not checked",
            Self::Valid => "Valid",
            Self::ValidWithWarnings => "Valid, with warnings",
            Self::Invalid => "Invalid",
            Self::Unreadable => "Path unreadable",
        }
    }

    /// Whether this state was produced by actually looking at the source.
    pub fn is_checked(self) -> bool {
        !matches!(self, Self::NotChecked)
    }
}

/// One arcade DAT catalogue's `<version>` header, observed when a source was
/// last validated and retained on the health record.
///
/// It exists so Doctor's advisory MAME / FinalBurn Neo "does the catalogue I
/// audited against match the emulator I have installed?" check can read a
/// persisted revision instead of reopening the DAT during a scan. One entry
/// per distinct arcade [`DatEcosystem`] present in the source; `version` is
/// `None` when the DAT declared no `<version>` header at all (still recorded,
/// so "arcade catalogue configured, revision unknown" stays distinct from
/// "no arcade catalogue configured").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArcadeCatalogueRevision {
    pub ecosystem: DatEcosystem,
    pub version: Option<String>,
}

impl ArcadeCatalogueRevision {
    /// Whether an ecosystem is one this record tracks (MAME arcade / MAME
    /// software list / FinalBurn Neo). Every other ecosystem is ignored: an
    /// emulator-version comparison does not apply to it.
    pub fn is_arcade_ecosystem(ecosystem: DatEcosystem) -> bool {
        matches!(
            ecosystem,
            DatEcosystem::MAMEArcade | DatEcosystem::MAMESoftwareList | DatEcosystem::FBNeo
        )
    }

    fn ecosystem_key(ecosystem: DatEcosystem) -> Option<&'static str> {
        match ecosystem {
            DatEcosystem::MAMEArcade => Some("mame_arcade"),
            DatEcosystem::MAMESoftwareList => Some("mame_software_list"),
            DatEcosystem::FBNeo => Some("fbneo"),
            _ => None,
        }
    }

    fn ecosystem_from_key(key: &str) -> Option<DatEcosystem> {
        match key {
            "mame_arcade" => Some(DatEcosystem::MAMEArcade),
            "mame_software_list" => Some(DatEcosystem::MAMESoftwareList),
            "fbneo" => Some(DatEcosystem::FBNeo),
            _ => None,
        }
    }

    /// The flat `"<ecosystem-key>=<version>"` scalar form persisted in the
    /// config file, so the health block stays free of TOML sub-tables. An
    /// absent `<version>` header serialises as a trailing `=` and nothing
    /// after it.
    fn encode(&self) -> Option<String> {
        let key = Self::ecosystem_key(self.ecosystem)?;
        Some(match self.version.as_deref().map(str::trim) {
            Some(version) if !version.is_empty() => format!("{key}={version}"),
            _ => format!("{key}="),
        })
    }

    /// The inverse of [`encode`]. Unknown ecosystem keys are dropped rather
    /// than guessed.
    fn decode(text: &str) -> Option<Self> {
        let (key, version) = text.split_once('=')?;
        let ecosystem = Self::ecosystem_from_key(key.trim())?;
        let version = version.trim();
        Some(Self {
            ecosystem,
            version: (!version.is_empty()).then(|| version.to_string()),
        })
    }

    pub(crate) fn encode_all(revisions: &[Self]) -> Option<Vec<String>> {
        let encoded: Vec<String> = revisions.iter().filter_map(Self::encode).collect();
        (!encoded.is_empty()).then_some(encoded)
    }

    pub(crate) fn decode_all(encoded: &[String]) -> Vec<Self> {
        encoded
            .iter()
            .filter_map(|text| Self::decode(text))
            .collect()
    }
}

/// The result of the last validation run, as persisted.
///
/// `observed_size_bytes` / `observed_modified_unix_seconds` describe the DAT
/// file at the moment it was validated. They exist so a stored verdict can be
/// shown as *stale* rather than as current when the file has changed
/// underneath - a health record that silently keeps claiming "Valid" for a file
/// that has since been replaced is worse than no record at all.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatSourceHealth {
    pub state: Option<DatHealthState>,
    pub last_validated_unix_seconds: Option<u64>,
    pub detail: Option<String>,
    pub entry_count: Option<u64>,
    pub rom_count: Option<u64>,
    /// How many DAT files a folder source contributed. `None` for a file
    /// source, where the answer is always one.
    pub file_count: Option<u64>,
    /// Formats seen, as their stable serialised names, deduplicated and sorted.
    pub formats: Option<Vec<String>>,
    pub observed_size_bytes: Option<u64>,
    pub observed_modified_unix_seconds: Option<i64>,
    /// The sub-second part of the modification time seen at validation, in
    /// nanoseconds. `None` for a record written before this was kept: such a
    /// record is compared at whole-second resolution only, because the finer
    /// part was never observed and is not guessed. Re-validating records it.
    pub observed_modified_subsec_nanos: Option<u32>,
    /// The `<version>` header of each arcade DAT catalogue in the source, kept
    /// so Doctor can compare it against the installed MAME / FinalBurn Neo
    /// without reopening the DAT. Empty for a source with no arcade catalogue.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arcade_catalogue_revisions: Vec<ArcadeCatalogueRevision>,
    /// The catalogue header this validation read, for recognising which
    /// system the catalogue describes. File sources only.
    pub header: Option<RecordedDatHeader>,
    /// Whether any entry has a checksum game files can be compared with.
    /// `None` for a record written before this was kept.
    pub comparable_checksums: Option<bool>,
}

/// The header `<name>` and parsed ecosystem one validation read from a DAT
/// file, tied to the file observation it was read with.
///
/// `observed` repeats the health record's size and modification time. A
/// header is only trusted while it still matches them, so a record an older
/// build re-validated (which keeps these keys as unknown fields but rewrites
/// the observation) can never pass off an old header as the current one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedDatHeader {
    pub name: Option<String>,
    pub ecosystem: Option<crate::dat::model::DatEcosystem>,
    pub observed: String,
}

impl DatSourceHealth {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// The recorded state, or `NotChecked` when nothing was recorded.
    pub fn state(&self) -> DatHealthState {
        self.state.unwrap_or(DatHealthState::NotChecked)
    }

    /// `size:seconds:nanoseconds` of the observation this record was made
    /// with, or `None` when the file was not observed.
    pub fn observation(&self) -> Option<String> {
        observation_of(
            self.observed_size_bytes,
            self.observed_modified_unix_seconds,
            self.observed_modified_subsec_nanos,
        )
    }

    /// The header this record's own validation read, if it is still the one
    /// that belongs to the recorded observation.
    pub fn current_header(&self) -> Option<&RecordedDatHeader> {
        let header = self.header.as_ref()?;
        (Some(header.observed.as_str()) == self.observation().as_deref()).then_some(header)
    }

    /// Whether the file this verdict describes has changed since.
    ///
    /// Only answerable for a file source, and only when a size/mtime pair was
    /// recorded. A folder source returns `false`: its contents can change in
    /// ways one fingerprint cannot describe, so the honest presentation there
    /// is the timestamp alone rather than a staleness claim that would be wrong
    /// as often as it was right.
    pub fn is_stale_for(&self, path: &Path, kind: DatSourceKind) -> bool {
        if kind != DatSourceKind::File || self.observed_size_bytes.is_none() {
            return false;
        }
        let Ok(metadata) = std::fs::metadata(path) else {
            // Gone or unreadable. Reported as unreadable by the next
            // validation; not called stale here, because "stale" implies the
            // file is still there.
            return false;
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|elapsed| (elapsed.as_secs() as i64, elapsed.subsec_nanos()));
        self.is_stale_now(kind, metadata.len(), modified)
    }

    /// [`is_stale_for`](Self::is_stale_for) with the file's size and time as
    /// they were looked up elsewhere: for a window that must not ask a drive.
    pub fn is_stale_now(
        &self,
        kind: DatSourceKind,
        size: u64,
        modified: Option<(i64, u32)>,
    ) -> bool {
        let Some(recorded_size) = self
            .observed_size_bytes
            .filter(|_| kind == DatSourceKind::File)
        else {
            return false;
        };
        if size != recorded_size
            || modified.map(|(seconds, _)| seconds) != self.observed_modified_unix_seconds
        {
            return true;
        }
        // Same size and same second: only a recorded sub-second part can tell
        // an edit made within that second from the file we validated. A record
        // without one stays at whole-second resolution.
        self.observed_modified_subsec_nanos
            .is_some_and(|recorded| modified.map(|(_, nanos)| nanos) != Some(recorded))
    }
}

/// One registered DAT source.
///
/// `platform` holds whatever the user assigned, canonicalised where this build
/// can canonicalise it and kept verbatim where it cannot. An ID a newer build
/// understands must survive a load/edit/save cycle here, not be quietly dropped
/// as an unknown platform.
#[derive(Debug, Clone, PartialEq)]
pub struct DatSourceEntry {
    pub id: String,
    pub display_name: String,
    pub path: PathBuf,
    pub kind: DatSourceKind,
    /// Explicit provenance/ownership, never inferred from presentation text.
    pub ownership: DatSourceOwnership,
    pub enabled: bool,
    pub priority: u32,
    pub platform: Option<String>,
    /// The header name `platform` was recognised from, when a person applied
    /// a recognised match rather than choosing the system themselves. Only
    /// shown as "recognised" while it still agrees with the current header
    /// and `platform`; otherwise the assignment is treated as the person's.
    pub platform_recognised_from: Option<String>,
    /// The durable Undo record of the "Apply all safe matches" that set
    /// `platform`, saved in the same atomic write as the system itself.
    pub recognition_receipt: Option<RecognitionReceipt>,
    /// `platform` was chosen by the person in this or a later build. A
    /// system saved by an older build has neither this nor a recognised
    /// origin, and is reported as unrecorded rather than guessed.
    pub platform_chosen_by_person: bool,
    /// The person undid or cleared this catalogue's system, so EmuWiz never
    /// sets it by itself again. They can still set or apply one themselves.
    pub automatic_system_declined: bool,
    /// `platform` was the person's acceptance of a suggestion batch ("Use
    /// these suggestions"), not picked for this catalogue alone. It is still
    /// the person's choice (`platform_chosen_by_person`), so older builds,
    /// which read only that, keep it as such.
    pub platform_from_suggestion: bool,
    /// How this source came to be registered, for provenance. Free text set by
    /// whoever added it (`"added via GUI"`), never interpreted.
    pub origin: Option<String>,
    pub added_unix_seconds: Option<u64>,
    pub health: DatSourceHealth,
    /// Keys a newer build wrote that this one does not define, kept verbatim so
    /// saving from this build does not delete them.
    pub unknown_fields: toml::Table,
}

/// Who set a catalogue's system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PlatformProvenance {
    /// No system is set.
    #[default]
    NotSet,
    /// The person chose it.
    ChosenByPerson,
    /// It was set from the catalogue's recognised header, by EmuWiz itself
    /// or by "Apply all safe matches". The person did not choose this
    /// system for this catalogue, so it is never treated as their choice.
    AppliedFromRecognition,
    /// Saved without a record of who set it (for example by an older
    /// build). Treated as strictly as a recognised system.
    Unrecorded,
}

/// What one "Apply all safe matches" wrote to one catalogue, kept with the
/// catalogue's settings so Undo survives a restart, a reload or a crash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecognitionReceipt {
    /// Identifies the apply: `<unix nanoseconds>-<SHA-256 of the settings
    /// it was applied to>`. Every catalogue set by one apply shares it.
    pub batch: String,
    /// The exact system value that apply wrote. Undo clears the system only
    /// while it is still this value.
    pub platform: String,
}

impl DatSourceEntry {
    /// Sets (or clears) the system as the person's own choice. Any
    /// recognised origin and Undo receipt is dropped, so a later Undo can
    /// never remove a choice the person made.
    pub fn set_platform_by_person(&mut self, platform: Option<String>) {
        // Clearing a system that was set is a "no" to setting it by itself.
        self.automatic_system_declined =
            platform.is_none() && (self.platform.is_some() || self.automatic_system_declined);
        self.platform_chosen_by_person = platform.is_some();
        self.platform_from_suggestion = false;
        self.platform = platform;
        self.platform_recognised_from = None;
        self.recognition_receipt = None;
        self.name_if_nameless();
    }

    /// Who set `platform`, from what is saved with it. Never guessed: a
    /// system with no record of who set it is [`PlatformProvenance::Unrecorded`].
    pub fn platform_provenance(&self) -> PlatformProvenance {
        let Some(platform) = self.platform.as_deref() else {
            return PlatformProvenance::NotSet;
        };
        if self.platform_recognised_from.is_some() {
            // A receipt naming another value means something that does not
            // record provenance changed the system afterwards.
            return match &self.recognition_receipt {
                Some(receipt) if receipt.platform != platform => PlatformProvenance::Unrecorded,
                _ => PlatformProvenance::AppliedFromRecognition,
            };
        }
        if self.platform_chosen_by_person {
            PlatformProvenance::ChosenByPerson
        } else {
            PlatformProvenance::Unrecorded
        }
    }

    /// A source with the safe defaults for a freshly registered path.
    ///
    /// Enabled is `true`, which deliberately differs from the "new sources
    /// start disabled" rule that applies to *remote* sources. A local DAT file
    /// is a file the user just picked from their own disk in a file dialog;
    /// registering it and then requiring a second click to turn it on
    /// communicates a caution that does not apply to a path they chose
    /// themselves, and nothing is fetched, executed, or written as a result.
    pub fn new(id: String, display_name: String, path: PathBuf, kind: DatSourceKind) -> Self {
        Self {
            id,
            display_name,
            path,
            kind,
            ownership: DatSourceOwnership::UserLocal,
            enabled: true,
            priority: DEFAULT_DAT_PRIORITY,
            platform: None,
            platform_recognised_from: None,
            recognition_receipt: None,
            platform_chosen_by_person: false,
            automatic_system_declined: false,
            platform_from_suggestion: false,
            origin: None,
            added_unix_seconds: Some(now_unix()),
            health: DatSourceHealth::default(),
            unknown_fields: toml::Table::new(),
        }
    }

    /// Takes what a check of the file found, and with it a name a person can
    /// read when the entry has none.
    pub fn set_health(&mut self, health: DatSourceHealth) {
        self.health = health;
        self.name_if_nameless();
    }

    /// A checksum in place of a name (a file kept under its checksum has no
    /// other) tells a person nothing: the name inside the file does, or where
    /// the list comes from and its system.
    pub(super) fn name_if_nameless(&mut self) {
        if self.display_name != UNNAMED_CATALOGUE && !is_checksum(&self.display_name) {
            return;
        }
        let header = self.health.current_header();
        let inside = header
            .and_then(|header| header.name.as_deref())
            .map(str::trim)
            .filter(|name| !name.is_empty() && !is_checksum(name));
        let source = header.and_then(|header| header.ecosystem);
        // A software list has only a short code inside, like "gx4000".
        let inside = inside.filter(|_| source != Some(DatEcosystem::MAMESoftwareList));
        self.display_name = match (inside, source, self.platform_display()) {
            (Some(name), ..) => fitting_name(name.to_string()),
            (None, Some(source), Some(system)) => {
                let source = source.label();
                let list = if source.ends_with("list") {
                    ""
                } else {
                    " list"
                };
                fitting_name(format!("{source}{list} for {system}"))
            }
            _ => UNNAMED_CATALOGUE.to_string(),
        };
    }

    /// The assigned platform's display name, or `None` when unassigned.
    ///
    /// An ID this build cannot resolve renders as itself rather than
    /// disappearing, so an unresolved assignment is visible instead of looking
    /// like no assignment at all.
    pub fn platform_display(&self) -> Option<String> {
        self.platform.as_ref().map(|id| {
            crate::canonical_platform_for_alias(id)
                .map(|canonical| crate::platform::display_name_for(canonical).to_string())
                .unwrap_or_else(|| id.clone())
        })
    }

    /// Whether the assigned platform is one this build knows.
    pub fn platform_is_resolved(&self) -> bool {
        self.platform
            .as_ref()
            .is_none_or(|id| crate::canonical_platform_for_alias(id).is_some())
    }

    /// Managed snapshots are kept in separate typed state and exposed through
    /// [`crate::dat::updates::ManagedDatReadOnlySource`]. The only non-user
    /// local registry ownership is an explicitly tagged TOSEC release-pack
    /// entry, used solely for safe selection reconciliation.
    pub fn ownership(&self) -> &DatSourceOwnership {
        &self.ownership
    }

    pub fn is_user_local(&self) -> bool {
        self.ownership().is_user_local()
    }
}

/// Why a source could not be registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatRegistryError {
    /// The ID is empty, too long, or contains something not allowed in one.
    InvalidId {
        id: String,
        reason: String,
    },
    DuplicateId {
        id: String,
    },
    /// Another entry already registers this exact path. Registering it twice
    /// would double every result it contributes without saying so.
    DuplicatePath {
        id: String,
        path: PathBuf,
    },
    /// The display name is empty or too long.
    InvalidDisplayName {
        reason: String,
    },
    /// The path failed the registered-path policy.
    Path {
        refusal: DatPathRefusal,
    },
}

impl std::fmt::Display for DatRegistryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidId { id, reason } => write!(f, "source ID '{id}' is not usable: {reason}"),
            Self::DuplicateId { id } => write!(f, "a source with ID '{id}' is already registered"),
            Self::DuplicatePath { id, path } => write!(
                f,
                "'{id}' already registers {} — adding it twice would count everything in it twice",
                path.display()
            ),
            Self::InvalidDisplayName { reason } => write!(f, "the name is not usable: {reason}"),
            Self::Path { refusal } => write!(f, "{}", refusal.detail()),
        }
    }
}

impl std::error::Error for DatRegistryError {}

/// A registered entry this build cannot fully act on, kept exactly as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedDatSetting {
    pub source_id: String,
    pub kind: UnresolvedDatSettingKind,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnresolvedDatSettingKind {
    /// A `platform` this build cannot canonicalise. The assignment is kept and
    /// re-emitted, but it will not match anything here.
    UnresolvedPlatform,
    /// Keys inside a `[[sources]]` entry that this build does not define.
    UnknownFields,
}

impl UnresolvedDatSetting {
    pub fn describe(&self) -> String {
        match self.kind {
            UnresolvedDatSettingKind::UnresolvedPlatform => format!(
                "'{}' is assigned to platform '{}', which this build does not recognise. \
                 The assignment is kept as written.",
                self.source_id, self.detail
            ),
            UnresolvedDatSettingKind::UnknownFields => format!(
                "'{}' carries settings this build does not understand ({}). \
                 They are kept as written.",
                self.source_id, self.detail
            ),
        }
    }
}

/// `size:seconds:nanoseconds`, or `None` when the file was not observed.
fn observation_of(size: Option<u64>, seconds: Option<i64>, nanos: Option<u32>) -> Option<String> {
    let (size, seconds) = (size?, seconds?);
    let nanos = nanos.map_or_else(|| "-".to_string(), |nanos| nanos.to_string());
    Some(format!("{size}:{seconds}:{nanos}"))
}

/// Names one state of a list. Every change gives a new one; a copy keeps it,
/// as it holds the same.
#[derive(Debug, Clone, Copy)]
struct Revision(u64);

impl Default for Revision {
    fn default() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

/// Lists are compared by what they hold.
impl PartialEq for Revision {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// The registered DAT sources, the DAT matching policy, and everything in the
/// file this build kept but did not interpret.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DatSourceRegistry {
    revision: Revision,
    entries: Vec<DatSourceEntry>,
    /// The DAT matching policy, carried through load/edit/save like any other
    /// user preference. `Default` means the safe defaults apply.
    policy: DatPolicyConfig,
    /// Entries taken off the list that can be put back (see [`removed`]).
    removed: Vec<removed::RemovedSource>,
    /// Top-level keys a newer build wrote, re-emitted verbatim on save.
    unknown_top_level: toml::Table,
}

impl DatSourceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a registry from a loaded configuration.
    ///
    /// Entries whose ID is unusable or duplicated are the only ones rejected,
    /// and they are reported rather than dropped silently: an ID is what every
    /// lookup names a source by, so two entries claiming one would leave the
    /// first present but unreachable.
    pub fn from_config(config: &DatSourcesConfig) -> (Self, Vec<String>) {
        let mut registry = Self {
            revision: Revision::default(),
            entries: Vec::new(),
            policy: config.policy.clone().unwrap_or_default(),
            removed: config
                .removed_sources
                .iter()
                .flatten()
                .cloned()
                .map(removed::RemovedSource::from_config)
                .collect(),
            unknown_top_level: config.unknown_fields.clone(),
        };
        let mut problems = Vec::new();
        let mut seen: BTreeMap<String, ()> = BTreeMap::new();

        for entry in config.sources.iter().flatten() {
            let id = entry.id.trim().to_string();
            if let Err(reason) = validate_source_id(&id) {
                problems.push(format!(
                    "a [[sources]] entry with ID '{}' was ignored: {reason}",
                    entry.id
                ));
                continue;
            }
            if seen.insert(id.clone(), ()).is_some() {
                problems.push(format!(
                    "a second [[sources]] entry claiming ID '{id}' was ignored"
                ));
                continue;
            }
            registry.entries.push(entry.clone().into_entry(id));
        }

        (registry, problems)
    }

    /// Serialises the registry back to the preferences shape.
    ///
    /// Every entry is written in full - a DAT source has no compiled-in default
    /// to be compared against, so "only write what differs" has nothing to mean
    /// here. Unknown keys, at both levels, are re-emitted exactly as read.
    pub fn to_config(&self) -> DatSourcesConfig {
        let sources: Vec<DatSourceConfigEntry> = self
            .sorted_all()
            .into_iter()
            .map(DatSourceConfigEntry::from_entry)
            .collect();
        DatSourcesConfig {
            sources: if sources.is_empty() {
                None
            } else {
                Some(sources)
            },
            removed_sources: (!self.removed.is_empty()).then(|| {
                self.removed
                    .iter()
                    .map(removed::RemovedSource::to_config)
                    .collect()
            }),
            policy: if self.policy == DatPolicyConfig::default() {
                None
            } else {
                Some(self.policy.clone())
            },
            unknown_fields: self.unknown_top_level.clone(),
        }
    }

    /// The same number means the same contents; a change gives a new number.
    pub fn revision(&self) -> u64 {
        self.revision.0
    }

    fn changed(&mut self) {
        self.revision = Revision::default();
    }

    /// The DAT matching policy.
    pub fn policy(&self) -> &DatPolicyConfig {
        &self.policy
    }

    /// The DAT matching policy, for editing a draft registry.
    pub fn policy_mut(&mut self) -> &mut DatPolicyConfig {
        self.changed();
        &mut self.policy
    }

    pub fn entries(&self) -> &[DatSourceEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Every source, enabled or not, in a stable order.
    ///
    /// Ordered by priority then by ID, matching the cheat registry's
    /// comparator, so enabling or disabling a source never moves it: it is
    /// already in the position it will occupy.
    pub fn sorted_all(&self) -> Vec<&DatSourceEntry> {
        let mut all: Vec<&DatSourceEntry> = self.entries.iter().collect();
        all.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
        all
    }

    /// Every enabled source, in consultation order.
    ///
    /// Used by the policy resolver for the global scope (no platform), where
    /// "participates" simply means enabled. Ordered the same way as
    /// [`Self::sorted_all`]: priority then ID.
    pub fn sorted_enabled(&self) -> Vec<&DatSourceEntry> {
        let mut enabled: Vec<&DatSourceEntry> =
            self.entries.iter().filter(|entry| entry.enabled).collect();
        enabled.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
        enabled
    }

    /// The enabled sources relevant to `platform_id`, in consultation order.
    ///
    /// A source with no platform assignment is relevant to every platform -
    /// that is what "unassigned" means for a DAT whose own header names its
    /// platform - so it is not the same as "relevant to nothing".
    pub fn sorted_enabled_for_platform(&self, platform_id: &str) -> Vec<&DatSourceEntry> {
        let normalized = crate::canonical_platform_for_alias(platform_id).unwrap_or(platform_id);
        let mut relevant: Vec<&DatSourceEntry> = self
            .entries
            .iter()
            .filter(|entry| entry.enabled)
            .filter(|entry| match &entry.platform {
                None => true,
                Some(assigned) => {
                    crate::canonical_platform_for_alias(assigned).unwrap_or(assigned) == normalized
                }
            })
            .collect();
        relevant.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
        relevant
    }

    pub fn get(&self, id: &str) -> Option<&DatSourceEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut DatSourceEntry> {
        self.changed();
        self.entries.iter_mut().find(|entry| entry.id == id)
    }

    /// Registers a source, refusing a duplicate ID or a duplicate path.
    ///
    /// The path policy is applied here rather than at save time so a bad path
    /// is reported while the user is still looking at the dialog that produced
    /// it.
    pub fn add(&mut self, entry: DatSourceEntry) -> Result<(), DatRegistryError> {
        self.check_new(&entry)?;
        validate_dat_path(&entry.path, entry.kind)
            .map_err(|refusal| DatRegistryError::Path { refusal })?;
        self.changed();
        self.entries.push(entry);
        Ok(())
    }

    /// Puts back an entry that was in this list before. Its file may be away
    /// now (an unplugged drive, a deleted folder): the entry was accepted when
    /// it was added, and comes back as it was.
    pub fn put_back(&mut self, entry: DatSourceEntry) -> Result<(), DatRegistryError> {
        self.check_new(&entry)?;
        self.changed();
        self.entries.push(entry);
        Ok(())
    }

    /// Refuses an ID, a name or a path this list cannot take.
    fn check_new(&self, entry: &DatSourceEntry) -> Result<(), DatRegistryError> {
        validate_source_id(&entry.id).map_err(|reason| DatRegistryError::InvalidId {
            id: entry.id.clone(),
            reason,
        })?;
        validate_display_name(&entry.display_name)
            .map_err(|reason| DatRegistryError::InvalidDisplayName { reason })?;
        if self.get(&entry.id).is_some() {
            return Err(DatRegistryError::DuplicateId {
                id: entry.id.clone(),
            });
        }
        if let Some(existing) = self
            .entries
            .iter()
            .find(|existing| existing.path == entry.path)
        {
            return Err(DatRegistryError::DuplicatePath {
                id: existing.id.clone(),
                path: entry.path.clone(),
            });
        }
        Ok(())
    }

    /// Removes a registry entry, and only a registry entry.
    ///
    /// Nothing on disk is touched: not the DAT file, not the folder, not
    /// anything beside them. Returns the removed entry so a caller can say what
    /// it was.
    pub fn remove(&mut self, id: &str) -> Option<DatSourceEntry> {
        let index = self.entries.iter().position(|entry| entry.id == id)?;
        self.changed();
        Some(self.entries.remove(index))
    }

    /// An ID derived from `path` that is not already taken.
    ///
    /// Derived rather than asked for: a Stage 1 user adding a DAT they just
    /// downloaded has no opinion about its stable identifier, and making them
    /// invent one is a dialog they would have to be taught to fill in. The
    /// derivation is deterministic, and the suffix only appears when it has to.
    pub fn suggest_id(&self, path: &Path) -> String {
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let base = slugify_id(&stem);
        let base = if base.is_empty() {
            "dat-source".to_string()
        } else {
            base
        };
        if self.get(&base).is_none() {
            return base;
        }
        // Bounded: the loop cannot run past the number of entries plus one,
        // because at most that many suffixes can be taken.
        for suffix in 2..=(self.entries.len() + 2) {
            let candidate = format!("{base}-{suffix}");
            if self.get(&candidate).is_none() {
                return candidate;
            }
        }
        base
    }

    /// Everything in the file this build kept but cannot act on.
    ///
    /// Deterministic order: entries in registry order, platform before fields.
    pub fn unresolved_settings(&self) -> Vec<UnresolvedDatSetting> {
        let mut out = Vec::new();
        for entry in self.sorted_all() {
            if let Some(platform) = &entry.platform
                && crate::canonical_platform_for_alias(platform).is_none()
            {
                out.push(UnresolvedDatSetting {
                    source_id: entry.id.clone(),
                    kind: UnresolvedDatSettingKind::UnresolvedPlatform,
                    detail: platform.clone(),
                });
            }
            if !entry.unknown_fields.is_empty() {
                let mut keys: Vec<&str> = entry.unknown_fields.keys().map(String::as_str).collect();
                keys.sort_unstable();
                out.push(UnresolvedDatSetting {
                    source_id: entry.id.clone(),
                    kind: UnresolvedDatSettingKind::UnknownFields,
                    detail: keys.join(", "),
                });
            }
        }
        out
    }

    /// Top-level keys retained from a file written by a newer build.
    pub fn unknown_top_level(&self) -> &toml::Table {
        &self.unknown_top_level
    }
}

/// Whether `id` is usable as a stable source identity.
///
/// The rules are the model's: ASCII letters, digits, `-`, `_`, `.`; 1–128
/// bytes; not `.` or `..`; no leading or trailing `.`; no path separators. The
/// point of forbidding separators and dot-runs is that an ID is a label, never
/// a path component - nothing may ever join it onto a directory.
pub fn validate_source_id(id: &str) -> Result<(), String> {
    if id.is_empty() {
        return Err("it is empty".to_string());
    }
    if id.len() > MAX_SOURCE_ID_BYTES {
        return Err(format!(
            "it is {} bytes; the limit is {MAX_SOURCE_ID_BYTES}",
            id.len()
        ));
    }
    if id == "." || id == ".." {
        return Err("'.' and '..' are not names".to_string());
    }
    if id.starts_with('.') || id.ends_with('.') {
        return Err("it must not start or end with '.'".to_string());
    }
    if let Some(bad) = id
        .chars()
        .find(|ch| !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')))
    {
        return Err(format!(
            "'{bad}' is not allowed; use ASCII letters, digits, '-', '_' or '.'"
        ));
    }
    Ok(())
}

fn validate_display_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("it is empty".to_string());
    }
    if name.len() > MAX_DISPLAY_NAME_BYTES {
        return Err(format!(
            "it is {} bytes; the limit is {MAX_DISPLAY_NAME_BYTES}",
            name.len()
        ));
    }
    Ok(())
}

/// Turns arbitrary text into something [`validate_source_id`] accepts.
fn slugify_id(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if matches!(ch, '-' | '_' | '.' | ' ') && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= MAX_SOURCE_ID_BYTES {
            break;
        }
    }
    out.trim_matches(['-', '.']).to_string()
}

/// A display name derived from a path, for a source the user did not name.
pub fn suggest_display_name(path: &Path) -> String {
    let raw = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let mut name = raw.trim().to_string();
    if name.is_empty() {
        name = "DAT source".to_string();
    }
    if is_checksum(&name) {
        name = UNNAMED_CATALOGUE.to_string();
    }
    fitting_name(name)
}

/// What a catalogue is called until its name is known.
pub const UNNAMED_CATALOGUE: &str = "One of your catalogues";

/// Whether `name` is an MD5, SHA-1 or SHA-256, alone or as a file's name.
pub fn is_checksum(name: &str) -> bool {
    let name = name.trim();
    let bare = match name.rsplit_once('.') {
        Some((bare, ending)) if ending.len() <= 4 => bare,
        _ => name,
    };
    matches!(bare.len(), 32 | 40 | 64) && bare.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn fitting_name(mut name: String) -> String {
    // Truncated on a character boundary, so a long filename cannot produce an
    // invalid name or a panic.
    if name.len() > MAX_DISPLAY_NAME_BYTES {
        let mut end = MAX_DISPLAY_NAME_BYTES;
        while end > 0 && !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
    }
    name
}

pub(crate) fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;

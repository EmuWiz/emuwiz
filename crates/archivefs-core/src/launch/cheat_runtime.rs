//! Per-launch cheat runtime executor (Phase 1 backbone).
//!
//! This is the executor half of the per-launch cheat design
//! (`docs/design/CHEAT_PER_LAUNCH_WORKSPACE_V1.md`). The planner in
//! [`cheat_launch_plan`](super::cheat_launch_plan) says *what* should happen;
//! this module makes it happen safely for exactly one launch:
//!
//! ```text
//! PLANNER      -> CheatRuntimePlan   (what to create, which arguments to add)
//! ADAPTER      -> builds that plan from emulator-specific material
//! EXECUTOR     -> validates, materialises an EmuWiz-owned workspace, hands the
//!                 extra arguments to the canonical launcher, records a receipt
//! LAUNCHER     -> the existing canonical spawn path (never a second launcher)
//! CLEANUP      -> removes only the verified EmuWiz-owned workspace
//! ```
//!
//! # What this does not claim
//!
//! Creating a config file is not proof that a cheat ran. The receipt keeps
//! those apart: `Materialised` (files exist), `PassedToEmulator` (the process
//! was started with the prepared arguments), `ProcessStarted`, and
//! `RuntimeEffectUnknown`. Phase 1 has no in-game verification, so a
//! successful launch only ever means "the emulator was launched with the
//! prepared cheat configuration" - never "the cheat worked".
//!
//! # Safety rules
//!
//! * Temporary, per-launch, explicit, reversible. Nothing permanent is
//!   edited; real emulator configuration, saves, cheat files and source media
//!   are only ever read (and fingerprinted before and after).
//! * Everything is created under one fresh directory directly below the
//!   approved root, named `cheats-<launch id>`. An existing path is never
//!   reused, no path may leave the workspace, and files are created with
//!   `create_new` and owner-only permissions.
//! * Cleanup removes a directory only after checking that it is a direct,
//!   non-symlink child of the approved root with a valid EmuWiz marker for
//!   the same launch. A path supplied by saved state is never trusted on its
//!   own. Failure is reported and the tree is left for explicit cleanup; it is
//!   never widened, and a running emulator's files are never deleted.
//! * A crash leaves the workspace behind. [`scan_cheat_runtime_workspaces`]
//!   (read-only) classifies what is there and [`cleanup_stale_workspace`]
//!   removes one explicitly; foreign or unreadable directories are never
//!   touched.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::cheat_launch_plan::{
    LaunchStateClass, LaunchStateExpectation, StateBaseline, StateExpectation, StateOutcome,
    ViolationSeverity, capture_baseline, verify_expectation,
};
use super::retroarch_resource_projection::{
    approved_retroarch_data_launch_root, approved_retroarch_launch_root,
};
use super::standalone_save_export::rename_no_replace;

pub const WORKSPACE_MARKER_NAME: &str = ".emuwiz-cheat-runtime.json";
pub const WORKSPACE_DIR_PREFIX: &str = "cheats-";
pub const MARKER_SCHEMA_VERSION: u32 = 1;
pub const RECEIPT_SCHEMA_VERSION: u32 = 1;
/// Workspaces younger than this are never reported as stale.
pub const DEFAULT_STALE_GRACE_SECS: u64 = 120;
/// Workspace folders an emulator core may use for the player's own data (a
/// RetroArch core can keep saves or settings under its system folder). If
/// anything new or changed is in one after the game, clean-up moves it out
/// instead of deleting it.
const PLAYER_DATA_DIRS: &[&str] = &["retroarch/profile/system"];
/// Inside a workspace: what EmuWiz itself put in a player-data folder.
const PLACED_MANIFEST_NAME: &str = ".emuwiz-placed-files.json";
/// A kept folder's name starts with this, never with [`WORKSPACE_DIR_PREFIX`],
/// so the stale-workspace scan never lists or removes it.
pub const KEPT_FOLDER_PREFIX: &str = "kept-";
/// Inspection bound: past this many entries a folder is kept unread.
const MAX_KEEP_SCAN_ENTRIES: usize = 10_000;
/// The most entries the look at start reads in one folder, so a folder
/// filled by something else never holds EmuWiz's start up.
const MAX_RECOVERY_ENTRIES: usize = 512;

const MAX_MARKER_BYTES: u64 = 64 * 1024;
const MAX_RUNTIME_FILE_BYTES: usize = 1024 * 1024;
const MAX_VERIFIED_RESOURCE_BYTES: usize = 8 * 1024 * 1024;
const MAX_RUNTIME_FILES: usize = 32;
// Includes the verified native RetroArch executable (about 16 MiB). Format
// parsers retain their smaller independent limits.
const MAX_SOURCE_HASH_BYTES: u64 = 32 * 1024 * 1024;
const MAX_RECEIPT_ERRORS: usize = 16;
const MAX_ERROR_CHARS: usize = 300;
/// A note that names a folder the player needs: its words are bounded by
/// this, and the folder (bounded by the system's own path limit) is always
/// kept whole after them.
pub(crate) const MAX_FOLDER_NOTE_WORDS: usize = 700;
const MAX_NOTE_PATH_CHARS: usize = 4096;
const MAX_LAUNCH_ID_CHARS: usize = 64;

// ---------------------------------------------------------------------
// Truthful stages and the receipt
// ---------------------------------------------------------------------

/// How far one launch got. Each stage means exactly what its name says and no
/// more; none of them is evidence that a cheat took effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CheatRuntimeStage {
    /// A validated plan exists. Nothing was created.
    Planned,
    /// The workspace and its files exist on disk.
    Materialised,
    /// The process was started with the prepared arguments.
    PassedToEmulator,
    /// A process id exists for that launch.
    ProcessStarted,
    /// The emulator is running or ran; whether any cheat took effect is not
    /// known and nothing in Phase 1 can establish it.
    RuntimeEffectUnknown,
    /// The EmuWiz-owned workspace was removed.
    CleanedUp,
}

/// Whether the in-game effect is known. Phase 1 can only say `Unknown`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RuntimeEffect {
    /// No runtime-effect test exists for this launch.
    Unknown,
    /// No cheat was part of this launch.
    NotApplicable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MaterialisationOutcome {
    NotAttempted,
    Materialised {
        /// Workspace-relative names of what was created.
        created: Vec<String>,
    },
    Refused {
        reason: RuntimeRefusal,
    },
    Failed {
        detail: String,
        rolled_back: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum HandoffOutcome {
    NotAttempted,
    /// Materialisation did not succeed, so nothing was handed over.
    NotReached,
    PassedToEmulator,
    SpawnFailed {
        detail: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitSummary {
    pub success: bool,
    pub code: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSummary {
    pub pid: u32,
    pub exit: Option<ExitSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CleanupOutcome {
    NotAttempted,
    /// There was nothing to clean (no cheats, or nothing was created).
    NotNeeded,
    Completed,
    Failed {
        detail: String,
    },
    /// The emulator may still be using the files; they are left in place.
    DeferredEmulatorRunning,
}

/// One selected cheat as recorded in the receipt. Source paths are not kept.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ReceiptCheat {
    pub logical_id: String,
    pub variant_id: String,
    pub title: String,
    pub provider: String,
    pub source_id: String,
}

/// One before/after comparison. Only the file name is kept, not the full path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateCheckRecord {
    pub label: String,
    pub class: LaunchStateClass,
    pub outcome: StateCheckOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum StateCheckOutcome {
    Unchanged,
    /// Changed in a way the plan allows (real saves).
    ChangedAsExpected,
    Violation {
        severity: ViolationSeverity,
    },
}

/// Bounded, secret-free account of one launch. No ROM or cheat-source paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheatRuntimeReceipt {
    pub schema_version: u32,
    pub launch_id: String,
    pub game_identity: String,
    pub adapter_id: String,
    pub cheats: Vec<ReceiptCheat>,
    /// An EmuWiz temporary directory, not a user path.
    pub workspace_root: Option<PathBuf>,
    /// Stages reached, in order. Never contains a stage that did not happen.
    pub stages: Vec<CheatRuntimeStage>,
    pub materialisation: MaterialisationOutcome,
    pub handoff: HandoffOutcome,
    pub process: Option<ProcessSummary>,
    pub runtime_effect: RuntimeEffect,
    pub state_checks: Vec<StateCheckRecord>,
    pub cleanup: CleanupOutcome,
    /// Plain-language things the user should know (for example that their own
    /// emulator settings were not inherited). Not failures.
    pub notes: Vec<String>,
    pub errors: Vec<String>,
}

impl CheatRuntimeReceipt {
    fn new(plan: &CheatRuntimePlan) -> Self {
        Self {
            schema_version: RECEIPT_SCHEMA_VERSION,
            launch_id: plan.launch_id.clone(),
            game_identity: plan.game_identity.clone(),
            adapter_id: plan.adapter_id.clone(),
            cheats: plan.cheats.clone(),
            workspace_root: None,
            stages: vec![CheatRuntimeStage::Planned],
            materialisation: MaterialisationOutcome::NotAttempted,
            handoff: HandoffOutcome::NotAttempted,
            process: None,
            runtime_effect: RuntimeEffect::Unknown,
            state_checks: Vec::new(),
            cleanup: CleanupOutcome::NotAttempted,
            notes: Vec::new(),
            errors: Vec::new(),
        }
    }

    fn reach(&mut self, stage: CheatRuntimeStage) {
        if !self.stages.contains(&stage) {
            self.stages.push(stage);
        }
    }

    fn error(&mut self, text: impl AsRef<str>) {
        if self.errors.len() < MAX_RECEIPT_ERRORS {
            self.errors
                .push(text.as_ref().chars().take(MAX_ERROR_CHARS).collect());
        }
    }

    fn note(&mut self, text: impl AsRef<str>) {
        if self.notes.len() < MAX_RECEIPT_ERRORS {
            self.notes
                .push(text.as_ref().chars().take(MAX_ERROR_CHARS).collect());
        }
    }

    /// A note that ends with a folder the player needs: the words are
    /// bounded, the folder is always kept whole. False when the notes are
    /// full and nothing was said, so the caller does not count it as said.
    #[must_use]
    fn note_with_folder(&mut self, words: &str, folder: &Path) -> bool {
        if self.notes.len() >= MAX_RECEIPT_ERRORS {
            return false;
        }
        let words: String = words.chars().take(MAX_FOLDER_NOTE_WORDS).collect();
        let folder: String = folder
            .display()
            .to_string()
            .chars()
            .take(MAX_NOTE_PATH_CHARS)
            .collect();
        self.notes.push(format!(
            "{words} Until then this launch's folder stays as it is, with anything the game \
             saved in it: {folder}"
        ));
        true
    }

    /// The furthest stage reached.
    #[must_use]
    pub fn highest_stage(&self) -> CheatRuntimeStage {
        self.stages
            .iter()
            .copied()
            .max()
            .unwrap_or(CheatRuntimeStage::Planned)
    }

    /// True once a state check found a violation.
    #[must_use]
    pub fn has_violation(&self) -> bool {
        self.state_checks
            .iter()
            .any(|check| matches!(check.outcome, StateCheckOutcome::Violation { .. }))
    }
}

// ---------------------------------------------------------------------
// Refusals
// ---------------------------------------------------------------------

/// Why a runtime plan was refused before anything was created.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum RuntimeRefusal {
    /// The live game is not the game the plan was made for.
    GameMismatch,
    /// The live emulator is not the emulator the plan was made for.
    EmulatorMismatch,
    /// The plan changed after it was built.
    StalePlan,
    /// A source cheat file no longer matches what was planned.
    CheatEvidenceChanged {
        source: String,
    },
    /// A required source cheat file is gone or unreadable.
    CheatMaterialMissing {
        source: String,
    },
    InvalidLaunchId,
    WorkspaceOutsideApprovedRoot,
    ApprovedRootUnsafe,
    /// Something already exists at the workspace path; it is never reused.
    WorkspaceExists,
    PathEscapesWorkspace {
        path: String,
    },
    SymlinkInWorkspace {
        path: String,
    },
    PlanShape {
        detail: String,
    },
}

impl std::fmt::Display for RuntimeRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for RuntimeRefusal {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MaterialiseError {
    Refused(RuntimeRefusal),
    Failed { detail: String, rolled_back: bool },
}

// ---------------------------------------------------------------------
// The generic runtime plan
// ---------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeFileKind {
    /// Generated emulator configuration.
    Config,
    /// Generated cheat material.
    CheatMaterial,
    /// A bounded resource copy with an immutable source hash (e.g. a PS2
    /// BIOS). Config/cheat limits do not change. Materialized read-only;
    /// associated writable state belongs in separate workspace files.
    VerifiedResource,
}

/// One file to create. `sha256` is checked against `bytes` before writing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeFile {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub kind: RuntimeFileKind,
}

impl RuntimeFile {
    #[must_use]
    pub fn new(path: PathBuf, bytes: Vec<u8>, kind: RuntimeFileKind) -> Self {
        let sha256 = sha256_hex(&bytes);
        Self {
            path,
            bytes,
            sha256,
            kind,
        }
    }
}

/// A read-only source the plan was built from, re-checked before launch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceBinding {
    pub path: PathBuf,
    pub expected_sha256: String,
}

/// What the live launch says it is. Checked against the plan; never trusted
/// from the moment the plan was built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveLaunchBinding {
    pub game_identity: String,
    pub adapter_id: String,
}

/// Where workspaces may live.
#[derive(Clone, Debug)]
pub struct CheatRuntimeRoots {
    pub approved_root: PathBuf,
}

impl Default for CheatRuntimeRoots {
    /// Phase 1 uses the approved root the RetroArch planner already pins.
    fn default() -> Self {
        Self {
            approved_root: approved_retroarch_launch_root(),
        }
    }
}

impl CheatRuntimeRoots {
    /// Every root a workspace may live under (the temporary root and, when
    /// resolvable, the EmuWiz data root used for Flatpak). A stale-workspace
    /// scan must look at each of them.
    #[must_use]
    pub fn all_known() -> Vec<Self> {
        let mut roots = vec![Self::default()];
        roots.extend(
            approved_retroarch_data_launch_root().map(|approved_root| Self { approved_root }),
        );
        roots
    }
}

/// An emulator-agnostic description of one launch's temporary material.
/// Adapters build it; the executor materialises it. Fields are crate-private
/// so a plan cannot be altered after its digest is computed.
#[derive(Clone, Debug)]
pub struct CheatRuntimePlan {
    pub(crate) launch_id: String,
    pub(crate) adapter_id: String,
    pub(crate) game_identity: String,
    pub(crate) root: PathBuf,
    pub(crate) directories: Vec<PathBuf>,
    pub(crate) files: Vec<RuntimeFile>,
    pub(crate) extra_arguments: Vec<OsString>,
    pub(crate) sources: Vec<SourceBinding>,
    pub(crate) expectations: Vec<LaunchStateExpectation>,
    pub(crate) cheats: Vec<ReceiptCheat>,
    pub(crate) digest: String,
}

/// Inputs an adapter supplies to build a plan.
#[derive(Clone, Debug)]
pub struct CheatRuntimePlanParts {
    pub launch_id: String,
    pub adapter_id: String,
    pub game_identity: String,
    pub root: PathBuf,
    pub directories: Vec<PathBuf>,
    pub files: Vec<RuntimeFile>,
    pub extra_arguments: Vec<OsString>,
    pub sources: Vec<SourceBinding>,
    pub expectations: Vec<LaunchStateExpectation>,
    pub cheats: Vec<ReceiptCheat>,
}

/// The workspace directory name for a launch id.
#[must_use]
pub fn workspace_name(launch_id: &str) -> String {
    format!("{WORKSPACE_DIR_PREFIX}{launch_id}")
}

fn valid_launch_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= MAX_LAUNCH_ID_CHARS
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn normal_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
}

impl CheatRuntimePlan {
    /// Validates the shape and computes the digest. Nothing touches the disk.
    pub fn new(parts: CheatRuntimePlanParts) -> Result<Self, RuntimeRefusal> {
        if !valid_launch_id(&parts.launch_id) {
            return Err(RuntimeRefusal::InvalidLaunchId);
        }
        if !normal_absolute(&parts.root)
            || parts.root.file_name().and_then(|n| n.to_str())
                != Some(workspace_name(&parts.launch_id).as_str())
        {
            return Err(RuntimeRefusal::WorkspaceOutsideApprovedRoot);
        }
        if parts.files.is_empty() || parts.files.len() > MAX_RUNTIME_FILES {
            return Err(RuntimeRefusal::PlanShape {
                detail: format!("{} files", parts.files.len()),
            });
        }
        for path in parts
            .directories
            .iter()
            .chain(parts.files.iter().map(|file| &file.path))
        {
            if !normal_absolute(path) || path == &parts.root || !path.starts_with(&parts.root) {
                return Err(RuntimeRefusal::PathEscapesWorkspace {
                    path: path.display().to_string(),
                });
            }
        }
        for file in &parts.files {
            let limit = if file.kind == RuntimeFileKind::VerifiedResource {
                if !parts
                    .sources
                    .iter()
                    .any(|source| source.expected_sha256 == file.sha256)
                {
                    return Err(RuntimeRefusal::PlanShape {
                        detail: "resource has no immutable source binding".into(),
                    });
                }
                MAX_VERIFIED_RESOURCE_BYTES
            } else {
                MAX_RUNTIME_FILE_BYTES
            };
            if file.bytes.len() > limit || sha256_hex(&file.bytes) != file.sha256 {
                return Err(RuntimeRefusal::PlanShape {
                    detail: format!("file {}", file.path.display()),
                });
            }
        }
        let mut plan = Self {
            launch_id: parts.launch_id,
            adapter_id: parts.adapter_id,
            game_identity: parts.game_identity,
            root: parts.root,
            directories: parts.directories,
            files: parts.files,
            extra_arguments: parts.extra_arguments,
            sources: parts.sources,
            expectations: parts.expectations,
            cheats: parts.cheats,
            digest: String::new(),
        };
        plan.directories.sort();
        plan.directories.dedup();
        plan.digest = plan.compute_digest();
        Ok(plan)
    }

    /// Add immutable launch-boundary evidence (e.g. a trainer pin and core)
    /// before materialisation. These bindings participate in the plan digest
    /// and the runtime's pre-handoff revalidation.
    pub(crate) fn with_source_bindings(mut self, bindings: &[SourceBinding]) -> Self {
        self.sources.extend_from_slice(bindings);
        self.digest = self.compute_digest();
        self
    }

    #[must_use]
    pub fn launch_id(&self) -> &str {
        &self.launch_id
    }

    #[must_use]
    pub fn adapter_id(&self) -> &str {
        &self.adapter_id
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// The arguments to add to the canonical launcher's command.
    #[must_use]
    pub fn extra_arguments(&self) -> &[OsString] {
        &self.extra_arguments
    }

    #[must_use]
    pub fn files(&self) -> &[RuntimeFile] {
        &self.files
    }

    fn compute_digest(&self) -> String {
        #[derive(Serialize)]
        struct View<'a> {
            launch_id: &'a str,
            adapter_id: &'a str,
            game_identity: &'a str,
            root: &'a Path,
            directories: &'a [PathBuf],
            files: Vec<(&'a Path, &'a str, RuntimeFileKind)>,
            extra_arguments: Vec<String>,
            sources: &'a [SourceBinding],
            expectations: &'a [LaunchStateExpectation],
            cheats: &'a [ReceiptCheat],
        }
        let view = View {
            launch_id: &self.launch_id,
            adapter_id: &self.adapter_id,
            game_identity: &self.game_identity,
            root: &self.root,
            directories: &self.directories,
            files: self
                .files
                .iter()
                .map(|f| (f.path.as_path(), f.sha256.as_str(), f.kind))
                .collect(),
            extra_arguments: self
                .extra_arguments
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect(),
            sources: &self.sources,
            expectations: &self.expectations,
            cheats: &self.cheats,
        };
        sha256_hex(&serde_json::to_vec(&view).unwrap_or_default())
    }

    pub(crate) fn verify_sources(&self) -> Result<(), RuntimeRefusal> {
        for source in &self.sources {
            match hash_source(&source.path) {
                Ok(hash) if hash == source.expected_sha256 => {}
                Ok(_) => {
                    return Err(RuntimeRefusal::CheatEvidenceChanged {
                        source: file_label(&source.path),
                    });
                }
                Err(()) => {
                    return Err(RuntimeRefusal::CheatMaterialMissing {
                        source: file_label(&source.path),
                    });
                }
            }
        }
        Ok(())
    }

    fn verify_digest(&self) -> Result<(), RuntimeRefusal> {
        if self.compute_digest() == self.digest {
            Ok(())
        } else {
            Err(RuntimeRefusal::StalePlan)
        }
    }
}

// ---------------------------------------------------------------------
// Ownership marker and owner lease
// ---------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerState {
    Materialised,
    LaunchAttempted,
    EmulatorStarted,
    SpawnFailed,
    CleanupStarted,
}

/// Proof that EmuWiz created a workspace, for whom, and by which process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceMarker {
    pub schema_version: u32,
    pub created_by: String,
    pub launch_id: String,
    pub game_identity: String,
    pub adapter_id: String,
    pub plan_digest: String,
    pub cheat_ids: Vec<String>,
    pub created_unix: u64,
    pub owner_pid: u32,
    pub owner_start_ticks: Option<u64>,
    pub state: MarkerState,
    pub emulator_pid: Option<u32>,
    /// RetroArch: settings changed during play that are still to be saved,
    /// so an EmuWiz restart finishes them. An older journal has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_waiting:
        Option<super::cheat_runtime_retroarch::settings_writeback::pending::SettingsWaiting>,
}

/// A launch folder's journal, read only if the folder is provably EmuWiz's.
pub(crate) fn read_journal(
    approved_root: &Path,
    root: &Path,
) -> Result<WorkspaceMarker, CleanupError> {
    approved_root_is_ours(approved_root)?;
    verify_owned(approved_root, root)
}

/// Whether the EmuWiz that made this journal is still running.
pub(crate) fn journal_owner_alive(marker: &WorkspaceMarker) -> bool {
    owner_is_alive(marker.owner_pid, marker.owner_start_ticks)
}

/// Changes the settings part of a launch folder's journal (everything else
/// as it is on disk), atomically.
pub(crate) fn update_settings_waiting(
    approved_root: &Path,
    root: &Path,
    change: impl FnOnce(
        &mut Option<super::cheat_runtime_retroarch::settings_writeback::pending::SettingsWaiting>,
    ),
) -> std::io::Result<()> {
    let mut marker =
        verify_owned(approved_root, root).map_err(|e| std::io::Error::other(format!("{e:?}")))?;
    change(&mut marker.settings_waiting);
    update_marker(root, &marker)
}

/// Settings changed during play still wait in this launch folder: it is
/// never removed then.
fn settings_wait(marker: &WorkspaceMarker) -> bool {
    marker
        .settings_waiting
        .as_ref()
        .is_some_and(|part| part.waiting())
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn proc_alive(pid: u32) -> bool {
    Path::new("/proc").join(pid.to_string()).is_dir()
}

/// Field 22 of `/proc/<pid>/stat`: stable for the life of a process, and
/// different for a later process that reuses the id.
pub(crate) fn start_ticks(pid: u32) -> Option<u64> {
    let text = fs::read_to_string(Path::new("/proc").join(pid.to_string()).join("stat")).ok()?;
    let after = text.rsplit_once(')')?.1;
    after.split_whitespace().nth(19)?.parse().ok()
}

/// Whether the recorded owner is still the same live process. Unknown is
/// treated as alive: an uncertain owner is never swept.
pub(crate) fn owner_is_alive(pid: u32, recorded_ticks: Option<u64>) -> bool {
    if !proc_alive(pid) {
        return false;
    }
    match (recorded_ticks, start_ticks(pid)) {
        (Some(recorded), Some(now)) => recorded == now,
        _ => true,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn hash_source(path: &Path) -> Result<String, ()> {
    let metadata = fs::symlink_metadata(path).map_err(|_| ())?;
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() > MAX_SOURCE_HASH_BYTES
    {
        return Err(());
    }
    let mut bytes = Vec::new();
    super::process_spawn::open_regular_file_nonblocking(path)
        .and_then(|f| f.take(MAX_SOURCE_HASH_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| ())?;
    if bytes.len() as u64 > MAX_SOURCE_HASH_BYTES {
        return Err(());
    }
    Ok(sha256_hex(&bytes))
}

// ---------------------------------------------------------------------
// Workspace
// ---------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CleanupError {
    OutsideApprovedRoot,
    NotAWorkspaceName,
    RootMissing,
    RootIsSymlink,
    NotADirectory,
    MarkerMissing,
    MarkerInvalid,
    WrongLaunch,
    /// The directory belongs to another user, so it is not ours to remove.
    NotOwnedByCurrentUser,
    /// Anyone on the machine could write to it (world writable).
    UnsafePermissions,
    Failed(String),
}

/// An EmuWiz-owned, per-launch directory.
#[derive(Debug)]
pub struct CheatRuntimeWorkspace {
    root: PathBuf,
    approved_root: PathBuf,
    marker: WorkspaceMarker,
}

fn private_dir(path: &Path) -> std::io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)
}

fn private_file(path: &Path) -> std::io::Result<fs::File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

fn write_marker_new(root: &Path, marker: &WorkspaceMarker) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(marker).map_err(std::io::Error::other)?;
    let mut file = private_file(&root.join(WORKSPACE_MARKER_NAME))?;
    file.write_all(&bytes)?;
    file.sync_all()
}

/// Replaces the marker atomically (new file, then rename) inside the workspace.
fn update_marker(root: &Path, marker: &WorkspaceMarker) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(marker).map_err(std::io::Error::other)?;
    let temporary = root.join(".emuwiz-cheat-runtime.json.tmp");
    let _ = fs::remove_file(&temporary);
    let mut file = private_file(&temporary)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, root.join(WORKSPACE_MARKER_NAME))
}

fn read_marker(root: &Path) -> Result<WorkspaceMarker, CleanupError> {
    let path = root.join(WORKSPACE_MARKER_NAME);
    let metadata = fs::symlink_metadata(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CleanupError::MarkerMissing
        } else {
            CleanupError::Failed(e.to_string())
        }
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > MAX_MARKER_BYTES
    {
        return Err(CleanupError::MarkerInvalid);
    }
    let bytes = fs::read(&path).map_err(|e| CleanupError::Failed(e.to_string()))?;
    let marker: WorkspaceMarker =
        serde_json::from_slice(&bytes).map_err(|_| CleanupError::MarkerInvalid)?;
    if marker.schema_version != MARKER_SCHEMA_VERSION || marker.created_by != "emuwiz" {
        return Err(CleanupError::MarkerInvalid);
    }
    Ok(marker)
}

/// Checks everything that must be true before a directory may be removed, and
/// returns its marker. This is the only gate to deletion.
fn verify_owned(approved_root: &Path, root: &Path) -> Result<WorkspaceMarker, CleanupError> {
    if !normal_absolute(root) || !normal_absolute(approved_root) {
        return Err(CleanupError::OutsideApprovedRoot);
    }
    if root.parent() != Some(approved_root) {
        return Err(CleanupError::OutsideApprovedRoot);
    }
    let name = root
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(CleanupError::NotAWorkspaceName)?;
    let id = name
        .strip_prefix(WORKSPACE_DIR_PREFIX)
        .filter(|id| valid_launch_id(id))
        .ok_or(CleanupError::NotAWorkspaceName)?;
    let metadata = fs::symlink_metadata(root).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CleanupError::RootMissing
        } else {
            CleanupError::Failed(e.to_string())
        }
    })?;
    if metadata.file_type().is_symlink() {
        return Err(CleanupError::RootIsSymlink);
    }
    if !metadata.is_dir() {
        return Err(CleanupError::NotADirectory);
    }
    if metadata.uid() != effective_uid() {
        return Err(CleanupError::NotOwnedByCurrentUser);
    }
    if metadata.mode() & 0o002 != 0 {
        return Err(CleanupError::UnsafePermissions);
    }
    let marker = read_marker(root)?;
    if marker.launch_id != id {
        return Err(CleanupError::WrongLaunch);
    }
    Ok(marker)
}

impl CheatRuntimeWorkspace {
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn marker(&self) -> &WorkspaceMarker {
        &self.marker
    }

    /// Validates a plan and creates its workspace. Fails closed: on any error
    /// everything created so far is removed and nothing is launched.
    pub fn materialise(
        plan: &CheatRuntimePlan,
        binding: &LiveLaunchBinding,
        roots: &CheatRuntimeRoots,
    ) -> Result<(Self, Vec<String>), MaterialiseError> {
        let refuse = |r: RuntimeRefusal| Err(MaterialiseError::Refused(r));
        if binding.game_identity != plan.game_identity {
            return refuse(RuntimeRefusal::GameMismatch);
        }
        if binding.adapter_id != plan.adapter_id {
            return refuse(RuntimeRefusal::EmulatorMismatch);
        }
        if let Err(r) = plan.verify_digest() {
            return refuse(r);
        }
        let approved = &roots.approved_root;
        if !normal_absolute(approved) || plan.root.parent() != Some(approved.as_path()) {
            return refuse(RuntimeRefusal::WorkspaceOutsideApprovedRoot);
        }
        if let Err(reason) = plan.verify_sources() {
            return refuse(reason);
        }
        // The approved root is EmuWiz's own temporary area. It may be created,
        // but never a symlink.
        match fs::symlink_metadata(approved) {
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                return refuse(RuntimeRefusal::ApprovedRootUnsafe);
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(approved)
                    .map_err(|e| MaterialiseError::Failed {
                        detail: e.to_string(),
                        rolled_back: true,
                    })?;
            }
            Err(e) => {
                return Err(MaterialiseError::Failed {
                    detail: e.to_string(),
                    rolled_back: true,
                });
            }
        }
        match fs::symlink_metadata(&plan.root) {
            Ok(_) => return refuse(RuntimeRefusal::WorkspaceExists),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(MaterialiseError::Failed {
                    detail: e.to_string(),
                    rolled_back: true,
                });
            }
        }

        let mut created: Vec<PathBuf> = Vec::new();
        let fail = |created: &mut Vec<PathBuf>, root: &Path, detail: String| {
            let rolled_back = rollback(created, root);
            MaterialiseError::Failed {
                detail,
                rolled_back,
            }
        };

        if let Err(e) = private_dir(&plan.root) {
            return Err(if e.kind() == std::io::ErrorKind::AlreadyExists {
                MaterialiseError::Refused(RuntimeRefusal::WorkspaceExists)
            } else {
                MaterialiseError::Failed {
                    detail: e.to_string(),
                    rolled_back: true,
                }
            });
        }
        created.push(plan.root.clone());

        let marker = WorkspaceMarker {
            schema_version: MARKER_SCHEMA_VERSION,
            created_by: "emuwiz".into(),
            launch_id: plan.launch_id.clone(),
            game_identity: plan.game_identity.clone(),
            adapter_id: plan.adapter_id.clone(),
            plan_digest: plan.digest.clone(),
            cheat_ids: plan
                .cheats
                .iter()
                .map(|c| format!("{}:{}", c.logical_id, c.variant_id))
                .collect(),
            created_unix: now_unix(),
            owner_pid: std::process::id(),
            owner_start_ticks: start_ticks(std::process::id()),
            state: MarkerState::Materialised,
            emulator_pid: None,
            settings_waiting: None,
        };
        if let Err(e) = write_marker_new(&plan.root, &marker) {
            return Err(fail(&mut created, &plan.root, e.to_string()));
        }
        created.push(plan.root.join(WORKSPACE_MARKER_NAME));

        for directory in &plan.directories {
            // Parents first (sorted), each a real directory inside the workspace.
            let parent = directory.parent().unwrap_or(&plan.root);
            if !is_real_dir(parent) {
                return Err(fail(
                    &mut created,
                    &plan.root,
                    format!("parent of {} is not a real directory", directory.display()),
                ));
            }
            if let Err(e) = private_dir(directory) {
                return Err(fail(&mut created, &plan.root, e.to_string()));
            }
            created.push(directory.clone());
        }
        for file in &plan.files {
            let parent = file.path.parent().unwrap_or(&plan.root);
            if !is_real_dir(parent) {
                return Err(fail(
                    &mut created,
                    &plan.root,
                    format!("parent of {} is not a real directory", file.path.display()),
                ));
            }
            let result = private_file(&file.path).and_then(|mut f| {
                f.write_all(&file.bytes)?;
                if file.kind == RuntimeFileKind::VerifiedResource {
                    use std::os::unix::fs::PermissionsExt;
                    f.set_permissions(fs::Permissions::from_mode(0o400))?;
                }
                f.sync_all()
            });
            if let Err(e) = result {
                return Err(fail(&mut created, &plan.root, e.to_string()));
            }
            created.push(file.path.clone());
            match fs::read(&file.path) {
                Ok(read) if sha256_hex(&read) == file.sha256 => {}
                _ => {
                    return Err(fail(
                        &mut created,
                        &plan.root,
                        format!("{} did not read back as written", file.path.display()),
                    ));
                }
            }
        }

        // Record what EmuWiz itself put in a player-data folder, so clean-up
        // counts only new or changed files there as the game's.
        let placed: Vec<PlacedFile> = plan
            .files
            .iter()
            .filter_map(|file| {
                let relative = file.path.strip_prefix(&plan.root).ok()?;
                PLAYER_DATA_DIRS
                    .iter()
                    .any(|dir| relative.starts_with(dir))
                    .then(|| PlacedFile {
                        path: relative.to_string_lossy().into_owned(),
                        len: file.bytes.len() as u64,
                        sha256: file.sha256.clone(),
                    })
            })
            .collect();
        if !placed.is_empty() {
            let manifest = plan.root.join(PLACED_MANIFEST_NAME);
            let result = serde_json::to_vec(&placed)
                .map_err(std::io::Error::other)
                .and_then(|bytes| {
                    let mut f = private_file(&manifest)?;
                    f.write_all(&bytes)?;
                    f.sync_all()
                });
            if let Err(e) = result {
                return Err(fail(&mut created, &plan.root, e.to_string()));
            }
            created.push(manifest);
        }

        let names = created
            .iter()
            .skip(1)
            .filter_map(|p| p.strip_prefix(&plan.root).ok())
            .map(|p| p.display().to_string())
            .filter(|n| n != WORKSPACE_MARKER_NAME && n != PLACED_MANIFEST_NAME)
            .collect();
        Ok((
            Self {
                root: plan.root.clone(),
                approved_root: approved.clone(),
                marker,
            },
            names,
        ))
    }

    /// Records a state change in the marker so a crash leaves truthful
    /// recovery information.
    pub fn set_state(
        &mut self,
        state: MarkerState,
        emulator_pid: Option<u32>,
    ) -> std::io::Result<()> {
        // Never rewrite a marker whose ownership can no longer be proven.
        let on_disk = verify_owned(&self.approved_root, &self.root)
            .map_err(|e| std::io::Error::other(format!("{e:?}")))?;
        if on_disk.plan_digest != self.marker.plan_digest {
            return Err(std::io::Error::other("marker belongs to another plan"));
        }
        // The settings part may have been written since (it is recorded
        // just before the emulator starts): it is kept as it is on disk.
        self.marker.settings_waiting = on_disk.settings_waiting;
        self.marker.state = state;
        if emulator_pid.is_some() {
            self.marker.emulator_pid = emulator_pid;
        }
        update_marker(&self.root, &self.marker)
    }

    /// Removes this workspace after verifying it is still the EmuWiz-owned
    /// directory it claims to be. Never called while the emulator may be
    /// using it; the session enforces that.
    ///
    /// Returns where a player-data folder the game wrote to was kept
    /// (see `keep_player_data`); that folder is moved out first, never deleted.
    pub fn cleanup(&self) -> Result<Option<PathBuf>, CleanupError> {
        let marker = verify_owned(&self.approved_root, &self.root)?;
        if marker.plan_digest != self.marker.plan_digest {
            return Err(CleanupError::WrongLaunch);
        }
        if settings_wait(&marker) {
            return Err(CleanupError::Failed(SETTINGS_WAIT.into()));
        }
        remove_keeping_player_data(&self.approved_root, &self.root)
    }
}

/// Why a launch folder is kept while settings wait.
pub const SETTINGS_WAIT: &str =
    "settings changed during play are still waiting to be saved; the folder is kept until they are";

/// How a kept-folder note starts, so a surface can pick it out of the notes.
pub const KEPT_FOLDER_NOTE_START: &str = "This game stored files in a temporary folder.";

/// The one plain-language report of a kept folder.
#[must_use]
pub fn kept_folder_note(path: &Path) -> String {
    format!(
        "{KEPT_FOLDER_NOTE_START} EmuWiz kept them here: {}",
        path.display()
    )
}

/// What EmuWiz itself wrote into a player-data folder (relative to the
/// workspace root), so an unchanged copy does not count as the game's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PlacedFile {
    path: String,
    len: u64,
    sha256: String,
}

/// Reads the placed-files record. Missing means EmuWiz placed nothing; an
/// unreadable or odd record counts as nothing placed, so more is kept.
fn read_placed(root: &Path) -> Vec<PlacedFile> {
    let path = root.join(PLACED_MANIFEST_NAME);
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return Vec::new();
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > MAX_MARKER_BYTES
    {
        return Vec::new();
    }
    read_no_follow(&path, MAX_MARKER_BYTES)
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Reads a regular file without following a link at its last component.
fn read_no_follow(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

/// Whether `dir` (a real directory inside the workspace) holds anything the
/// game made or changed. Nothing is followed: a link counts as the game's
/// and is moved as a link. Empty sub-folders do not count.
fn holds_game_files(root: &Path, dir: &Path, placed: &[PlacedFile]) -> bool {
    let mut pending = vec![dir.to_path_buf()];
    let mut seen = 0usize;
    while let Some(current) = pending.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            // Unreadable: it may hold something, so keep it.
            return true;
        };
        for entry in entries {
            seen += 1;
            if seen > MAX_KEEP_SCAN_ENTRIES {
                return true;
            }
            let Ok(entry) = entry else {
                return true;
            };
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                return true;
            };
            if metadata.is_dir() && !metadata.file_type().is_symlink() {
                pending.push(path);
                continue;
            }
            if !metadata.is_file() {
                return true;
            }
            let relative = path
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let unchanged = placed.iter().any(|p| {
                p.path == relative
                    && p.len == metadata.len()
                    && read_no_follow(&path, p.len)
                        .is_some_and(|bytes| sha256_hex(&bytes) == p.sha256)
            });
            if !unchanged {
                return true;
            }
        }
    }
    false
}

/// Moves every player-data folder the game wrote to out of the workspace,
/// next to it under the approved root, as `kept-<workspace>-<folder>`. Such
/// a name is never a workspace name, so no later clean-up removes it. Both
/// paths are on one filesystem, so this is a rename (`RENAME_NOREPLACE`):
/// nothing is copied and no link is followed. An existing destination is
/// never replaced; then the clean-up fails and the workspace stays whole.
fn keep_player_data(approved: &Path, root: &Path) -> Result<Option<PathBuf>, CleanupError> {
    let placed = read_placed(root);
    let workspace = root
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(CleanupError::NotAWorkspaceName)?;
    let mut kept = None;
    for relative in PLAYER_DATA_DIRS {
        let dir = root.join(relative);
        // Every folder on the way must be a real directory inside the
        // workspace; a link is removed as a link by the clean-up.
        let mut real = true;
        let mut at = root.to_path_buf();
        for part in Path::new(relative).components() {
            at.push(part);
            if !is_real_dir(&at) {
                real = false;
                break;
            }
        }
        if !real || !holds_game_files(root, &dir, &placed) {
            continue;
        }
        let leaf = Path::new(relative)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("files");
        let destination = approved.join(format!("{KEPT_FOLDER_PREFIX}{workspace}-{leaf}"));
        rename_no_replace(&dir, &destination).map_err(|e| {
            CleanupError::Failed(format!(
                "{}: {e}; the game's files were left in the workspace",
                destination.display()
            ))
        })?;
        kept = Some(destination);
    }
    Ok(kept)
}

/// Under the EmuWiz data folder: where kept folders are copied to last.
pub const DURABLE_KEPT_DIR: &str = "kept-cheat-files";

/// The note for a folder that is still where the launch kept it. The
/// restart sentence is said only where it is true: a folder under EmuWiz's
/// data folder (the Flatpak launch root) is not emptied by a restart.
#[must_use]
pub fn temporary_kept_folder_note(path: &Path) -> String {
    kept_note_for(path, crate::app_dirs::data_dir().ok().as_deref())
}

/// [`temporary_kept_folder_note`] against a known data folder.
#[must_use]
pub fn kept_note_for(path: &Path, data_root: Option<&Path>) -> String {
    with_restart_warning(kept_folder_note(path), path, data_root)
}

fn with_restart_warning(note: String, path: &Path, data_root: Option<&Path>) -> String {
    if data_root.is_some_and(|data| path.starts_with(data)) {
        note
    } else {
        format!(
            "{note}. That folder is emptied when the computer restarts; copy them somewhere safe."
        )
    }
}

/// How the note about a folder left by an earlier launch starts.
pub const LEFTOVER_KEPT_NOTE_START: &str =
    "Files a game stored during an earlier Play with cheats were found.";

/// Whether a receipt note says where a kept folder is (this launch's or an
/// earlier one's), so a surface can pick it out of the notes.
#[must_use]
pub fn is_kept_folder_note(text: &str) -> bool {
    text.starts_with(KEPT_FOLDER_NOTE_START) || text.starts_with(LEFTOVER_KEPT_NOTE_START)
}

/// What the start of a launch found of earlier launches' kept folders.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct KeptRecovery {
    /// One plain sentence per folder, with its path.
    pub notes: Vec<String>,
    /// Why a copy failed, as logged.
    pub failures: Vec<String>,
}

/// Kept folders being copied (or judged) right now in this process; the
/// recovery leaves them alone. Taken together with the session clean-up
/// that creates a kept folder, so none is seen between its rename and its
/// registration.
static KEPT_IN_FLIGHT: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

fn in_flight() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    KEPT_IN_FLIGHT.lock().unwrap_or_else(|p| p.into_inner())
}

/// Removes `path` from [`KEPT_IN_FLIGHT`] when dropped.
struct InFlight(PathBuf);
impl Drop for InFlight {
    fn drop(&mut self) {
        in_flight().retain(|p| p != &self.0);
    }
}

const STAGING_PREFIX: &str = ".staging-";

/// `.staging-<name>-<pid>-<nanos>` → (`name`, `pid`).
fn parse_staging(file_name: &str) -> Option<(&str, u32)> {
    let rest = file_name.strip_prefix(STAGING_PREFIX)?;
    let (rest, nanos) = rest.rsplit_once('-')?;
    let (name, pid) = rest.rsplit_once('-')?;
    (!name.is_empty() && nanos.bytes().all(|b| b.is_ascii_digit()))
        .then_some(())
        .and(pid.parse::<u32>().ok())
        .map(|pid| (name, pid))
}

/// A copy by this process, or by another program still running under that
/// process number: never touched.
fn staging_may_be_active(pid: u32) -> bool {
    pid == std::process::id() || Path::new("/proc").join(pid.to_string()).exists()
}

/// For each RetroArch launch workspace under `root` whose EmuWiz has gone:
/// when no RetroArch using it is running (proven, never assumed), the
/// folders the game wrote to are kept as at a normal clean-up. Off the
/// window thread only.
///
/// While another check is reading the process list this one learns nothing,
/// so it asks again, for all folders together no longer than until
/// `ask_until`; what is still unknown then waits for the next start.
fn rescue_abandoned_retroarch_files(root: &Path, ask_until: std::time::Instant) {
    if approved_root_is_ours(root).is_err() {
        return;
    }
    for entry in fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .take(MAX_RECOVERY_ENTRIES)
    {
        let path = entry.path();
        let is_workspace = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(WORKSPACE_DIR_PREFIX));
        if !is_workspace {
            continue;
        }
        let Ok(marker) = verify_owned(root, &path) else {
            continue;
        };
        if marker.adapter_id != super::cheat_runtime_retroarch::RETROARCH_ADAPTER_ID
            || owner_is_alive(marker.owner_pid, marker.owner_start_ticks)
        {
            continue;
        }
        // The EmuWiz that made it started before its launch, counted from
        // the computer's start (never the clock); after a restart of the
        // computer that launch's RetroArch has gone anyway.
        let launched = marker
            .owner_start_ticks
            .and_then(crate::cheat_finder::running_guard::LaunchMoment::from_start_ticks);
        let check = crate::cheat_finder::running_guard::launch_retroarch_running_until(
            ask_until, &path, None, launched,
        );
        if check.state != crate::save_snapshots::tree_restore::safety::EmulatorQuiescence::Closed {
            continue;
        }
        // Ownership once more, right before the move.
        if verify_owned(root, &path).ok().as_ref() != Some(&marker) {
            continue;
        }
        if let Err(e) = keep_player_data(root, &path) {
            log::warn!(
                "Kept cheat-launch files: the game's files in {} could not be kept: {e:?}",
                path.display()
            );
        }
    }
}

/// Finds what earlier launches left: kept folders still in a launch root
/// (EmuWiz closed during their copy) and interrupted copies in
/// `<data_root>/kept-cheat-files`. Run off the window thread.
///
/// - A kept folder is copied as [`make_kept_folder_durable`] does (verified,
///   never replacing anything) and removed from the launch root only after
///   that; a failed copy leaves it, logs why, and says where it is.
/// - An interrupted copy (a dot-named staging folder) is never reported as
///   finished. When its kept folder is still there, the staging folder is
///   EmuWiz's own and incomplete: it is removed and the copy is made again.
///   Otherwise it is left exactly as it is and named.
/// - Folders a copy in this process (or a staging folder another running
///   process) is working on are left alone, and so is anything not owned
///   by this user.
pub fn recover_kept_folders(approved_roots: &[PathBuf], data_root: &Path) -> KeptRecovery {
    let mut out = KeptRecovery::default();
    let source_of = |name: &str| {
        approved_roots
            .iter()
            .map(|root| root.join(format!("{KEPT_FOLDER_PREFIX}{WORKSPACE_DIR_PREFIX}{name}")))
            .find(|path| is_real_dir(path))
    };
    // Interrupted copies first, so a redone copy starts clean. Only in
    // EmuWiz's own real folder, never through a link.
    let durable = data_root.join(DURABLE_KEPT_DIR);
    let mut busy_names = Vec::new();
    let durable_entries = if is_real_dir(&durable) {
        fs::read_dir(&durable).ok()
    } else {
        None
    };
    for entry in durable_entries
        .into_iter()
        .flatten()
        .flatten()
        .take(MAX_RECOVERY_ENTRIES)
    {
        let staging = entry.path();
        let Some((name, pid)) = entry
            .file_name()
            .to_str()
            .and_then(|n| parse_staging(n).map(|(name, pid)| (name.to_string(), pid)))
        else {
            continue;
        };
        if !is_real_dir(&staging) {
            continue;
        }
        if staging_may_be_active(pid) {
            busy_names.push(name);
            continue;
        }
        if source_of(&name).is_some() {
            if let Err(e) = fs::remove_dir_all(&staging) {
                let why = format!(
                    "an interrupted copy at {} could not be removed: {e}",
                    staging.display()
                );
                log::warn!("Kept cheat-launch files: {why}");
                out.failures.push(why);
                busy_names.push(name);
            }
        } else {
            // Said once: a small note beside it remembers that it was named,
            // so it is not reported again at every start.
            let named = durable.join(format!(".named{}", entry.file_name().to_string_lossy()));
            if fs::symlink_metadata(&named).is_err() {
                out.notes.push(format!(
                    "{LEFTOVER_KEPT_NOTE_START} Copying them to EmuWiz's data folder was \
                     interrupted, and the incomplete copy was left as it is here: {}",
                    staging.display()
                ));
                if let Err(e) = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&named)
                {
                    log::warn!(
                        "Kept cheat-launch files: {} not noted: {e}",
                        named.display()
                    );
                }
            }
        }
    }
    // RetroArch launches EmuWiz stopped waiting for (it closed, or never
    // learned that RetroArch had): once this launch's RetroArch is proven
    // closed, the game's files are moved out beside the workspace, so the
    // look below copies them like any kept folder. Nothing else in the
    // workspace is touched; its clean-up stays with the stale clean-up.
    let ask_until = crate::cheat_finder::running_guard::ask_until();
    for root in approved_roots {
        rescue_abandoned_retroarch_files(root, ask_until);
    }
    let mut claimed = Vec::new();
    {
        let mut busy = in_flight();
        for root in approved_roots {
            // Only a launch root that is this user's own real folder.
            if approved_root_is_ours(root).is_err() {
                continue;
            }
            for entry in fs::read_dir(root)
                .into_iter()
                .flatten()
                .flatten()
                .take(MAX_RECOVERY_ENTRIES)
            {
                let path = entry.path();
                let Some(name) = entry
                    .file_name()
                    .to_str()
                    .and_then(|n| n.strip_prefix(KEPT_FOLDER_PREFIX))
                    .and_then(|n| n.strip_prefix(WORKSPACE_DIR_PREFIX))
                    .filter(|n| !n.is_empty() && !n.starts_with('.'))
                    .map(str::to_string)
                else {
                    continue;
                };
                // Only this user's own real folders.
                let ours = fs::symlink_metadata(&path).is_ok_and(|m| {
                    m.is_dir() && !m.file_type().is_symlink() && m.uid() == effective_uid()
                });
                if !ours || busy.contains(&path) || busy_names.contains(&name) {
                    continue;
                }
                busy.push(path.clone());
                claimed.push(InFlight(path));
            }
        }
    }
    for claim in &claimed {
        let source = &claim.0;
        match make_kept_folder_durable(source, data_root) {
            Ok(copied) => out.notes.push(format!(
                "{LEFTOVER_KEPT_NOTE_START} EmuWiz kept them here: {}",
                copied.display()
            )),
            Err(e) => {
                let why = format!("{} could not be copied: {e}", source.display());
                log::warn!("Kept cheat-launch files: {why}");
                out.failures.push(why);
                out.notes.push(with_restart_warning(
                    format!(
                        "{LEFTOVER_KEPT_NOTE_START} EmuWiz kept them here: {}",
                        source.display()
                    ),
                    source,
                    Some(data_root),
                ));
            }
        }
    }
    out
}

/// Copies a folder kept in the temporary area to
/// `<data_root>/kept-cheat-files/<id>-system`, so it survives a restart. The
/// copy goes to a new private staging folder through the save library's
/// verified copy (files written whole and synced, links refused, read back
/// and compared with the original, which must not have changed meanwhile),
/// then the staging folder is renamed to its final name without replacing
/// anything. Only then is the temporary folder removed. On any failure the
/// temporary folder stays exactly as it was and the error is returned.
pub fn make_kept_folder_durable(temp_kept: &Path, data_root: &Path) -> Result<PathBuf, String> {
    let name = temp_kept
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix(KEPT_FOLDER_PREFIX))
        .and_then(|n| n.strip_prefix(WORKSPACE_DIR_PREFIX))
        .filter(|n| !n.is_empty() && !n.starts_with('.'))
        .ok_or_else(|| "not a kept folder".to_string())?;
    if !is_real_dir(temp_kept) {
        return Err("the kept folder is not a real folder".into());
    }
    let durable = data_root.join(DURABLE_KEPT_DIR);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&durable)
        .map_err(|e| e.to_string())?;
    // Never through a link: the copies go only into EmuWiz's own folder.
    if !is_real_dir(&durable) {
        return Err(format!("{} is not a real folder", durable.display()));
    }
    let destination = durable.join(name);
    if fs::symlink_metadata(&destination).is_ok() {
        // An earlier copy finished but EmuWiz stopped before removing the
        // temporary folder: the same content is already safe.
        if same_tree(temp_kept, &destination) {
            let _ = fs::remove_dir_all(temp_kept);
            return Ok(destination);
        }
        return Err(format!("{} already exists", destination.display()));
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let staging = durable.join(format!(".staging-{name}-{}-{nanos}", std::process::id()));
    crate::save_library::preserve::copy_verified(temp_kept, &staging)
        .map_err(|e| format!("{e:?}"))?;
    if let Err(e) = rename_no_replace(&staging, &destination) {
        // The staging copy is this call's own; the original is untouched.
        let _ = fs::remove_dir_all(&staging);
        return Err(e.to_string());
    }
    // The durable copy is complete and verified: the temporary one may go.
    let _ = fs::remove_dir_all(temp_kept);
    Ok(destination)
}

/// Whether `a` and `b` are real folders holding exactly the same files
/// (names, folders and bytes). Links, anything that is not a plain file or
/// folder, anything unreadable, or more than [`MAX_KEEP_SCAN_ENTRIES`]
/// entries: not the same.
fn same_tree(a: &Path, b: &Path) -> bool {
    use std::collections::BTreeMap;
    fn listing(root: &Path) -> Option<BTreeMap<PathBuf, Option<Vec<u8>>>> {
        let mut out = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir).ok()? {
                let path = entry.ok()?.path();
                if out.len() >= MAX_KEEP_SCAN_ENTRIES {
                    return None;
                }
                let metadata = fs::symlink_metadata(&path).ok()?;
                let relative = path.strip_prefix(root).ok()?.to_path_buf();
                if metadata.file_type().is_symlink() {
                    return None;
                } else if metadata.is_dir() {
                    out.insert(relative, None);
                    pending.push(path);
                } else if metadata.is_file() {
                    out.insert(relative, Some(read_no_follow(&path, metadata.len())?));
                } else {
                    return None;
                }
            }
        }
        Some(out)
    }
    is_real_dir(a) && is_real_dir(b) && listing(a).is_some_and(|left| listing(b) == Some(left))
}

/// Removes the workspace, the files that say whose it is last: whatever stops
/// this leaves a folder that is still known as EmuWiz's and can be removed
/// later. A file that arrives meanwhile is reported as `DirectoryNotEmpty`.
fn remove_workspace_files(root: &Path) -> std::io::Result<()> {
    let own = [PLACED_MANIFEST_NAME, WORKSPACE_MARKER_NAME];
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if own.iter().any(|name| entry.file_name() == *name) {
            continue;
        }
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    #[cfg(test)]
    BEFORE_OWN_FILES_GO.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(root);
        }
    });
    if fs::read_dir(root)?
        .flatten()
        .any(|entry| own.iter().all(|name| entry.file_name() != *name))
    {
        return Err(std::io::ErrorKind::DirectoryNotEmpty.into());
    }
    let marker = root.join(WORKSPACE_MARKER_NAME);
    let label = fs::read(&marker)?;
    match fs::remove_file(root.join(PLACED_MANIFEST_NAME)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    fs::remove_file(&marker)?;
    fs::remove_dir(root).inspect_err(|_| {
        // Something arrived in between: the folder keeps its label.
        let _ = private_file(&marker).and_then(|mut file| file.write_all(&label));
    })
}

#[cfg(test)]
type RemovalHook = Box<dyn FnMut(&Path)>;
#[cfg(test)]
thread_local! {
    /// Runs when only EmuWiz's own files are left in a workspace being removed.
    static BEFORE_OWN_FILES_GO: std::cell::RefCell<Option<RemovalHook>> =
        const { std::cell::RefCell::new(None) };
}

/// Every route that removes a workspace goes through here, after its own
/// ownership checks.
fn remove_keeping_player_data(
    approved: &Path,
    root: &Path,
) -> Result<Option<PathBuf>, CleanupError> {
    let mut kept = None;
    let mut tries = 0;
    let removed = loop {
        // Looked at again every time: a file that arrives while the folder is
        // being removed may be the game's.
        match keep_player_data(approved, root) {
            Ok(more) => kept = more.or(kept),
            Err(error) if kept.is_none() => return Err(error),
            Err(error) => break Err(std::io::Error::other(format!("{error:?}"))),
        }
        tries += 1;
        match remove_workspace_files(root) {
            Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty && tries < 6 => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            done => break done,
        }
    };
    match removed {
        Ok(()) => Ok(kept),
        Err(e) => Err(CleanupError::Failed(match &kept {
            Some(path) => format!("{e}. {}", kept_folder_note(path)),
            None => e.to_string(),
        })),
    }
}

/// A launch folder whose settings were saved (or needed no saving) after a
/// restart: the folder goes, the game's own files first moved aside as at
/// every removal. Never while settings still wait, and never while the
/// EmuWiz that made it still runs (it clears its own). Ownership is
/// verified again here.
pub(crate) fn remove_settled_workspace(approved: &Path, root: &Path) -> Result<(), CleanupError> {
    let marker = verify_owned(approved, root)?;
    if settings_wait(&marker) || owner_is_alive(marker.owner_pid, marker.owner_start_ticks) {
        return Err(CleanupError::WrongLaunch);
    }
    remove_keeping_player_data(approved, root).map(|_| ())
}

/// Receipt-driven rollback: removes only what was created, children first,
/// without recursion. Returns whether everything was removed.
fn rollback(created: &mut Vec<PathBuf>, root: &Path) -> bool {
    let mut clean = true;
    while let Some(path) = created.pop() {
        let result = match fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => fs::remove_dir(&path),
            Ok(_) => fs::remove_file(&path),
            Err(_) => Ok(()),
        };
        if result.is_err() {
            clean = false;
        }
    }
    let _ = root;
    clean
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------
// Executor and session
// ---------------------------------------------------------------------

/// The part of a spawned process the executor needs. The canonical launcher's
/// process type implements it; nothing here starts a process itself.
pub trait RuntimeProcess {
    fn pid(&self) -> u32;
    /// Non-blocking. `Some` once the process has exited.
    fn poll_exit(&mut self) -> Option<ExitSummary>;
}

/// One launch's live state: its receipt, workspace and process. Dropping it
/// never deletes anything; cleanup is explicit and happens after the emulator
/// exits, so a still-running emulator's files are never raced.
pub struct CheatRuntimeSession<P: RuntimeProcess> {
    receipt: CheatRuntimeReceipt,
    workspace: Option<CheatRuntimeWorkspace>,
    process: Option<P>,
    expectations: Vec<(LaunchStateExpectation, StateBaseline)>,
    finished: bool,
    /// Runs once after the emulator exited, while the workspace still
    /// exists, before cleanup; its words go into the receipt's notes.
    after_exit: Option<Box<dyn FnOnce() -> String + Send>>,
    /// Like `after_exit`, but run on its own worker (it may wait for a lock
    /// or sync files); the launch is finished once it has answered.
    after_exit_background: Option<Box<dyn FnOnce() -> String + Send>>,
    after_exit_answer: Option<std::sync::mpsc::Receiver<String>>,
    /// The comparisons of `run_checks(false)` were made (once, before any
    /// step that changes files).
    checks_done: bool,
    /// EmuWiz's data folder: a folder the game wrote to is copied there so
    /// it survives a restart. `None` keeps it in the temporary area only.
    durable_root: Option<PathBuf>,
    /// A folder kept in the temporary area while it is copied.
    kept_temp: Option<PathBuf>,
    /// The background copy's note, once it has finished.
    durable_copy: Option<std::sync::mpsc::Receiver<String>>,
    /// Earlier launches' kept folders, being looked for and copied.
    leftovers: Option<std::sync::mpsc::Receiver<KeptRecovery>>,
    /// Asked after the watched process ended: the post-exit step and the
    /// clean-up wait until no copy of the emulator is running.
    closed_check: Option<ClosedCheck>,
}

/// Whether every copy of the emulator has closed (see
/// [`CheatRuntimeSession::wait_until_emulator_closed`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmulatorClosedCheck {
    Closed,
    /// Still running: what the player is told while EmuWiz waits.
    Running(String),
    /// Cannot be told: what the player is told if it stays so.
    Unknown(String),
}

/// How often a running emulator is asked about again.
const CLOSED_RECHECK: std::time::Duration = std::time::Duration::from_secs(2);
/// Unknown answers in a row after which the player is told (once) that
/// EmuWiz cannot tell yet, and it asks again less often. It never stops
/// asking and never runs the post-exit step blind.
const MAX_UNKNOWN_CLOSED_CHECKS: u32 = 3;
/// How often it asks again once it could not be told a few times.
const CLOSED_SLOW_RECHECK: std::time::Duration = std::time::Duration::from_secs(30);

type ClosedCheckFn = std::sync::Arc<dyn Fn() -> EmulatorClosedCheck + Send + Sync>;

struct ClosedCheck {
    check: ClosedCheckFn,
    answer: Option<std::sync::mpsc::Receiver<EmulatorClosedCheck>>,
    next: Option<std::time::Instant>,
    every: std::time::Duration,
    unknown: u32,
    waiting_said: bool,
    unknown_said: bool,
    closed: bool,
}

impl<P: RuntimeProcess> CheatRuntimeSession<P> {
    /// Where a folder the game wrote to is copied so it survives a restart
    /// (EmuWiz's data folder). Takes effect for clean-up that has not
    /// happened yet; the copy runs on its own thread, never in `poll`.
    pub fn keep_durably_in(&mut self, data_root: PathBuf) {
        self.durable_root = Some(data_root);
    }

    /// Picks up the background copy's note once it is ready. Non-blocking.
    fn collect_durable_copy(&mut self) {
        let Some(receiver) = self.durable_copy.as_ref() else {
            return;
        };
        let note = match receiver.try_recv() {
            Ok(note) => note,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self
                .kept_temp
                .as_deref()
                .map(temporary_kept_folder_note)
                .unwrap_or_default(),
        };
        self.durable_copy = None;
        self.push_kept_note(note);
    }

    /// Said once, even when the notes are full, and whole: it names the
    /// kept folder and, where true, that a restart empties it (bounded by
    /// the words plus the system's own path limit).
    fn push_kept_note(&mut self, note: String) {
        if !note.is_empty() {
            self.receipt.notes.push(
                note.chars()
                    .take(MAX_FOLDER_NOTE_WORDS + MAX_NOTE_PATH_CHARS)
                    .collect(),
            );
        }
    }

    /// Reports a folder kept in the temporary area: copies it to the data
    /// folder on a background thread when one is set, else says at once
    /// that a restart may empty it.
    ///
    /// The caller holds [`KEPT_IN_FLIGHT`] (see `finalise`): the folder is
    /// registered there until its copy has finished.
    fn keep_folder(&mut self, temp_kept: PathBuf, busy: &mut Vec<PathBuf>) {
        self.kept_temp = Some(temp_kept.clone());
        let Some(data_root) = self.durable_root.clone() else {
            self.push_kept_note(temporary_kept_folder_note(&temp_kept));
            return;
        };
        busy.push(temp_kept.clone());
        let (sender, receiver) = std::sync::mpsc::channel();
        let source = temp_kept.clone();
        let fallback_root = data_root.clone();
        let started = std::thread::Builder::new()
            .name("emuwiz-kept-cheat-files".into())
            .spawn(move || {
                let note = match make_kept_folder_durable(&source, &data_root) {
                    Ok(durable) => kept_folder_note(&durable),
                    Err(e) => {
                        log::warn!(
                            "Kept cheat-launch files: {} could not be copied: {e}",
                            source.display()
                        );
                        kept_note_for(&source, Some(&data_root))
                    }
                };
                // Registered by the caller; taken off once the copy is done.
                in_flight().retain(|p| p != &source);
                let _ = sender.send(note);
            });
        match started {
            Ok(_) => self.durable_copy = Some(receiver),
            Err(e) => {
                // The lock is held by our caller: the entry is removed here.
                busy.retain(|p| p != &temp_kept);
                log::warn!("Kept cheat-launch files: the copy could not be started: {e}");
                self.push_kept_note(kept_note_for(&temp_kept, Some(&fallback_root)));
            }
        }
    }

    /// Looks, on its own thread, for folders earlier launches kept and
    /// copies them to the data folder set with [`Self::keep_durably_in`]
    /// (see [`recover_kept_folders`]). What it finds is said once in the
    /// receipt's notes. Does nothing without a data folder.
    pub fn recover_earlier_kept_folders(&mut self, approved_roots: Vec<PathBuf>) {
        let Some(data_root) = self.durable_root.clone() else {
            return;
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        let started = std::thread::Builder::new()
            .name("emuwiz-kept-cheat-recovery".into())
            .spawn(move || {
                let _ = sender.send(recover_kept_folders(&approved_roots, &data_root));
            });
        match started {
            Ok(_) => self.leftovers = Some(receiver),
            Err(e) => log::warn!(
                "Kept cheat-launch files: the look for earlier ones could not start: {e}"
            ),
        }
    }

    fn collect_leftovers(&mut self) {
        let Some(receiver) = self.leftovers.as_ref() else {
            return;
        };
        let found = match receiver.try_recv() {
            Ok(found) => found,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => KeptRecovery::default(),
        };
        self.leftovers = None;
        for note in found.notes {
            self.push_kept_note(note);
        }
    }

    /// After the watched process ends, the post-exit step and the clean-up
    /// wait until `check` says the emulator has closed: a launcher (an
    /// AppImage's runtime) can end while the emulator it started still runs
    /// and still uses the launch's files. `check` runs on its own thread,
    /// never in `poll`. While it is running the player is told once what
    /// EmuWiz is waiting for; if it cannot be told after a few tries, the
    /// player is told once, the check goes on less often and is never given
    /// up: the post-exit step and the clean-up wait for a proven close (see
    /// [`Self::closing_unproven`]). If EmuWiz closes first, the workspace
    /// stays for the look at the next start.
    pub fn wait_until_emulator_closed(
        &mut self,
        check: impl Fn() -> EmulatorClosedCheck + Send + Sync + 'static,
    ) {
        self.closed_check = Some(ClosedCheck {
            check: std::sync::Arc::new(check),
            answer: None,
            next: None,
            every: CLOSED_RECHECK,
            unknown: 0,
            waiting_said: false,
            unknown_said: false,
            closed: false,
        });
    }

    /// Non-blocking. True once the emulator is known closed (or there is no
    /// check).
    fn emulator_closed(&mut self) -> bool {
        let Some(gate) = self.closed_check.as_mut() else {
            return true;
        };
        if gate.closed {
            return true;
        }
        if let Some(receiver) = gate.answer.as_ref() {
            let answer = match receiver.try_recv() {
                Ok(answer) => answer,
                Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => EmulatorClosedCheck::Unknown(
                    "the check whether the emulator had closed stopped without an answer".into(),
                ),
            };
            gate.answer = None;
            gate.next = Some(std::time::Instant::now() + gate.every);
            match answer {
                EmulatorClosedCheck::Closed => {
                    gate.closed = true;
                    return true;
                }
                EmulatorClosedCheck::Running(words) => {
                    gate.unknown = 0;
                    self.receipt.cleanup = CleanupOutcome::DeferredEmulatorRunning;
                    if !gate.waiting_said {
                        gate.waiting_said = true;
                        self.receipt.note(words);
                    }
                    return false;
                }
                EmulatorClosedCheck::Unknown(words) => {
                    gate.unknown += 1;
                    if gate.unknown >= MAX_UNKNOWN_CLOSED_CHECKS && !gate.unknown_said {
                        // Said once; then asked again less often, never
                        // given up: the post-exit step and the keeping of
                        // the game's files wait for a proven close. If
                        // EmuWiz closes first, the workspace stays for the
                        // look at the next start.
                        log::warn!("Cheat launch: {words}");
                        if gate.every == CLOSED_RECHECK {
                            gate.every = CLOSED_SLOW_RECHECK;
                        }
                        gate.next = Some(std::time::Instant::now() + gate.every);
                        self.receipt.cleanup = CleanupOutcome::DeferredEmulatorRunning;
                        // Counted as said only once it is in the notes.
                        gate.unknown_said = match self.workspace.as_ref().map(|w| w.root.clone()) {
                            Some(folder) => self.receipt.note_with_folder(&words, &folder),
                            None => {
                                let room = self.receipt.notes.len() < MAX_RECEIPT_ERRORS;
                                self.receipt.note(words);
                                room
                            }
                        };
                    }
                    return false;
                }
            }
        }
        if gate
            .next
            .is_some_and(|next| std::time::Instant::now() < next)
        {
            return false;
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let check = gate.check.clone();
        let started = std::thread::Builder::new()
            .name("emuwiz-emulator-closed".into())
            .spawn(move || {
                let _ = sender.send(check());
            });
        match started {
            Ok(_) => gate.answer = Some(receiver),
            Err(_) => {
                gate.unknown += 1;
                gate.next = Some(std::time::Instant::now() + gate.every);
            }
        }
        false
    }
    /// Sets the one step run after the emulator exits and before the
    /// workspace is removed (RetroArch: settings changed during play).
    pub fn after_exit(&mut self, step: impl FnOnce() -> String + Send + 'static) {
        self.after_exit = Some(Box::new(step));
    }

    /// Like [`Self::after_exit`], on a worker: the window thread never waits
    /// for it (it may take a lock and sync files, and the process scan
    /// refuses to run on the window thread). The comparisons of the launch
    /// are made first, before the step changes anything; the clean-up waits
    /// for its answer.
    pub fn after_exit_in_background(&mut self, step: impl FnOnce() -> String + Send + 'static) {
        self.after_exit_background = Some(Box::new(step));
    }

    #[must_use]
    pub fn receipt(&self) -> &CheatRuntimeReceipt {
        &self.receipt
    }

    #[must_use]
    pub fn process(&self) -> Option<&P> {
        self.process.as_ref()
    }

    pub fn process_mut(&mut self) -> Option<&mut P> {
        self.process.as_mut()
    }

    /// Adds a plain-language note to the receipt.
    pub fn note(&mut self, text: impl AsRef<str>) {
        self.receipt.note(text);
    }

    /// True once the emulator's own process has ended, the player was told
    /// that EmuWiz cannot tell whether the emulator has closed, and that is
    /// still not proven: the launch keeps waiting in the background (no
    /// other game is held up by it; another launch of the same emulator is).
    #[must_use]
    pub fn closing_unproven(&self) -> bool {
        self.closed_check
            .as_ref()
            .is_some_and(|gate| gate.unknown_said && !gate.closed)
    }

    /// Tests: a copy of a kept folder still going until the returned sender
    /// sends its note (or is dropped).
    #[cfg(any(test, feature = "test-support"))]
    pub fn hold_durable_copy_for_test(&mut self) -> std::sync::mpsc::Sender<String> {
        let (sender, receiver) = std::sync::mpsc::channel();
        self.durable_copy = Some(receiver);
        sender
    }

    /// Tests: ask whether the emulator has closed again at once, every time.
    #[cfg(any(test, feature = "test-support"))]
    pub fn recheck_closed_at_once_for_test(&mut self) {
        if let Some(gate) = self.closed_check.as_mut() {
            gate.every = std::time::Duration::ZERO;
            gate.next = None;
        }
    }

    /// True once there is nothing left to do for this launch, including the
    /// background copy of a kept folder.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.finished && self.durable_copy.is_none() && self.leftovers.is_none()
    }

    /// Non-blocking; safe to call every frame. When the emulator has exited it
    /// runs the post-exit checks and cleanup exactly once.
    pub fn poll(&mut self) -> &CheatRuntimeReceipt {
        self.collect_durable_copy();
        self.collect_leftovers();
        if !self.finished
            && let Some(process) = self.process.as_mut()
            && let Some(exit) = process.poll_exit()
        {
            if let Some(summary) = self.receipt.process.as_mut()
                && summary.exit.is_none()
            {
                summary.exit = Some(exit);
            }
            if self.emulator_closed() {
                self.finalise_or_leave();
            }
        }
        &self.receipt
    }

    /// Cleans up now if (and only if) the emulator is not running. While it is
    /// running the files are left in place.
    pub fn cleanup_now(&mut self) -> CleanupOutcome {
        self.collect_durable_copy();
        self.collect_leftovers();
        if self.finished {
            return self.receipt.cleanup.clone();
        }
        if let Some(process) = self.process.as_mut() {
            if process.poll_exit().is_none() || !self.emulator_closed() {
                self.receipt.cleanup = CleanupOutcome::DeferredEmulatorRunning;
                return self.receipt.cleanup.clone();
            }
        }
        self.finalise_or_leave();
        self.receipt.cleanup.clone()
    }

    /// [`Self::finalise`], called only once the emulator is known closed.
    /// Dropping the session (EmuWiz closing while it waits) never deletes
    /// anything: the workspace stays for the look at the next start.
    fn finalise_or_leave(&mut self) {
        if !self.checks_done {
            // Before any step that changes the files.
            self.run_checks(false);
            self.checks_done = true;
        }
        if let Some(step) = self.after_exit_background.take() {
            let (sender, receiver) = std::sync::mpsc::channel();
            let started = std::thread::Builder::new()
                .name("emuwiz-after-exit".into())
                .spawn(move || {
                    let _ = sender.send(step());
                });
            match started {
                Ok(_) => self.after_exit_answer = Some(receiver),
                Err(error) => self
                    .receipt
                    .note(format!("The last step could not be started: {error}")),
            }
        }
        if let Some(receiver) = &self.after_exit_answer {
            match receiver.try_recv() {
                Ok(said) => {
                    if !said.is_empty() {
                        self.receipt.note(said);
                    }
                    self.after_exit_answer = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    // Still working: the files stay until it has answered.
                    self.receipt.cleanup = CleanupOutcome::DeferredEmulatorRunning;
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.receipt
                        .note("The last step ended without an answer; the files are kept.");
                    self.receipt.cleanup = CleanupOutcome::DeferredEmulatorRunning;
                    self.after_exit_answer = None;
                    return;
                }
            }
        }
        self.finalise();
    }

    fn finalise(&mut self) {
        // Comparisons that must hold while the files still exist.
        if !self.checks_done {
            self.run_checks(false);
            self.checks_done = true;
        }
        if let Some(step) = self.after_exit.take() {
            let said = step();
            if !said.is_empty() {
                self.receipt.note(said);
            }
        }
        match self.workspace.take() {
            None => {
                if self.receipt.cleanup == CleanupOutcome::NotAttempted {
                    self.receipt.cleanup = CleanupOutcome::NotNeeded;
                }
            }
            Some(mut workspace) => {
                let _ = workspace.set_state(MarkerState::CleanupStarted, None);
                // Held from the move of a kept folder to its registration,
                // so the look for earlier launches' folders never takes it.
                let mut busy = in_flight();
                match workspace.cleanup() {
                    Ok(kept) => {
                        if let Some(path) = kept {
                            self.keep_folder(path, &mut busy);
                        }
                        drop(busy);
                        self.receipt.cleanup = CleanupOutcome::Completed;
                        self.receipt.reach(CheatRuntimeStage::CleanedUp);
                    }
                    Err(error) => {
                        drop(busy);
                        // Keep the workspace so a later explicit cleanup can retry.
                        self.receipt.cleanup = CleanupOutcome::Failed {
                            detail: format!("{error:?}"),
                        };
                        self.receipt.error(format!("cleanup failed: {error:?}"));
                        self.workspace = Some(workspace);
                    }
                }
            }
        }
        // Scratch material must be gone.
        self.run_checks(true);
        self.finished = true;
    }

    fn run_checks(&mut self, after_cleanup: bool) {
        for (expectation, baseline) in &self.expectations {
            let must_not_exist = expectation.expectation == StateExpectation::MustNotExistAfter;
            if must_not_exist != after_cleanup {
                continue;
            }
            let outcome = match verify_expectation(expectation, baseline) {
                StateOutcome::Unchanged => StateCheckOutcome::Unchanged,
                StateOutcome::Changed { .. } => StateCheckOutcome::ChangedAsExpected,
                StateOutcome::Violation { severity, detail } => {
                    if self.receipt.errors.len() < MAX_RECEIPT_ERRORS {
                        self.receipt.errors.push(
                            format!("{}: {detail}", file_label(&expectation.path))
                                .chars()
                                .take(MAX_ERROR_CHARS)
                                .collect(),
                        );
                    }
                    StateCheckOutcome::Violation { severity }
                }
            };
            self.receipt.state_checks.push(StateCheckRecord {
                label: file_label(&expectation.path),
                class: expectation.class,
                outcome,
            });
        }
    }
}

/// Runs one launch end to end: validate, baseline, materialise, hand the
/// prepared arguments to the canonical launcher, and keep the receipt.
///
/// `with_arguments` adds the plan's extra arguments to the canonical
/// launcher's already-built command, and `spawn` is that launcher's own spawn.
/// Nothing is started if materialisation fails.
pub fn execute_cheat_runtime<C, P: RuntimeProcess>(
    plan: &CheatRuntimePlan,
    binding: &LiveLaunchBinding,
    roots: &CheatRuntimeRoots,
    command: C,
    with_arguments: impl FnOnce(C, &[OsString]) -> C,
    spawn: impl FnOnce(C) -> Result<P, String>,
) -> CheatRuntimeSession<P> {
    let mut receipt = CheatRuntimeReceipt::new(plan);
    let mut session = CheatRuntimeSession {
        receipt: receipt.clone(),
        workspace: None,
        process: None,
        expectations: Vec::new(),
        finished: false,
        after_exit: None,
        after_exit_background: None,
        after_exit_answer: None,
        checks_done: false,
        durable_root: None,
        kept_temp: None,
        durable_copy: None,
        leftovers: None,
        closed_check: None,
    };

    // Fingerprint what must not change before anything is created.
    let expectations: Vec<(LaunchStateExpectation, StateBaseline)> = plan
        .expectations
        .iter()
        .map(|e| (e.clone(), capture_baseline(e)))
        .collect();

    let (mut workspace, created) = match CheatRuntimeWorkspace::materialise(plan, binding, roots) {
        Ok(ok) => ok,
        Err(MaterialiseError::Refused(reason)) => {
            receipt.error(format!("refused: {reason}"));
            receipt.materialisation = MaterialisationOutcome::Refused { reason };
            receipt.handoff = HandoffOutcome::NotReached;
            receipt.cleanup = CleanupOutcome::NotNeeded;
            session.receipt = receipt;
            session.finished = true;
            return session;
        }
        Err(MaterialiseError::Failed {
            detail,
            rolled_back,
        }) => {
            receipt.error(format!("materialisation failed: {detail}"));
            receipt.materialisation = MaterialisationOutcome::Failed {
                detail: detail.chars().take(MAX_ERROR_CHARS).collect(),
                rolled_back,
            };
            receipt.handoff = HandoffOutcome::NotReached;
            receipt.cleanup = if rolled_back {
                CleanupOutcome::NotNeeded
            } else {
                CleanupOutcome::Failed {
                    detail: "rollback incomplete; remaining files are EmuWiz-owned scratch".into(),
                }
            };
            session.receipt = receipt;
            session.finished = true;
            return session;
        }
    };
    receipt.workspace_root = Some(workspace.root().to_path_buf());
    receipt.materialisation = MaterialisationOutcome::Materialised { created };
    receipt.reach(CheatRuntimeStage::Materialised);

    // Recovery information must be truthful before anything can crash. If it
    // cannot be written, the emulator is not started: a crash afterwards
    // would leave a workspace that looks as if no emulator was ever launched.
    if let Err(error) = workspace.set_state(MarkerState::LaunchAttempted, None) {
        receipt.error(format!(
            "could not record the launch, so the emulator was not started: {error}"
        ));
        receipt.handoff = HandoffOutcome::NotReached;
        session.workspace = Some(workspace);
        session.expectations = expectations;
        session.receipt = receipt;
        session.finalise();
        return session;
    }
    receipt.handoff = HandoffOutcome::NotAttempted;

    let command = with_arguments(command, plan.extra_arguments());
    // Materialisation can take time. Recheck every source after preparing
    // arguments, at the last shared boundary before the canonical spawn.
    if let Err(reason) = plan.verify_sources() {
        receipt.error(format!("Launch evidence changed before handoff: {reason}"));
        receipt.handoff = HandoffOutcome::NotReached;
        session.workspace = Some(workspace);
        session.expectations = expectations;
        session.receipt = receipt;
        session.finalise();
        return session;
    }
    match spawn(command) {
        Ok(process) => {
            let pid = process.pid();
            let _ = workspace.set_state(MarkerState::EmulatorStarted, Some(pid));
            receipt.handoff = HandoffOutcome::PassedToEmulator;
            receipt.reach(CheatRuntimeStage::PassedToEmulator);
            receipt.process = Some(ProcessSummary { pid, exit: None });
            receipt.reach(CheatRuntimeStage::ProcessStarted);
            // The in-game effect is not known and nothing here can find out.
            receipt.runtime_effect = RuntimeEffect::Unknown;
            receipt.reach(CheatRuntimeStage::RuntimeEffectUnknown);
            session.process = Some(process);
            session.workspace = Some(workspace);
            session.expectations = expectations;
            session.receipt = receipt;
        }
        Err(detail) => {
            let _ = workspace.set_state(MarkerState::SpawnFailed, None);
            receipt.handoff = HandoffOutcome::SpawnFailed {
                detail: detail.chars().take(MAX_ERROR_CHARS).collect(),
            };
            receipt.error(format!("spawn failed: {detail}"));
            session.workspace = Some(workspace);
            session.expectations = expectations;
            session.receipt = receipt;
            // Nothing ran, so there is nothing to wait for: clean up now.
            session.finalise();
        }
    }
    session
}

// ---------------------------------------------------------------------
// Stale workspaces (read-only detection + explicit cleanup)
// ---------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceDisposition {
    /// EmuWiz-owned, its owner and emulator are gone: safe to clean up.
    OwnedStale,
    /// EmuWiz-owned and its owner or emulator is still running.
    OwnedActive,
    /// EmuWiz-owned and its owner is gone, but it stopped after trying to
    /// start the emulator and never recorded the emulator's process, so the
    /// emulator may still be running. Never swept (until the computer has
    /// been restarted since the workspace was made).
    OwnedAmbiguous,
    /// EmuWiz-owned but too new to judge.
    OwnedYoung,
    /// Not provably ours (no marker, bad marker, wrong name). Never touched.
    Foreign,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceScanEntry {
    pub path: PathBuf,
    pub disposition: WorkspaceDisposition,
    pub marker: Option<WorkspaceMarker>,
    pub detail: String,
}

/// Read-only. Lists what is under the approved root and says what each entry
/// is. Creates, changes and deletes nothing.
#[must_use]
pub fn scan_cheat_runtime_workspaces(
    roots: &CheatRuntimeRoots,
    now_unix_seconds: u64,
    grace_seconds: u64,
) -> Vec<WorkspaceScanEntry> {
    scan_with_boot(roots, now_unix_seconds, grace_seconds, boot_time_unix())
}

/// Whether process liveness can be judged at all. With no readable process
/// list every process would look gone, which must never make anything stale.
fn process_list_readable() -> bool {
    fs::read_to_string("/proc/self/stat").is_ok()
}

/// A restart counts only if it clearly happened after the workspace was made;
/// clock corrections can move the computed boot time by a little.
const REBOOT_MARGIN_SECS: u64 = 60;

/// When this computer last started, from `/proc/stat`. `None` when unknown.
fn boot_time_unix() -> Option<u64> {
    fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()
}

/// The approved root must be a real directory of ours: a link or someone
/// else's directory is never listed from or removed under.
fn approved_root_is_ours(approved: &Path) -> Result<(), CleanupError> {
    if !normal_absolute(approved) {
        return Err(CleanupError::OutsideApprovedRoot);
    }
    let metadata = fs::symlink_metadata(approved).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CleanupError::RootMissing
        } else {
            CleanupError::Failed(e.to_string())
        }
    })?;
    if metadata.file_type().is_symlink() {
        return Err(CleanupError::RootIsSymlink);
    }
    if !metadata.is_dir() {
        return Err(CleanupError::NotADirectory);
    }
    if metadata.uid() != effective_uid() {
        return Err(CleanupError::NotOwnedByCurrentUser);
    }
    if metadata.mode() & 0o002 != 0 {
        return Err(CleanupError::UnsafePermissions);
    }
    Ok(())
}

fn scan_with_boot(
    roots: &CheatRuntimeRoots,
    now_unix_seconds: u64,
    grace_seconds: u64,
    boot_unix: Option<u64>,
) -> Vec<WorkspaceScanEntry> {
    scan_with_env(
        roots,
        now_unix_seconds,
        grace_seconds,
        boot_unix,
        process_list_readable(),
    )
}

fn scan_with_env(
    roots: &CheatRuntimeRoots,
    now_unix_seconds: u64,
    grace_seconds: u64,
    boot_unix: Option<u64>,
    processes_visible: bool,
) -> Vec<WorkspaceScanEntry> {
    let approved = &roots.approved_root;
    if approved_root_is_ours(approved).is_err() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(approved) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        // Only directories that look like cheat workspaces are considered at
        // all; BIOS projections and anything else stay invisible to this scan.
        if !name.starts_with(WORKSPACE_DIR_PREFIX) {
            continue;
        }
        let foreign = |detail: &str| WorkspaceScanEntry {
            path: path.clone(),
            disposition: WorkspaceDisposition::Foreign,
            marker: None,
            detail: detail.into(),
        };
        let marker = match verify_owned(approved, &path) {
            Ok(marker) => marker,
            Err(error) => {
                out.push(foreign(&format!("not provably EmuWiz-owned: {error:?}")));
                continue;
            }
        };
        let age = now_unix_seconds.saturating_sub(marker.created_unix);
        let (disposition, detail) = if settings_wait(&marker) {
            (WorkspaceDisposition::OwnedAmbiguous, SETTINGS_WAIT)
        } else if !processes_visible
            && !boot_unix.is_some_and(|boot| boot > marker.created_unix + REBOOT_MARGIN_SECS)
        {
            (
                WorkspaceDisposition::OwnedAmbiguous,
                "the list of running programs cannot be read, so it is not safe to say the emulator has stopped",
            )
        } else if owner_is_alive(marker.owner_pid, marker.owner_start_ticks) {
            (
                WorkspaceDisposition::OwnedActive,
                "owning EmuWiz process is running",
            )
        } else if marker.emulator_pid.is_some_and(|pid| proc_alive(pid)) {
            (
                WorkspaceDisposition::OwnedActive,
                "the emulator is still running",
            )
        } else if emulator_unaccounted(&marker)
            && !boot_unix.is_some_and(|boot| boot > marker.created_unix + REBOOT_MARGIN_SECS)
        {
            (
                WorkspaceDisposition::OwnedAmbiguous,
                "EmuWiz stopped right after starting the emulator without recording it, so it may still be running",
            )
        } else if pcsx2_sandbox_may_be_active(&marker, &path, boot_unix) {
            (
                WorkspaceDisposition::OwnedAmbiguous,
                "the PCSX2 sandbox is still present or its lifetime is unknown; temporary files are retained",
            )
        } else if age < grace_seconds {
            (
                WorkspaceDisposition::OwnedYoung,
                "created too recently to judge",
            )
        } else {
            (
                WorkspaceDisposition::OwnedStale,
                "owner and emulator are gone",
            )
        };
        out.push(WorkspaceScanEntry {
            path,
            disposition,
            marker: Some(marker),
            detail: detail.into(),
        });
    }
    out
}

fn pcsx2_sandbox_may_be_active(
    marker: &WorkspaceMarker,
    path: &Path,
    boot_unix: Option<u64>,
) -> bool {
    #[cfg(target_os = "linux")]
    if marker.adapter_id == "pcsx2"
        && matches!(
            marker.state,
            MarkerState::LaunchAttempted | MarkerState::EmulatorStarted
        )
        && !boot_unix.is_some_and(|boot| boot > marker.created_unix + REBOOT_MARGIN_SECS)
    {
        return super::cheat_runtime_pcsx2::workspace_may_be_active(path);
    }
    let _ = (marker, path, boot_unix);
    false
}

/// Whether the emulator may have been started without its process being
/// recorded: the launch was attempted (or marked started) with no pid.
fn emulator_unaccounted(marker: &WorkspaceMarker) -> bool {
    marker.emulator_pid.is_none()
        && matches!(
            marker.state,
            MarkerState::LaunchAttempted | MarkerState::EmulatorStarted
        )
}

/// Explicitly removes one stale workspace. Re-verifies ownership and
/// staleness itself; an entry from an old scan is not trusted. Returns where
/// a folder the game wrote to was kept in the temporary area (say it with
/// [`temporary_kept_folder_note`], or copy it with [`make_kept_folder_durable`]).
pub fn cleanup_stale_workspace(
    roots: &CheatRuntimeRoots,
    path: &Path,
    now_unix_seconds: u64,
    grace_seconds: u64,
) -> Result<Option<PathBuf>, CleanupError> {
    cleanup_with_boot(
        roots,
        path,
        now_unix_seconds,
        grace_seconds,
        boot_time_unix(),
    )
}

fn cleanup_with_boot(
    roots: &CheatRuntimeRoots,
    path: &Path,
    now_unix_seconds: u64,
    grace_seconds: u64,
    boot_unix: Option<u64>,
) -> Result<Option<PathBuf>, CleanupError> {
    cleanup_with_env(
        roots,
        path,
        now_unix_seconds,
        grace_seconds,
        boot_unix,
        process_list_readable(),
    )
}

fn cleanup_with_env(
    roots: &CheatRuntimeRoots,
    path: &Path,
    now_unix_seconds: u64,
    grace_seconds: u64,
    boot_unix: Option<u64>,
    processes_visible: bool,
) -> Result<Option<PathBuf>, CleanupError> {
    approved_root_is_ours(&roots.approved_root)?;
    let marker = verify_owned(&roots.approved_root, path)?;
    let entry = scan_with_env(
        roots,
        now_unix_seconds,
        grace_seconds,
        boot_unix,
        processes_visible,
    )
    .into_iter()
    .find(|e| e.path == path && e.marker.as_ref() == Some(&marker));
    match entry.map(|e| e.disposition) {
        Some(WorkspaceDisposition::OwnedStale) => {
            // Ownership once more, immediately before removal: the directory
            // and its marker must still be exactly what was judged stale.
            if verify_owned(&roots.approved_root, path)? != marker {
                return Err(CleanupError::WrongLaunch);
            }
            if settings_wait(&marker) {
                return Err(CleanupError::Failed(SETTINGS_WAIT.into()));
            }
            remove_keeping_player_data(&roots.approved_root, path)
        }
        _ => Err(CleanupError::Failed(
            "workspace is not provably stale; left in place".into(),
        )),
    }
}

#[cfg(test)]
mod tests;

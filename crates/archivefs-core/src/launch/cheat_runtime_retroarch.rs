//! RetroArch adapter for the per-launch cheat runtime (Phase 1 proof target).
//!
//! This module adds no launcher. It converts the existing planner's output
//! ([`CheatLaunchPlan`]) into the generic [`CheatRuntimePlan`], and composes the
//! canonical pieces in order:
//!
//! ```text
//! preflight_retroarch_launch        (canonical: fresh identity/content/core checks)
//! -> plan_cheat_launch              (existing planner)
//! -> execute_cheat_runtime          (validate, materialise, hand over, receipt)
//!      -> spawn_retroarch           (canonical spawn, with the extra arguments)
//! ```
//!
//! # The mechanism, and what it is not evidence of
//!
//! The planner already chose the mechanism: a generated, disposable base config
//! passed as `--config <scratch>/retroarch/profile/retroarch.cfg`, with
//! `config_save_on_exit = "false"`, save and state directories pinned to the
//! user's real ones, and a launch-owned cheat database containing only the
//! selected entries. The user's real `retroarch.cfg` is never written.
//!
//! `--config` replaces the base configuration rather than layering on it, so
//! the scratch file is *seeded* with the user's real settings (read-only,
//! bounded, minus the keys this launch owns) so controls, video and paths
//! still apply. If the real config cannot be read the launch proceeds with
//! RetroArch defaults and the receipt says so.
//!
//! The only empirical evidence for this approach is
//! `docs/research/RETROARCH_APPENDCONFIG_PERSISTENCE_TEST.md` (one core, no
//! content, RetroArch 1.22.2 Flatpak). It is not a universal guarantee, and no
//! test here shows a cheat taking effect in a game. A successful launch means
//! "RetroArch was launched with the prepared cheat configuration", nothing more.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::cheat_launch_plan::{
    CheatCandidate, CheatLaunchBlockReason, CheatLaunchPlan, CheatLaunchPlanStatus,
    CheatLaunchRequest, CheatLaunchSelection, CheatLaunchTarget, RETROARCH_MANDATORY_KEYS,
    RetroArchLaunchFacts, RetroArchOverrideFinding, RetroArchProfileIsolation, plan_cheat_launch,
};
use super::cheat_runtime::{
    CheatRuntimePlan, CheatRuntimePlanParts, CheatRuntimeReceipt, CheatRuntimeRoots,
    CheatRuntimeSession, EmulatorClosedCheck, ExitSummary, HandoffOutcome, LiveLaunchBinding,
    ReceiptCheat, RuntimeFile, RuntimeFileKind, RuntimeProcess, RuntimeRefusal, SourceBinding,
    execute_cheat_runtime, workspace_name,
};
use super::execution::{
    LaunchPreflightError, LaunchSpawnError, LaunchedRetroArchProcess, RetroArchLaunchRequest,
    add_picture_style, preflight_retroarch_cheat_launch, remembered_picture_style, spawn_retroarch,
    spawn_with_style,
};
use super::resource_grants::{LaunchProjectionMethod, LaunchResourceRole};
use super::retroarch_command::{RetroArchCommand, flatpak_arguments_with_launch_folder};
use super::retroarch_launch_visibility::{
    FlatpakHost, RetroArchLaunchResources, RetroArchRootError,
    ensure_planned_flatpak_resources_visible, ensure_retroarch_resources_visible,
    select_retroarch_approved_root,
};
use super::retroarch_resource_projection::approved_retroarch_data_launch_root;
use crate::apollo::retroarch::{CORE_PROVIDED_ASPECT_INDEX, STYLE_OWNED_KEYS};
use crate::emulator_environment::retroarch::{
    DiscoveryEnvironment, DiscoveryError, PathPurpose, ProfileKind, discover_retroarch_environment,
};
use crate::emulator_environment::{EncodedPath, ReadOnlyHostFilesystem};
use crate::sram_provenance::CheatsUsed;

/// The adapter id the planner and the runtime use for RetroArch.
pub const RETROARCH_ADAPTER_ID: &str = "retroarch";

/// Largest real `retroarch.cfg` that will be seeded.
const MAX_SEED_CONFIG_BYTES: u64 = 256 * 1024;

impl RuntimeProcess for LaunchedRetroArchProcess {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn poll_exit(&mut self) -> Option<ExitSummary> {
        let report = self.poll()?;
        Some(match &report.status {
            Ok(status) => ExitSummary {
                success: status.success(),
                code: status.code(),
            },
            Err(_) => ExitSummary {
                success: false,
                code: None,
            },
        })
    }
}

// ---------------------------------------------------------------------
// Seeding the scratch config from the real one (read-only)
// ---------------------------------------------------------------------

/// What happened when the real settings were read for seeding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SeedOutcome {
    Seeded {
        lines: usize,
    },
    /// No real config exists yet; RetroArch's own defaults apply.
    NoRealConfig,
    /// A real config exists but was not used; settings are not inherited.
    Unusable {
        why: String,
    },
}

/// Reads the real config for seeding. The file is only read: a symlink, a
/// non-regular file, an oversized file or invalid UTF-8 is refused rather than
/// followed or truncated.
#[must_use]
pub fn read_seed_config(real_config: &Path) -> (Option<String>, SeedOutcome) {
    let metadata = match fs::symlink_metadata(real_config) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (None, SeedOutcome::NoRealConfig);
        }
        Err(e) => {
            return (
                None,
                SeedOutcome::Unusable {
                    why: format!("cannot inspect real config: {e}"),
                },
            );
        }
    };
    if metadata.file_type().is_symlink() {
        return (
            None,
            SeedOutcome::Unusable {
                why: "real config is a symbolic link, which is not followed here".into(),
            },
        );
    }
    if !metadata.is_file() {
        return (
            None,
            SeedOutcome::Unusable {
                why: "real config is not a regular file".into(),
            },
        );
    }
    if metadata.len() > MAX_SEED_CONFIG_BYTES {
        return (
            None,
            SeedOutcome::Unusable {
                why: "real config is larger than the seeding limit".into(),
            },
        );
    }
    let mut bytes = Vec::new();
    // Non-blocking and no-follow: a path swapped for a pipe or a link after the
    // check above is refused rather than waited on or followed.
    let read = super::process_spawn::open_regular_file_nonblocking(real_config)
        .and_then(|f| f.take(MAX_SEED_CONFIG_BYTES + 1).read_to_end(&mut bytes));
    match (read, String::from_utf8(bytes)) {
        (Ok(_), Ok(text)) if text.len() as u64 <= MAX_SEED_CONFIG_BYTES => {
            (Some(text), SeedOutcome::Seeded { lines: 0 })
        }
        _ => (
            None,
            SeedOutcome::Unusable {
                why: "real config could not be read as text".into(),
            },
        ),
    }
}

fn config_key(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        return None;
    }
    trimmed.split_once('=').map(|(key, _)| key.trim())
}

/// Stage B: settings RetroArch looks for next to the settings file it was
/// given, unless the person names them. RetroArch runs on the launch's copy,
/// so without these it would use the copy's folder: global core options
/// (`retroarch-core-options.cfg`) would be missing, and changes to them lost.
/// Per-game options, overrides and remaps come from the configuration folder
/// and are unaffected. Nothing is added for a key the person sets.
#[must_use]
pub fn beside_the_settings(seed: Option<&str>, real: &Path) -> Vec<(&'static str, String)> {
    let named = |key: &str| {
        seed.is_some_and(|seed| {
            seed.lines()
                .rfind(|l| config_key(l) == Some(key))
                .and_then(|l| l.split_once('='))
                .is_some_and(|(_, v)| !v.trim().trim_matches('"').is_empty())
        })
    };
    let Some(folder) = real.parent() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if !named("core_options_path") {
        out.push((
            "core_options_path",
            folder
                .join("retroarch-core-options.cfg")
                .to_string_lossy()
                .into_owned(),
        ));
    }
    out
}

/// Stage B: whether this person's RetroArch saves its settings on exit
/// (`config_save_on_exit`, last value wins; RetroArch's default is on). When
/// it does not, nothing changed during play is kept, as in normal Play.
#[must_use]
pub fn saves_settings_on_exit(seed: Option<&str>) -> bool {
    setting_on(seed, "config_save_on_exit").unwrap_or(true)
}

/// Whether the person plays for hardcore achievements. RetroArch writes both
/// settings into its file; a missing second one counts as on, so the page
/// rather warns too often.
fn asks_for_hardcore(seed: Option<&str>) -> bool {
    setting_on(seed, "cheevos_enable") == Some(true)
        && setting_on(seed, "cheevos_hardcore_mode_enable") != Some(false)
}

/// A yes/no setting in the person's file, if it is there.
fn setting_on(seed: Option<&str>, key: &str) -> Option<bool> {
    let (_, value) = seed?
        .lines()
        .rfind(|l| config_key(l) == Some(key))?
        .split_once('=')?;
    let value = value.trim().trim_matches('"').to_ascii_lowercase();
    Some(!matches!(value.as_str(), "false" | "0"))
}

/// Builds the final scratch config: the user's real settings first (without
/// the keys this launch owns, and without `#include`/`#reference` lines that
/// could pull in a file that redefines them), then the planner's generated
/// settings last. Deterministic.
#[must_use]
pub fn compose_base_config(seed: Option<&str>, generated: &str) -> (String, usize) {
    let owned: BTreeSet<&str> = generated
        .lines()
        .filter_map(config_key)
        .chain(RETROARCH_MANDATORY_KEYS.iter().copied())
        .collect();
    let mut out = String::new();
    let mut kept = 0usize;
    if let Some(seed) = seed {
        for line in seed.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty()
                || trimmed.starts_with("#include")
                || trimmed.starts_with("#reference")
                || trimmed.starts_with('#')
            {
                continue;
            }
            match config_key(line) {
                Some(key) if !owned.contains(key) => {
                    out.push_str(line.trim_end());
                    out.push('\n');
                    kept += 1;
                }
                _ => {}
            }
        }
    }
    out.push_str("# --- generated by EmuWiz for this launch only ---\n");
    out.push_str(generated);
    (out, kept)
}

// ---------------------------------------------------------------------
// Planner output -> generic runtime plan
// ---------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetroArchRuntimeError {
    /// The planner blocked the launch; nothing is created.
    PlanBlocked(Vec<String>),
    PlanIncomplete(String),
    Refused(RuntimeRefusal),
}

fn block_text(reason: &CheatLaunchBlockReason) -> String {
    format!("{reason:?}")
}

/// Converts a `Ready` planner result into the generic runtime plan.
/// `NoCheatsSelected` yields `Ok(None)`: the launch is exactly the canonical
/// one and no runtime material exists.
pub fn retroarch_runtime_plan(
    plan: &CheatLaunchPlan,
    launch_root: &Path,
    seed: Option<&str>,
) -> Result<Option<(CheatRuntimePlan, usize)>, RetroArchRuntimeError> {
    match plan.status {
        CheatLaunchPlanStatus::NoCheatsSelected => return Ok(None),
        CheatLaunchPlanStatus::Blocked => {
            let mut why: Vec<String> = plan.plan_blocks.iter().map(block_text).collect();
            why.extend(
                plan.blocked
                    .iter()
                    .map(|b| format!("{}: {}", b.logical_id, block_text(&b.reason))),
            );
            return Err(RetroArchRuntimeError::PlanBlocked(why));
        }
        CheatLaunchPlanStatus::Ready => {}
    }
    let incomplete = |text: &str| RetroArchRuntimeError::PlanIncomplete(text.into());
    let settings = plan
        .retroarch
        .as_ref()
        .ok_or_else(|| incomplete("ready plan without RetroArch settings"))?;
    let derivative = plan
        .derivative
        .as_ref()
        .ok_or_else(|| incomplete("ready plan without a derivative"))?;

    // Every generated directory the grants name, plus the parents of every
    // generated path, plus the profile subdirectories the config points at.
    let mut directories: BTreeSet<PathBuf> = BTreeSet::new();
    let add_with_parents = |path: &Path, directories: &mut BTreeSet<PathBuf>| {
        for ancestor in path.ancestors() {
            if ancestor == launch_root || !ancestor.starts_with(launch_root) {
                break;
            }
            directories.insert(ancestor.to_path_buf());
        }
    };
    for grant in &plan.grants.grants {
        let Some(path) = grant.presented_path.as_deref() else {
            continue;
        };
        match (grant.projection, grant.role) {
            (
                LaunchProjectionMethod::GeneratedDirectory,
                LaunchResourceRole::TemporaryRuntime
                | LaunchResourceRole::CheatMaterial
                | LaunchResourceRole::Cache,
            ) => add_with_parents(path, &mut directories),
            (LaunchProjectionMethod::GeneratedFile, _) => {
                if let Some(parent) = path.parent() {
                    add_with_parents(parent, &mut directories);
                }
            }
            _ => {}
        }
    }
    let profile_dir = settings
        .base_config_path
        .parent()
        .ok_or_else(|| incomplete("base config has no parent"))?
        .to_path_buf();
    for name in ["config", "playlists", "cache", "logs", "system"] {
        add_with_parents(&profile_dir.join(name), &mut directories);
    }
    if let Some(parent) = derivative.destination.parent() {
        add_with_parents(parent, &mut directories);
    }
    // A scratch system directory is only created when the plan owns it.
    // When the user's own system directory was passed through, it is theirs.
    let user_system = settings
        .base_config_contents
        .lines()
        .find_map(|l| l.strip_prefix("system_directory = \""))
        .and_then(|v| v.strip_suffix('"'))
        .map(PathBuf::from);
    if let Some(system) = user_system
        && !system.starts_with(launch_root)
    {
        directories.remove(&profile_dir.join("system"));
    }

    let (config_text, seeded_lines) = compose_base_config(seed, &settings.base_config_contents);
    let files = vec![
        RuntimeFile::new(
            settings.base_config_path.clone(),
            config_text.into_bytes(),
            RuntimeFileKind::Config,
        ),
        RuntimeFile::new(
            derivative.destination.clone(),
            derivative.bytes.clone(),
            RuntimeFileKind::CheatMaterial,
        ),
    ];
    if files[1].sha256 != derivative.sha256 {
        return Err(incomplete(
            "derivative bytes do not match their recorded hash",
        ));
    }

    // Source cheat files are evidence: each must be fingerprinted so a change
    // between planning and launch is detected.
    let mut sources: Vec<SourceBinding> = Vec::new();
    for planned in &plan.selected {
        if let Some(path) = &planned.source.source_path {
            let Some(hash) = &planned.source.source_sha256 else {
                return Err(incomplete(
                    "a selected cheat's source file has no recorded fingerprint",
                ));
            };
            let binding = SourceBinding {
                path: path.clone(),
                expected_sha256: hash.clone(),
            };
            if !sources.contains(&binding) {
                sources.push(binding);
            }
        }
    }
    sources.sort_by(|a, b| a.path.cmp(&b.path));

    let cheats = plan
        .selected
        .iter()
        .map(|c| ReceiptCheat {
            logical_id: c.logical_id.clone(),
            variant_id: c.variant_id.clone(),
            title: c.title.clone(),
            provider: c.source.provider.clone(),
            source_id: c.source.source_id.clone(),
        })
        .collect();

    let runtime = CheatRuntimePlan::new(CheatRuntimePlanParts {
        launch_id: plan.launch_id.clone(),
        adapter_id: plan.adapter_id.clone(),
        game_identity: plan.game_identity.clone(),
        root: launch_root.to_path_buf(),
        directories: directories.into_iter().collect(),
        files,
        extra_arguments: settings
            .extra_arguments
            .iter()
            .map(OsString::from)
            .collect(),
        sources,
        expectations: plan.expectations.clone(),
        cheats,
    })
    .map_err(RetroArchRuntimeError::Refused)?;
    Ok(Some((runtime, seeded_lines)))
}

// ---------------------------------------------------------------------
// Facts from the discovered environment
// ---------------------------------------------------------------------

/// The user's selection for one launch, plus the exact-core evidence the
/// planner needs. The core's `library_name` cannot be read from `.info`, so
/// the caller supplies it from the evidence it already holds.
#[derive(Clone, Debug)]
pub struct RetroArchCheatSelection {
    pub candidates: Vec<CheatCandidate>,
    pub selections: Vec<CheatLaunchSelection>,
    pub core_library_name: String,
    pub effective_overrides: Vec<RetroArchOverrideFinding>,
    /// When set, the core file RetroArch is about to load must be exactly this
    /// one (the file whose library name was confirmed); otherwise the launch is
    /// refused. Guards against the core changing between the caller's checks
    /// and this adapter's own launch check.
    pub expected_core: Option<PathBuf>,
    /// Exact frontend selected when a verified backend pair was approved.
    pub expected_executable: Option<PathBuf>,
    /// Additional evidence that must remain unchanged through handoff.
    pub additional_sources: Vec<SourceBinding>,
    /// A verified snapshot trainer must start from that snapshot, not a
    /// subsequently auto-loaded save state. Ordinary launches ignore this.
    pub start_from_snapshot: bool,
    /// The pre-cheat snapshots holding this game's saves just before this
    /// launch (`play_protect::Protection::snapshot_ids`), named in the run's
    /// attestation so its saves can be recorded as made with cheats. Empty
    /// for a game with no save yet, and for launches that take none.
    pub pre_cheat_snapshots: Vec<String>,
    /// EmuWiz's own cheat library only: the `.cht` (handler-1) addresses of
    /// an original Game Boy game's work RAM bank 1 cheats. The launch writes
    /// these entries turned off, opens its short command connection, checks
    /// the memory map while the game runs and only then turns them on
    /// ([`gb_bank1`]). Empty for every other launch.
    pub gb_bank1_after_check: Vec<u32>,
    /// EmuWiz's own cheat library only: every entry of this launch's cheat
    /// file, by saved cheat, so each can be switched while the game runs
    /// ([`live`]). Empty: the launch's cheats simply stay on.
    pub live: Vec<live::LiveCheat>,
}

fn real_path(value: &Option<EncodedPath>) -> Option<PathBuf> {
    value
        .as_ref()
        .filter(|p| !p.lossy)
        .map(|p| PathBuf::from(&p.display))
}

/// The real RetroArch settings file and folders for the exact profile the
/// canonical preflight selected, freshly discovered. Read only. Shared by
/// Play with cheats and the Cheat Finder's start from progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealRetroArchFolders {
    pub config: PathBuf,
    pub saves: PathBuf,
    pub states: PathBuf,
    pub system: Option<PathBuf>,
    /// `video_shader_dir`, when set and resolved (APOLLO picture styles).
    pub shaders: Option<PathBuf>,
    /// Each installed core's file stem and the name its `.info` gives
    /// (`corename`): RetroArch's folder name when saves are sorted by core.
    pub core_names: Vec<(String, String)>,
}

impl RealRetroArchFolders {
    /// The `corename` for a core file such as `gambatte_libretro.so`.
    pub fn core_name(&self, core: &Path) -> Option<&str> {
        let stem = core.file_stem()?.to_str()?;
        self.core_names
            .iter()
            .find(|(s, _)| s == stem)
            .map(|(_, name)| name.as_str())
    }
}

/// The RetroArch profile the canonical preflight selected, freshly
/// discovered, and its real settings file. Fails when the profile is gone or
/// its settings scope changed after preflight.
fn selected_profile(
    command: &RetroArchCommand,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
) -> Result<
    (
        crate::emulator_environment::retroarch::RetroArchProfile,
        PathBuf,
    ),
    String,
> {
    let report = discover_retroarch_environment(filesystem, environment)
        .map_err(|e: DiscoveryError| format!("environment discovery failed: {e:?}"))?;
    let profile = report
        .profiles
        .iter()
        .find(|p| {
            p.profile_kind == command.selection.profile.profile_kind
                && p.scope == command.selection.profile.scope
        })
        .ok_or("the selected RetroArch profile is no longer discoverable")?;
    let config = real_path(&Some(profile.config_file.path.clone()))
        .ok_or("the real RetroArch config path is not valid UTF-8")?;
    if command
        .arguments
        .first()
        .is_some_and(|argument| argument == "--config")
        && command.arguments.get(1).map(PathBuf::from).as_ref() != Some(&config)
    {
        return Err(
            "The selected RetroArch settings scope changed after preflight; recheck Emulator Setup"
                .into(),
        );
    }
    Ok((profile.clone(), config))
}

/// Only what APOLLO picture styles need: the real settings file and the
/// shader folder. Unlike [`real_retroarch_folders`] it does not require the
/// save and save-state folders to be set, which a style never touches.
pub fn real_retroarch_display_folders(
    command: &RetroArchCommand,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    let (profile, config) = selected_profile(command, filesystem, environment)?;
    let shaders = profile
        .paths
        .iter()
        .find(|p| p.purpose == PathPurpose::Shaders)
        .and_then(|p| real_path(&p.resolved_path));
    Ok((config, shaders))
}

pub fn real_retroarch_folders(
    command: &RetroArchCommand,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
) -> Result<RealRetroArchFolders, String> {
    let (profile, config) = selected_profile(command, filesystem, environment)?;
    let find = |purpose: PathPurpose| {
        profile
            .paths
            .iter()
            .find(|p| p.purpose == purpose)
            .and_then(|p| real_path(&p.resolved_path))
    };
    let saves = find(PathPurpose::Saves)
        .ok_or("RetroArch's save directory is not resolved; saves cannot be protected")?;
    let states = find(PathPurpose::SaveStates)
        .ok_or("RetroArch's save-state directory is not resolved; states cannot be protected")?;
    let core_names = profile
        .cores
        .iter()
        .filter_map(|core| match &core.info {
            crate::emulator_environment::retroarch::CoreInfoFinding::Found {
                core_name: Some(name),
                ..
            } => Some((core.core_stem.clone(), name.clone())),
            _ => None,
        })
        .collect();
    Ok(RealRetroArchFolders {
        config,
        saves,
        states,
        system: find(PathPurpose::System),
        shaders: find(PathPurpose::Shaders),
        core_names,
    })
}

/// Builds the planner's facts from the freshly discovered environment for the
/// exact profile the canonical preflight selected.
pub fn retroarch_facts(
    command: &RetroArchCommand,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
    selection: &RetroArchCheatSelection,
    launch_root: PathBuf,
) -> Result<RetroArchLaunchFacts, String> {
    let RealRetroArchFolders {
        config,
        saves,
        states,
        system,
        ..
    } = real_retroarch_folders(command, filesystem, environment)?;
    Ok(RetroArchLaunchFacts {
        launch_root: Some(launch_root),
        real_config_path: Some(config),
        real_save_directory: Some(saves),
        real_state_directory: Some(states),
        content_path: command.selection.content_path.clone(),
        core_library_name: selection.core_library_name.clone(),
        system_directory: system,
        // The generated config redirects every auxiliary directory (see the
        // planner), which is what the planner calls a disposable profile.
        profile_isolation: RetroArchProfileIsolation::DisposableProfile,
        effective_overrides: selection.effective_overrides.clone(),
    })
}

// ---------------------------------------------------------------------
// The launch entry point
// ---------------------------------------------------------------------

#[derive(Debug)]
pub enum RetroArchCheatLaunchError {
    /// The canonical preflight refused the launch itself.
    Preflight(LaunchPreflightError),
    /// The launch is fine but the cheats cannot be applied; nothing was created
    /// and nothing was started.
    Cheats(RetroArchRuntimeError),
    /// The environment facts the planner needs could not be established.
    Facts(String),
    /// A launch without cheats could not be started.
    Spawn(LaunchSpawnError),
    InvalidLaunchId,
    /// The sandbox RetroArch runs in cannot be shown to reach a resource the
    /// cheat launch needs (workspace, content, core, saves or states). Nothing
    /// was created and nothing was started.
    Sandbox(RetroArchRootError),
    /// The cheat launch was prepared but RetroArch was not handed over: no
    /// emulator process is running and the prepared workspace has been dealt
    /// with. The receipt records exactly how far it got.
    HandoffFailed {
        failure: RetroArchHandoffFailure,
        receipt: Box<CheatRuntimeReceipt>,
    },
}

/// Why a prepared cheat launch never reached a running RetroArch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetroArchHandoffFailure {
    /// The workspace could not be made, or the launch could not be recorded, so
    /// no start was attempted.
    PreparationFailed { detail: String },
    /// Everything was prepared and RetroArch was asked to start, but it did not.
    SpawnFailed { detail: String },
}

/// What a RetroArch cheat launch can honestly say once RetroArch is running.
/// There is no stronger value on purpose: RetroArch does not report whether a
/// cheat was loaded or switched on, and EmuWiz has no in-game evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetroArchCheatActivation {
    PreparedActivationNotVerified,
}

impl RetroArchCheatActivation {
    #[must_use]
    pub fn label(self) -> &'static str {
        "RetroArch was started with this launch's cheat files prepared. Whether a \
         cheat is loaded or switched on is not verified, and EmuWiz has not seen \
         one work in a game."
    }
}

/// How a launch went. `Plain` and `WithCheats` both mean the canonical
/// launcher started a RetroArch process; a prepared cheat launch that did not
/// reach that point is `RetroArchCheatLaunchError::HandoffFailed`.
pub enum RetroArchCheatLaunch {
    /// No cheat was selected: exactly the canonical launch, no runtime material.
    Plain(LaunchedRetroArchProcess),
    /// RetroArch was started with a prepared cheat runtime. The receipt records
    /// the hand-off; activation is never claimed.
    WithCheats {
        session: Box<CheatRuntimeSession<LaunchedRetroArchProcess>>,
        /// Number of the user's real settings copied into the scratch config.
        seeded_settings: usize,
        activation: RetroArchCheatActivation,
        /// The cheats that can be switched while the game runs.
        live: Option<live::LiveControls>,
    },
}

/// THE product entry point: canonical RetroArch launch, optionally with
/// explicitly selected cheats.
///
/// With no selection this is exactly [`super::execution::preflight_and_launch_retroarch`].
/// With a selection it runs the canonical preflight, picks a workspace root the
/// real spawned RetroArch can see (a Flatpak RetroArch has a private `/tmp`, so
/// it gets the EmuWiz data-directory root), proves that RetroArch can reach
/// every resource it will open, plans, materialises an EmuWiz-owned workspace
/// and starts RetroArch through the canonical spawn with the prepared
/// `--config`. The user's real configuration, saves and source media are only
/// fingerprinted, never written, and nothing is ever relocated.
pub fn preflight_and_launch_retroarch_with_cheats(
    request: &RetroArchLaunchRequest,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
    cheats: &RetroArchCheatSelection,
    launch_id: &str,
) -> Result<RetroArchCheatLaunch, RetroArchCheatLaunchError> {
    if !cheats.selections.is_empty()
        && crate::archive_mount_stage::is_staged_request(
            &request.selected_content_path,
            &request.expected_platform_id,
        )
    {
        return Err(RetroArchCheatLaunchError::Preflight(
            super::execution::LaunchPreflightError {
                kind: super::execution::LaunchPreflightErrorKind::ContentRequiresMount,
                detail: "cheats are not supported for a game inside an archive".into(),
            },
        ));
    }
    let mut command = preflight_retroarch_cheat_launch(request, filesystem, environment)
        .map_err(RetroArchCheatLaunchError::Preflight)?;
    if cheats.selections.is_empty() {
        let style = add_picture_style(&mut command, request, filesystem, environment);
        let process = spawn_with_style(command, style).map_err(RetroArchCheatLaunchError::Spawn)?;
        return Ok(RetroArchCheatLaunch::Plain(process));
    }
    // Settings an earlier launch left waiting are settled first where their
    // RetroArch is proven closed, so this launch starts from them; one not
    // proven closed keeps waiting and never holds this launch up.
    let _ = settings_writeback::pending::resume_waiting_settings(
        &super::retroarch_resource_projection::approved_retroarch_launch_roots(),
        &crate::app_dirs::data_path("apollo")
            .into_iter()
            .collect::<Vec<_>>(),
    );
    // EmuWiz's data folder, which a computer restart does not empty: the
    // copy RetroArch saves the player's changed settings in must outlive
    // EmuWiz and a restart until they are saved (owner 2026-12-23). The
    // temporary folder only when the data folder is unknown.
    let approved_root = match approved_retroarch_data_launch_root() {
        Some(data) => data,
        None => select_retroarch_approved_root(&command.executable, None)
            .map_err(RetroArchCheatLaunchError::Sandbox)?,
    };
    launch_prepared_command(
        request,
        command,
        filesystem,
        environment,
        cheats,
        &CheatRuntimeRoots { approved_root },
        launch_id,
        FlatpakHost::from_env().as_ref(),
    )
}

/// What this Play with cheats launch states about itself for the save
/// observer (CHRONOS #670): the exact `--config` it passes, the launch
/// folder that config was generated in, the launched file's SHA-256 and the
/// pre-cheat snapshots taken just before. `Err` names the detail that is
/// unavailable; the launch then goes ahead unwitnessed and says so (owner
/// 2026-12-03: never silently).
fn cheat_run_attestation(
    arguments: &[OsString],
    launch_root: &Path,
    content: &Path,
    pre_cheat_snapshots: &[String],
    used: &CheatsUsed,
) -> Result<crate::sram_provenance::CheatRunAttestation, &'static str> {
    let mut arguments = arguments.iter();
    let config = arguments
        .by_ref()
        .position(|argument| argument == "--config")
        .and_then(|_| arguments.next())
        .map(PathBuf::from)
        .ok_or("the launch has no settings file of its own")?;
    if config == launch_root || !config.starts_with(launch_root) {
        return Err("the launch's settings file is not in its own launch folder");
    }
    let game_sha256 = crate::save_library::pre_cheat::game_key_of_content(content)
        .map_err(|_| "the game file's fingerprint could not be read")?;
    Ok(crate::sram_provenance::CheatRunAttestation {
        composed_config: config,
        launch_root: launch_root.to_path_buf(),
        game_sha256,
        pre_cheat_snapshots: pre_cheat_snapshots.to_vec(),
        used: used.clone(),
    })
}

/// Puts a picture style into the launch's own settings, as plain Play does
/// with its copy: the shape the core reports, and the shader for this run.
fn add_style(
    shader: &Path,
    settings: &mut super::cheat_launch_plan::RetroArchCheatLaunchSettings,
    arguments: &mut Vec<OsString>,
) {
    settings.base_config_contents.push_str(&format!(
        "aspect_ratio_index = \"{CORE_PROVIDED_ASPECT_INDEX}\"\n"
    ));
    arguments.push("--set-shader".into());
    arguments.push(shader.as_os_str().to_owned());
}

/// The composition after preflight and root selection, separate so it can be
/// tested with a command built around a fake emulator executable and a known
/// Flatpak layout.
#[allow(clippy::too_many_arguments)]
pub fn launch_prepared_command(
    request: &RetroArchLaunchRequest,
    mut command: RetroArchCommand,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
    cheats: &RetroArchCheatSelection,
    roots: &CheatRuntimeRoots,
    launch_id: &str,
    host: Option<&FlatpakHost>,
) -> Result<RetroArchCheatLaunch, RetroArchCheatLaunchError> {
    if cheats.selections.is_empty() {
        let process = spawn_retroarch(command).map_err(RetroArchCheatLaunchError::Spawn)?;
        return Ok(RetroArchCheatLaunch::Plain(process));
    }
    if cheats
        .expected_executable
        .as_ref()
        .is_some_and(|path| path != &command.executable)
    {
        return Err(RetroArchCheatLaunchError::Facts(
            "The verified RetroArch executable changed; refresh trainer selection.".into(),
        ));
    }
    if cheats.start_from_snapshot {
        // A PATH script can start anything, despite being discovered as a
        // native profile. That is not the RetroArch that was checked.
        let mut magic = [0; 4];
        let native = super::process_spawn::open_regular_file_nonblocking(&command.executable)
            .and_then(|mut file| file.read_exact(&mut magic))
            .is_ok()
            && magic == *b"\x7fELF";
        if !native
            || !matches!(
                request.profile.profile_kind,
                ProfileKind::Native | ProfileKind::Flatpak
            )
        {
            return Err(RetroArchCheatLaunchError::Facts(
                "POKE activation requires RetroArch's own program or its Flatpak; a wrapper script or AppImage is not a verified backend. Ordinary Play remains available.".into()
            ));
        }
    }
    let launch_root = roots.approved_root.join(workspace_name(launch_id));
    // The picture style plain Play would use.
    let style = remembered_picture_style(&command, request, filesystem, environment);
    let facts = retroarch_facts(
        &command,
        filesystem,
        environment,
        cheats,
        launch_root.clone(),
    )
    .map_err(RetroArchCheatLaunchError::Facts)?;
    // The process EmuWiz starts - not EmuWiz - opens these. Prove it can.
    let core = command
        .arguments
        .iter()
        .position(|argument| argument == "-L")
        .and_then(|at| command.arguments.get(at + 1))
        .map(PathBuf::from);
    // A path-identity check: it refuses a different core before any spawn. A
    // same-path replacement is caught earlier, when the GUI re-checks the
    // probed file's identity, and RetroArch itself opens the core by path later.
    if let Some(expected) = &cheats.expected_core
        && core.as_deref() != Some(expected.as_path())
    {
        return Err(RetroArchCheatLaunchError::Facts(
            "the core RetroArch would load is not the one whose name was confirmed, so cheats were not applied".into(),
        ));
    }
    let (Some(saves), Some(states)) = (
        facts.real_save_directory.as_deref(),
        facts.real_state_directory.as_deref(),
    ) else {
        return Err(RetroArchCheatLaunchError::Facts(
            "RetroArch's save or save-state directory is not resolved".into(),
        ));
    };
    let flatpak = command.selection.profile.profile_kind == ProfileKind::Flatpak;
    if flatpak {
        command.arguments = flatpak_arguments_with_launch_folder(&command.arguments, &launch_root)
            .map_err(RetroArchCheatLaunchError::Facts)?;
    }
    let needs = RetroArchLaunchResources {
        workspace: &launch_root,
        content: &command.selection.content_path,
        core: core.as_deref(),
        saves,
        states,
    };
    if flatpak {
        ensure_planned_flatpak_resources_visible(&command.arguments, &needs, host)
    } else {
        ensure_retroarch_resources_visible(&command.executable, &needs, host)
    }
    .map_err(RetroArchCheatLaunchError::Sandbox)?;
    let seed_path = facts.real_config_path.clone();
    let core_library_name = facts.core_library_name.clone();
    // The content as RetroArch is given it: its folder and name pick the
    // override files.
    let content_for_overrides = command.selection.content_path.clone();
    let planner_request = CheatLaunchRequest {
        launch_id: launch_id.to_string(),
        target: CheatLaunchTarget {
            adapter_id: RETROARCH_ADAPTER_ID.into(),
            game_identity: request.expected_game_key.clone(),
            // The canonical preflight only returns a command for a freshly
            // resolved identity matching the request.
            identity_verified: true,
        },
        candidates: cheats.candidates.clone(),
        selections: cheats.selections.clone(),
        retroarch: Some(facts),
    };
    let mut plan = plan_cheat_launch(&planner_request);
    if cheats.start_from_snapshot
        && let Some(settings) = &mut plan.retroarch
    {
        settings
            .base_config_contents
            .push_str("savestate_auto_load = \"false\"\n");
    }

    // The user's own settings (controls, video, audio) must carry into the
    // temporary profile. If a settings file exists but cannot be used, the
    // launch is refused here, before anything is created or started: it never
    // falls back to RetroArch's defaults.
    let (seed_text, seed_outcome) = match &seed_path {
        Some(path) => read_seed_config(path),
        None => (None, SeedOutcome::NoRealConfig),
    };
    // A file that vanished after the launch check is refused too: the check
    // saw settings, so starting without them would silently use defaults.
    if matches!(seed_outcome, SeedOutcome::NoRealConfig) {
        return Err(RetroArchCheatLaunchError::Facts(
            super::retroarch_overrides::missing_settings_message(seed_path.as_deref()),
        ));
    }
    let why = match &seed_outcome {
        SeedOutcome::Unusable { why } => Some(why.as_str()),
        _ => None,
    };
    if let Some(why) = why {
        return Err(RetroArchCheatLaunchError::Facts(format!(
            "your RetroArch settings could not be carried into the cheat launch ({why}), so it was not started; launching with default settings would silently drop your controls and video options"
        )));
    }
    // Stage B (owner, 2026-12-02): settings changed during play are kept, as
    // in normal Play. The copy saves on exit when the person's own settings
    // do (RetroArch's default is on); what changed is written back after
    // RetroArch exits (see `settings_writeback`).
    let saves_on_exit = saves_settings_on_exit(seed_text.as_deref());
    if saves_on_exit && let Some(settings) = &mut plan.retroarch {
        settings.base_config_contents = settings.base_config_contents.replace(
            "config_save_on_exit = \"false\"",
            "config_save_on_exit = \"true\"",
        );
    }
    // Settings RetroArch finds beside its settings file when the person has
    // not named them: pointed back at theirs, since RetroArch is given the
    // launch's copy (see `beside_the_settings`).
    if let (Some(real), Some(settings)) = (&seed_path, &mut plan.retroarch) {
        for (key, value) in beside_the_settings(seed_text.as_deref(), real) {
            settings
                .base_config_contents
                .push_str(&format!("{key} = \"{value}\"\n"));
        }
    }
    if let (Some(shader), Some(settings)) = (&style, &mut plan.retroarch) {
        add_style(shader, settings, &mut command.arguments);
    }
    // Game Boy work RAM bank 1 cheats (EmuWiz library only): written off,
    // turned on after the launch's own memory-map check (see `gb_bank1`).
    let mut bank1 = None;
    if !cheats.gb_bank1_after_check.is_empty() {
        bank1 = Some(prepare_gb_bank1(
            &mut plan,
            &cheats.gb_bank1_after_check,
            seed_text.as_deref(),
            seed_path.as_deref(),
            &request.selected_content_path,
            &launch_root,
        ));
    }
    // Cheats that are only ready do not make this a run with cheats until
    // one is switched on.
    let used = CheatsUsed::new(
        cheats.live.is_empty() || cheats.live.iter().any(|c| c.start_on && !c.once),
    );
    let mut live = None;
    if !cheats.live.is_empty() {
        // Refused before anything starts: entries whose cheat is unknown
        // could otherwise start turned on.
        live = Some(
            prepare_live(
                &mut plan,
                &cheats.live,
                &mut bank1,
                &cheats.gb_bank1_after_check,
            )
            .map_err(RetroArchCheatLaunchError::Facts)?,
        );
        if let Some(live) = &mut live {
            live.hardcore = asks_for_hardcore(seed_text.as_deref());
        }
    }
    let writeback = match (&seed_path, &seed_text, &plan.retroarch) {
        (Some(real), Some(seed), Some(settings)) if saves_on_exit => {
            crate::app_dirs::data_dir().ok().map(|data| {
                let launched = compose_base_config(Some(seed), &settings.base_config_contents).0;
                let home = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|home| home.is_absolute());
                let override_paths = settings_writeback::override_paths_for(
                    real,
                    &launched,
                    &core_library_name,
                    &content_for_overrides,
                    home.as_deref(),
                );
                settings_writeback::SettingsWriteback {
                    override_paths,
                    absent_at_launch: false,
                    template: String::new(),
                    copy: settings.base_config_path.clone(),
                    real: real.clone(),
                    launched,
                    real_sha256: settings_writeback::sha256(seed.as_bytes()),
                    owned: settings
                        .base_config_contents
                        .lines()
                        .filter_map(config_key)
                        .chain(style.iter().flat_map(|_| STYLE_OWNED_KEYS.iter().copied()))
                        .map(str::to_string)
                        .collect(),
                    launch_root: launch_root.clone(),
                    backup_dir: data.join("retroarch-settings-backups"),
                    home: std::env::var_os("HOME")
                        .map(PathBuf::from)
                        .filter(|home| home.is_absolute()),
                    kept_dir: data.join(settings_writeback::kept_aside::KEPT_DIR),
                    game: request
                        .selected_content_path
                        .file_stem()
                        .map_or_else(|| "this game".into(), |n| n.to_string_lossy().into_owned()),
                }
            })
        }
        _ => None,
    };
    let runtime = retroarch_runtime_plan(&plan, &launch_root, seed_text.as_deref())
        .map_err(RetroArchCheatLaunchError::Cheats)?;
    let Some((runtime, seeded)) = runtime else {
        // The planner found nothing to apply: the launch is the canonical one.
        let process = spawn_retroarch(command).map_err(RetroArchCheatLaunchError::Spawn)?;
        return Ok(RetroArchCheatLaunch::Plain(process));
    };

    let runtime = runtime.with_source_bindings(&cheats.additional_sources);
    let binding = LiveLaunchBinding {
        game_identity: request.expected_game_key.clone(),
        adapter_id: RETROARCH_ADAPTER_ID.into(),
    };
    // The RetroArch program itself (a renamed AppImage is found through
    // it); the Flatpak launcher names every Flatpak app, and Flatpak
    // RetroArch is found by its app id.
    let program = Some(command.executable.clone())
        .filter(|program| program.file_name().is_none_or(|name| name != "flatpak"));
    let workspace = launch_root.clone();
    // Before RetroArch starts: one already running then is not this launch's.
    // Counted from the computer's start, so setting the clock never makes
    // this launch's RetroArch look older than the launch.
    let launched_at = crate::cheat_finder::running_guard::LaunchMoment::now();
    let mut session = execute_cheat_runtime(
        &runtime,
        &binding,
        roots,
        command,
        |mut command: RetroArchCommand, extra: &[OsString]| {
            // The canonical AppImage builder binds its real settings first.
            // The runtime already copied those settings; pass only the
            // temporary config, never two competing --config arguments.
            if command
                .arguments
                .first()
                .is_some_and(|argument| argument == "--config")
            {
                command.arguments.drain(..2);
            }
            command.arguments.extend(extra.iter().cloned());
            command
        },
        |command| {
            // A start that fails anywhere (journal, options copy, hand-off)
            // never ran RetroArch: its settings part is cleared before the
            // runtime's own clean-up looks at the launch.
            let mut never_started = StartFailed {
                root: launch_root.clone(),
                armed: true,
            };
            let guarded = command.snapshot_evidence.is_some();
            let verify = || {
                if guarded {
                    runtime.verify_sources().map_err(|e| e.to_string())
                } else {
                    Ok(())
                }
            };
            // The attestation is checked by the save observer, never trusted,
            // and never refuses the launch: without one the run is simply
            // not witnessed.
            // The launch's own copy of the core options (bank-1 cheats only)
            // must exist before RetroArch reads it; without it RetroArch
            // would silently start with default options.
            // The journal, before RetroArch starts: what finishing the
            // settings needs if EmuWiz is closed first.
            if let Some(w) = &writeback {
                settings_writeback::pending::record(w, program.as_deref(), launched_at).map_err(
                    |e| format!("the launch's settings journal could not be written: {e}"),
                )?;
            }
            let channel = match &bank1 {
                Some(Ok(b)) => {
                    b.write_options_copy().map_err(|e| {
                        format!("the launch's copy of the core options could not be written: {e}")
                    })?;
                    true
                }
                _ => live.is_some(),
            };
            let started = match cheat_run_attestation(
                &command.arguments,
                &launch_root,
                &request.selected_content_path,
                &cheats.pre_cheat_snapshots,
                &used,
            ) {
                Ok(attestation) => super::execution::spawn_retroarch_attested(
                    command,
                    &attestation,
                    channel,
                    verify,
                ),
                // Not witnessed: the game still runs, and the player is told.
                // Unsupported systems say so as information, not a failure.
                Err(missing) => {
                    let tracking = crate::sram_provenance::not_observed(
                        crate::sram_provenance::observation_supported(&command),
                        &format!("{missing}."),
                    );
                    super::execution::spawn_retroarch_guarded(command, verify).map(|mut process| {
                        process.cheat_tracking = Some(tracking);
                        process
                    })
                }
            };
            if started.is_ok() {
                // RetroArch ran: its settings part stays in the journal.
                never_started.armed = false;
            }
            started.map_err(|e| format!("{e:?}"))
        },
    );
    // The settings step (the check for a RetroArch on the player's own
    // settings, the lock wait and the disk work) runs on its own worker
    // once RetroArch is proven closed, after the launch's comparisons and
    // before the clean-up; the window thread never runs it (the process
    // scan refuses there) and the clean-up waits for its answer.
    if let Some(w) = writeback {
        let launch_roots = super::retroarch_resource_projection::approved_retroarch_launch_roots();
        let step_program = program.clone();
        // If the step cannot start (the closure is dropped unrun) or dies,
        // the launch is handed over at once, so saving does not wait for an
        // EmuWiz restart.
        let hand_over_guard = HandOverIfUnfinished {
            root: w.launch_root.clone(),
            finished: false,
        };
        session.after_exit_in_background(move || {
            use settings_writeback::{Writeback, pending::finish_in_session};
            let mut hand_over = hand_over_guard;
            // Nothing to save, whoever else has RetroArch open: finished
            // without opening the player's settings.
            if settings_writeback::unchanged_since_launch(&w) {
                let outcome = Writeback::NothingChanged;
                finish_in_session(&w.launch_root, Some(&outcome), None);
                hand_over.finished = true;
                return outcome.words();
            }
            let own_free = || {
                crate::cheat_finder::running_guard::retroarch_on_own_settings(
                    &w.real,
                    &launch_roots,
                )
            };
            // Checked again once the lock is held (it may have waited).
            let recheck = || {
                still_closed(
                    crate::cheat_finder::running_guard::launch_retroarch_running_now(
                        &w.launch_root,
                        step_program.as_deref(),
                        launched_at,
                    ),
                )?;
                own_free()
            };
            // Never written while a RetroArch may be open on the player's
            // own settings: left in the journal for the next look instead.
            if let Err(why) = own_free() {
                finish_in_session(
                    &w.launch_root,
                    None,
                    Some(&format!("{why}; they are saved after it closes")),
                );
                hand_over.finished = true;
                return format!(
                    "Settings changed during play are not saved yet: {why}. EmuWiz keeps them \
                     and saves them after it closes, also after EmuWiz is restarted."
                );
            }
            let outcome = settings_writeback::write_back_checked(&w, &recheck);
            finish_in_session(&w.launch_root, Some(&outcome), None);
            hand_over.finished = true;
            match outcome {
                Writeback::NotSaved(_) => format!(
                    "{} EmuWiz keeps them and tries again, also after it is restarted.",
                    outcome.words()
                ),
                _ => outcome.words(),
            }
        });
    }
    // The watched child can be a launcher (the AppImage runtime) that ends
    // while RetroArch still runs on the launch's copy of the settings: the
    // write-back and the clean-up wait until no RetroArch using this
    // launch's folder is running (one the player opened separately does not
    // count).
    session.wait_until_emulator_closed(move || {
        retroarch_closed_check(
            crate::cheat_finder::running_guard::launch_retroarch_running_now(
                &workspace,
                program.as_deref(),
                launched_at,
            ),
        )
    });
    // A folder the game writes in the scratch system folder is kept; copy it
    // to EmuWiz's data folder (EMUWIZ_DATA_HOME in scratch profiles) so it
    // survives a restart. Folders earlier launches left (EmuWiz closed
    // during their copy) are found and copied now.
    if let Ok(data_root) = crate::app_dirs::data_dir() {
        session.keep_durably_in(data_root);
        session.recover_earlier_kept_folders(
            CheatRuntimeRoots::all_known()
                .into_iter()
                .map(|roots| roots.approved_root)
                .collect(),
        );
    }
    let live = finish_connection(&mut session, bank1, live, used);
    // Only a real hand-off is a launch. Anything else is reported as the
    // failure it is, with the receipt, never as "launched with cheats".
    let handoff = session.receipt().handoff.clone();
    if handoff != HandoffOutcome::PassedToEmulator {
        // RetroArch never started: no settings can have changed.
        settings_writeback::pending::discard_cheat_settings(&launch_root);
    }
    match handoff {
        HandoffOutcome::PassedToEmulator => Ok(RetroArchCheatLaunch::WithCheats {
            session: Box::new(session),
            seeded_settings: seeded,
            activation: RetroArchCheatActivation::PreparedActivationNotVerified,
            live,
        }),
        HandoffOutcome::SpawnFailed { detail } => Err(RetroArchCheatLaunchError::HandoffFailed {
            failure: RetroArchHandoffFailure::SpawnFailed { detail },
            receipt: Box::new(session.receipt().clone()),
        }),
        HandoffOutcome::NotAttempted | HandoffOutcome::NotReached => {
            Err(RetroArchCheatLaunchError::HandoffFailed {
                failure: RetroArchHandoffFailure::PreparationFailed {
                    detail: match session.receipt().errors.join("; ") {
                        empty if empty.is_empty() => {
                            format!("hand-off not reached ({:?})", session.receipt().handoff)
                        }
                        detail => detail,
                    },
                },
                receipt: Box::new(session.receipt().clone()),
            })
        }
    }
}

/// Dropped with the settings step: when the step did not finish (it panicked,
/// or could not start and was dropped unrun), the launch is handed over to
/// the next look.
struct HandOverIfUnfinished {
    root: PathBuf,
    finished: bool,
}

impl Drop for HandOverIfUnfinished {
    fn drop(&mut self) {
        if !self.finished {
            settings_writeback::pending::finish_in_session(
                &self.root,
                None,
                Some("the saving step did not finish; it is tried again at the next look"),
            );
        }
    }
}

/// Dropped while a launch's start failed: clears its waiting settings.
struct StartFailed {
    root: PathBuf,
    /// Switched off once RetroArch started.
    armed: bool,
}

impl Drop for StartFailed {
    fn drop(&mut self) {
        if self.armed && !std::thread::panicking() {
            settings_writeback::pending::discard_cheat_settings(&self.root);
        }
    }
}

/// The running check's answer, in the words the player sees while a cheat
/// launch waits for RetroArch to close.
pub(crate) fn retroarch_closed_check(
    check: crate::memory_card_inventory::restore_guard::RunningCheck,
) -> EmulatorClosedCheck {
    use crate::save_snapshots::tree_restore::safety::EmulatorQuiescence;
    match check.state {
        EmulatorQuiescence::Closed => EmulatorClosedCheck::Closed,
        EmulatorQuiescence::Running | EmulatorQuiescence::CardInUse => {
            EmulatorClosedCheck::Running(RETROARCH_STILL_RUNNING.into())
        }
        EmulatorQuiescence::Unknown => {
            if let Some(why) = &check.message {
                log::warn!("Cheat launch: is RetroArch still running? {why}");
            }
            EmulatorClosedCheck::Unknown(RETROARCH_CLOSED_UNKNOWN.into())
        }
    }
}

/// The check made again just before the settings are written: `Ok` only when
/// this launch's RetroArch is proven closed. Otherwise nothing is written,
/// and "cannot tell" is not said as "open".
fn still_closed(
    check: crate::memory_card_inventory::restore_guard::RunningCheck,
) -> Result<(), String> {
    use crate::save_snapshots::tree_restore::safety::EmulatorQuiescence;
    match check.state {
        EmulatorQuiescence::Closed => Ok(()),
        EmulatorQuiescence::Running | EmulatorQuiescence::CardInUse => {
            Err("RetroArch from this game is open again".into())
        }
        EmulatorQuiescence::Unknown => {
            Err("EmuWiz could not check whether RetroArch from this game has closed".into())
        }
    }
}

/// Said once while the launch waits for RetroArch to close.
pub const RETROARCH_STILL_RUNNING: &str = "RetroArch is still running. Settings you changed \
     during play will be saved to your RetroArch settings, and this launch's temporary files \
     removed, after RetroArch closes.";

/// Said once when it could not be told whether this launch's RetroArch has
/// closed. EmuWiz keeps asking and finishes both steps once it has.
pub const RETROARCH_CLOSED_UNKNOWN: &str = "EmuWiz can't tell yet whether this launch's \
     RetroArch has closed, so the settings you changed during play aren't saved yet: EmuWiz never \
     changes them while RetroArch may still be running. It keeps checking and saves them once \
     RetroArch has closed, also if EmuWiz is closed and started again first. Until then no \
     other RetroArch game can be started from this window. Closing RetroArch helps. A RetroArch \
     you opened yourself saves its own settings.";

/// A bank-1 launch's prepared state (see [`gb_bank1`]).
struct GbBank1 {
    toggles: Vec<gb_bank1::Toggle>,
    crc32: u32,
    /// The launch's own copy of the core options, when the person's core
    /// options choose another Game Boy model: (path, text).
    options_copy: Option<(PathBuf, String)>,
}

impl GbBank1 {
    /// Written just before RetroArch starts, inside the launch's own
    /// folder (removed with it). Refuses to replace anything.
    fn write_options_copy(&self) -> std::io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let Some((path, text)) = &self.options_copy else {
            return Ok(());
        };
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        std::io::Write::write_all(&mut file, text.as_bytes())?;
        file.sync_all()
    }
}

/// Plans a bank-1 launch: the entries turned off in the launch's cheat
/// file, stdin commands on, and the hardware mode read (never written) from
/// the person's option files; another mode set for the core uses the
/// launch's own copy (`global_core_options` + an absolute
/// `core_options_path`, each given once). `Err`: the cheats stay off, why.
fn prepare_gb_bank1(
    plan: &mut super::cheat_launch_plan::CheatLaunchPlan,
    wires: &[u32],
    seed: Option<&str>,
    real: Option<&Path>,
    content: &Path,
    launch_root: &Path,
) -> Result<GbBank1, String> {
    let derivative = plan
        .derivative
        .as_mut()
        .ok_or("the launch has no cheat file of its own")?;
    let text = String::from_utf8(derivative.bytes.clone())
        .map_err(|_| "the launch's cheat file is not text")?;
    // Off first: whatever happens next, these never start turned on.
    let (off, toggles) = gb_bank1::switch_off(&text, wires)?;
    derivative.bytes = off.into_bytes();
    derivative.sha256 = {
        use sha2::Digest;
        sha2::Sha256::digest(&derivative.bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    let settings = plan
        .retroarch
        .as_mut()
        .ok_or("the launch has no settings of its own")?;
    let (Some(seed), Some(real)) = (seed, real) else {
        return Err("your RetroArch settings could not be read".into());
    };
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute());
    let files = gb_bank1::option_files(seed, real, home.as_deref())
        .ok_or("RetroArch's option files could not be located")?;
    let options_copy = match gb_bank1::hardware_mode(&files, content)? {
        gb_bank1::HardwareMode::Original => None,
        gb_bank1::HardwareMode::ForThisGame(mode) => {
            return Err(format!(
                "gambatte is set to run this game as \u{201c}{mode}\u{201d}; set Game Boy hardware to Auto or GB for it"
            ));
        }
        gb_bank1::HardwareMode::ForTheCore { file, .. } => {
            let original = fs::read_to_string(&file)
                .map_err(|e| format!("{} could not be read: {e}", file.display()))?;
            // Beside the launch's own settings copy, so it is removed with
            // the launch's folder.
            let copy = settings
                .base_config_path
                .parent()
                .filter(|p| p.starts_with(launch_root))
                .ok_or("the launch's settings are not in its own folder")?
                .join("gambatte-gb-options.cfg");
            Some((copy, gb_bank1::options_copy_text(&original)))
        }
    };
    let crc32 = gb_bank1::content_crc32(content)?;
    let contents = &mut settings.base_config_contents;
    *contents = contents
        .lines()
        .filter(|l| {
            let key = l.split('=').next().map(str::trim);
            key != Some("stdin_cmd_enable")
                && (options_copy.is_none()
                    || (key != Some("core_options_path") && key != Some("global_core_options")))
        })
        .flat_map(|l| [l, "\n"])
        .collect();
    contents.push_str("stdin_cmd_enable = \"true\"\n");
    if let Some((copy, _)) = &options_copy {
        contents.push_str("global_core_options = \"true\"\n");
        contents.push_str(&format!("core_options_path = \"{}\"\n", copy.display()));
    }
    Ok(GbBank1 {
        toggles,
        crc32,
        options_copy,
    })
}

/// The launch's cheats that can be switched while the game runs.
struct Live {
    cheats: Vec<live::LiveCheat>,
    /// Each cheat's entries in the launch's cheat file.
    places: Vec<Vec<u32>>,
    /// The entries in Game Boy work RAM bank 1.
    bank1: Vec<u32>,
    /// The launch's settings ask for hardcore achievements.
    hardcore: bool,
}

/// Writes which entries start on, and the settings the connection needs.
/// The bank-1 check then turns on only those of cheats that start on.
fn prepare_live(
    plan: &mut super::cheat_launch_plan::CheatLaunchPlan,
    cheats: &[live::LiveCheat],
    bank1: &mut Option<Result<GbBank1, String>>,
    bank1_wires: &[u32],
) -> Result<Live, String> {
    let derivative = plan
        .derivative
        .as_mut()
        .ok_or("the launch has no cheat file of its own")?;
    let text = std::str::from_utf8(&derivative.bytes)
        .map_err(|_| "the launch's cheat file is not text")?;
    let later: Vec<u32> = if bank1_wires.is_empty() {
        Vec::new()
    } else {
        gb_bank1::switch_off(text, bank1_wires)?
            .1
            .iter()
            .map(|t| t.index)
            .collect()
    };
    let (text, places) = live::arrange(text, cheats, &later)?;
    derivative.bytes = text.into_bytes();
    derivative.sha256 = crate::cheat_finder::native_export::sha_hex(&derivative.bytes);
    if let Some(Ok(bank1)) = bank1 {
        bank1.toggles.retain(|t| {
            cheats
                .iter()
                .zip(&places)
                .any(|(c, at)| c.start_on && !c.once && at.contains(&t.index))
        });
    }
    let settings = plan
        .retroarch
        .as_mut()
        .ok_or("the launch has no settings of its own")?;
    settings.base_config_contents = live::settings(&settings.base_config_contents);
    Ok(Live {
        hardcore: false,
        cheats: cheats.to_vec(),
        places,
        bank1: later,
    })
}

/// After RetroArch started: the bank-1 check (see [`gb_bank1`]), with its
/// outcome in the receipt, then the connection is kept for switching cheats
/// ([`live`]) or closed.
fn finish_connection(
    session: &mut CheatRuntimeSession<LaunchedRetroArchProcess>,
    bank1: Option<Result<GbBank1, String>>,
    live: Option<Live>,
    used: CheatsUsed,
) -> Option<live::LiveControls> {
    if bank1.is_none() && live.is_none() {
        return None;
    }
    let mut conn = session
        .process_mut()
        .and_then(LaunchedRetroArchProcess::take_command_channel)
        .map(gb_bank1::Conn::new);
    let mut switches = live::Switches::default();
    let mut left_off = None;
    if let Some(bank1) = bank1 {
        let outcome = bank1.map_err(gb_bank1::Failure::Off).and_then(|b| {
            if b.options_copy.is_some() {
                session.note(gb_bank1::OPTIONS_COPY_NOTE);
            }
            let conn = conn.as_mut().ok_or_else(|| {
                gb_bank1::Failure::Off(
                    "the command connection to RetroArch could not be opened".into(),
                )
            })?;
            gb_bank1::run(conn, &mut switches, b.crc32, &b.toggles).map(|()| b.toggles.len())
        });
        match outcome {
            Ok(0) => {}
            Ok(_) => session.note(gb_bank1::ON_NOTE),
            Err(gb_bank1::Failure::Off(why)) => {
                let note = format!("{}{why}", gb_bank1::LEFT_OFF_NOTE);
                session.note(&note);
                left_off = Some(note);
            }
            Err(gb_bank1::Failure::MaybeOn(why)) => {
                let note = format!("{}{why}", gb_bank1::MAYBE_ON_NOTE);
                session.note(&note);
                left_off = Some(note);
            }
        }
    }
    let Some(conn) = conn else {
        return live.map(|live| live::LiveControls::lost(&live.cheats, used));
    };
    let Some(live) = live else {
        conn.close();
        return None;
    };
    let worker = live::Worker::new(
        live.cheats,
        live.places,
        switches,
        &live.bank1,
        left_off.as_deref(),
    );
    let mut controls = worker.start(conn, used);
    controls.hardcore = live.hardcore;
    Some(controls)
}

/// Convenience for callers that only want the receipt.
#[must_use]
pub fn receipt_of(launch: &RetroArchCheatLaunch) -> Option<&CheatRuntimeReceipt> {
    match launch {
        RetroArchCheatLaunch::Plain(_) => None,
        RetroArchCheatLaunch::WithCheats { session, .. } => Some(session.receipt()),
    }
}

#[path = "cheat_runtime_retroarch/settings_writeback.rs"]
pub mod settings_writeback;

#[path = "cheat_runtime_retroarch/gb_bank1.rs"]
pub mod gb_bank1;

#[path = "cheat_runtime_retroarch/live.rs"]
pub mod live;

#[cfg(test)]
mod tests;

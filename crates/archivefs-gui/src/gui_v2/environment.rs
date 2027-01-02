//! Read-only environment projection for GUI v2 onboarding and Doctor.
//!
//! This module deliberately owns no setup or migration logic. It gathers the
//! existing core diagnostics and bounded emulator inventory on the GUI-v2
//! worker, then exposes plain-language state for the onboarding surface.

use std::{collections::BTreeMap, env, fs, path::PathBuf};

use crate::gui_v2::library::Library;
use archivefs_core::emulator_lifecycle::{
    EmulatorLifecycleProjection, ExactBinding, SUPPORTED_EMULATOR_IDS,
    inspect_discovered_emulator_lifecycles_with_selections, inspect_emulator_lifecycle,
};

const LIFECYCLE_DISPLAY_IDS: &[&str] = &[
    "RetroArch",
    "PCSX2",
    "DuckStation",
    "RPCS3",
    "PPSSPP",
    "Dolphin",
    "Flycast",
    "xemu",
    "MAME",
    "FBNeo",
    "Hatari",
    "FS-UAE",
    "melonDS",
    "Stella",
    "Azahar",
    "Amiberry",
    "RMG",
    "Mesen",
    "openMSX",
    "Cemu",
    "mGBA",
    "Vita3K",
    "Xenia",
    "Ryujinx",
    "Eden",
    "shadPS4",
    "VICE",
    "Atari800",
    "ScummVM",
    "DOSBox",
    "Caprice32",
    "beebjit",
    "RetroDECK",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EnvironmentSnapshot {
    pub config_path: Option<PathBuf>,
    pub data_path: Option<PathBuf>,
    pub config_present: bool,
    pub database_present: bool,
    pub database_schema: Option<i64>,
    pub required_schema: i64,
    pub database_upgrade_required: bool,
    pub database_error: Option<String>,
    pub source_count: usize,
    pub available_sources: usize,
    pub unavailable_sources: Vec<PathBuf>,
    pub source_error: Option<String>,
    pub identification_data_count: usize,
    pub identification_data_ready: bool,
    pub dat_setup: Option<archivefs_core::dat::catalogue_selection::setup_status::DatSetupStatus>,
    pub lifecycle: Vec<EmulatorLifecycleProjection>,
    /// What this check found about chosen programs its scan did not list
    /// (a folder that isn't available, a link). Read here, off the window
    /// thread; the card only shows it.
    pub lifecycle_chosen_notes: BTreeMap<String, crate::emulator_install_choice::ChosenNote>,
    /// The installation choices this check looked at. A choice made since
    /// is shown as still being checked, never as gone.
    pub lifecycle_checked_choices: BTreeMap<String, crate::emulator_install_choice::Choice>,
    /// libretro core names found in the usual core folders (read once, here).
    pub retroarch_cores: std::collections::BTreeSet<String>,
    /// The same names kept apart per RetroArch (system or Flatpak), so a
    /// core is counted only for the RetroArch that can load it.
    pub retroarch_cores_by_install: archivefs_core::emulator_candidates::RetroArchCores,
    pub legacy_config_present: bool,
    pub legacy_data_present: bool,
    pub both_roots_conflict: bool,
    pub active_config_root: Option<PathBuf>,
    pub active_data_root: Option<PathBuf>,
    /// Where a starter configuration would be created: the config is
    /// missing and its path resolved. `None` when there is nothing to create.
    pub starter_config_path: Option<PathBuf>,
    /// The configured mount root, when it is missing and can be created.
    pub creatable_mount_root: Option<PathBuf>,
    /// What Play really does for each emulator (lowercase id), asked of Play's
    /// own resolver on this worker. One state per emulator, whatever the
    /// Doctor findings say; an emulator absent here has not been wired yet.
    pub play_states: BTreeMap<String, PlayState>,
}

/// What Play does for one emulator, in the words a player sees. The
/// Emulators and Setup pages read it (their change follows this one).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlayState {
    pub kind: PlayStateKind,
    /// The plain sentence for a card that is not ready; when ready, a note that
    /// Play picked the copy itself, else empty.
    pub sentence: String,
    /// Which installed copy Play starts, in plain words (ready only).
    pub starts: Option<String>,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlayStateKind {
    Ready,
    /// Play starts it, but its settings lack a file it usually needs. A hint:
    /// it never outweighs a game the person saw working.
    LacksFiles,
    ChooseOne,
    NeedsAttention,
    NotInstalled,
}

impl PlayState {
    pub(super) fn from_play_copy<P>(
        emulator: &str,
        copy: &crate::emulator_setup::play_copy::PlayCopy<P>,
    ) -> Self {
        use crate::emulator_setup::play_copy::PlayCopy;
        let kind = match copy {
            PlayCopy::Exact(..) => PlayStateKind::Ready,
            PlayCopy::ChooseOne { .. } => PlayStateKind::ChooseOne,
            PlayCopy::NotFound => PlayStateKind::NotInstalled,
            PlayCopy::ChosenUnusable { .. } | PlayCopy::ChoicesUnreadable { .. } => {
                PlayStateKind::NeedsAttention
            }
        };
        Self {
            kind,
            // Not ready: why. Ready: a note when Play picked the copy itself
            // (the one last played with), empty otherwise.
            sentence: copy.sentence(emulator).unwrap_or_else(|| {
                copy.same_copy()
                    .and_then(|same| {
                        use archivefs_core::emulator_install_choice::Found;
                        use archivefs_core::launch::installation::LaunchInstallation;
                        let started = match &same.launch {
                            LaunchInstallation::Flatpak { app_id } => Found::Flatpak(app_id),
                            _ => Found::Program(&same.program),
                        };
                        archivefs_core::emulator_install_choice::auto_pick_reason(
                            &emulator.to_ascii_lowercase(),
                            started,
                        )
                    })
                    .unwrap_or_default()
            }),
            starts: copy
                .same_copy()
                .map(|same| same.program.display().to_string()),
        }
    }
}

/// Play's answer for every emulator that has one, read on this worker.
fn play_states() -> BTreeMap<String, PlayState> {
    use crate::emulator_setup::play_copy as pc;
    let overrides = crate::emulator_setup_overrides::EmulatorPathOverrides::load();
    let mut states = BTreeMap::new();
    let mut put = |id: &str, _name: &str, state: PlayState| {
        states.insert(id.to_string(), state);
    };
    put(
        "dolphin",
        "Dolphin",
        PlayState::from_play_copy("Dolphin", &pc::dolphin_play_copy_now()),
    );
    put(
        "melonds",
        "melonDS",
        PlayState::from_play_copy("melonDS", &pc::melonds_play_copy_now()),
    );
    put(
        "pcsx2",
        "PCSX2",
        PlayState::from_play_copy("PCSX2", &pc::pcsx2_play_copy_now()),
    );
    put(
        "ppsspp",
        "PPSSPP",
        PlayState::from_play_copy("PPSSPP", &pc::ppsspp_play_copy_now(&overrides)),
    );
    put(
        "rpcs3",
        "RPCS3",
        PlayState::from_play_copy("RPCS3", &pc::rpcs3_play_copy_now(&overrides)),
    );
    put(
        "cemu",
        "Cemu",
        PlayState::from_play_copy("Cemu", &pc::cemu_play_copy_now()),
    );
    put(
        "xemu",
        "xemu",
        xemu_state(&pc::xemu_play_copy_now(&overrides)),
    );
    put(
        "duckstation",
        "DuckStation",
        PlayState::from_play_copy("DuckStation", &pc::duckstation_play_copy_now(&overrides)),
    );
    put(
        "vice",
        "VICE",
        PlayState::from_play_copy("VICE", &pc::vice_play_copy_now()),
    );
    // Only what stops every game: without its keys Ryujinx starts none.
    if let Some(state) = archivefs_core::launch::ryujinx::Roots::from_environment()
        .and_then(|roots| ryujinx_without_keys(&roots))
    {
        put("ryujinx", "Ryujinx", state);
    }
    states
}

/// xemu is configured only when its settings name the Xbox files it needs.
fn xemu_state(
    copy: &crate::emulator_setup::play_copy::PlayCopy<archivefs_core::patch_manager::XemuProfile>,
) -> PlayState {
    let missing = match copy {
        crate::emulator_setup::play_copy::PlayCopy::Exact(profile, _) => {
            archivefs_core::launch::xemu_system_files_missing(profile)
        }
        _ => Vec::new(),
    };
    with_files_missing(PlayState::from_play_copy("xemu", copy), &missing)
}

fn with_files_missing(mut state: PlayState, missing: &[&str]) -> PlayState {
    if !missing.is_empty() {
        state.kind = PlayStateKind::LacksFiles;
        state.sentence = format!(
            "xemu's settings name no file, or one that is not there, for: {}. If games do not start, choose your own files in xemu's settings (System).",
            missing.join(", ")
        );
    }
    state
}

#[cfg(test)]
#[test]
fn xemu_without_its_xbox_files_is_not_called_configured() {
    let ready = PlayState {
        kind: PlayStateKind::Ready,
        sentence: String::new(),
        starts: Some("/usr/bin/xemu".into()),
    };
    assert_eq!(with_files_missing(ready.clone(), &[]), ready);
    let said = with_files_missing(ready, &["virtual hard drive"]);
    assert_eq!(said.kind, PlayStateKind::LacksFiles);
    assert!(said.sentence.contains("for: virtual hard drive."));
    assert!(said.starts.is_some(), "the copy in use is still named");
}

/// Ryujinx is there and its keys file is not. Looks whether the file exists,
/// never into it.
fn ryujinx_without_keys(roots: &archivefs_core::launch::ryujinx::Roots) -> Option<PlayState> {
    let found = archivefs_core::launch::ryujinx::discover(roots).ok()?;
    (!found.keys_present()).then(|| PlayState {
        kind: PlayStateKind::NeedsAttention,
        sentence: found.keys_missing_words(),
        starts: None,
    })
}

#[cfg(test)]
#[test]
fn ryujinx_needs_attention_only_while_its_keys_file_is_missing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let roots = archivefs_core::launch::ryujinx::Roots {
        known: archivefs_core::launch::installation_known::KnownInstallRoots {
            home: dir.path().join("home"),
            user_data: dir.path().join("data"),
            system_data: dir.path().join("system"),
            path_dirs: vec![dir.path().join("bin")],
        },
        config_home: dir.path().join("config"),
    };
    assert_eq!(ryujinx_without_keys(&roots), None, "not installed");
    let program = dir.path().join("bin/ryujinx");
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    std::fs::write(&program, b"x").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let said = ryujinx_without_keys(&roots).unwrap();
    assert_eq!(said.kind, PlayStateKind::NeedsAttention);
    assert!(
        said.sentence.contains("has no keys yet"),
        "{}",
        said.sentence
    );
    assert!(
        said.sentence.contains("system/prod.keys"),
        "{}",
        said.sentence
    );
    let keys = dir.path().join("config/Ryujinx/system/prod.keys");
    std::fs::create_dir_all(keys.parent().unwrap()).unwrap();
    std::fs::write(&keys, b"made-up").unwrap();
    assert_eq!(ryujinx_without_keys(&roots), None);
}

impl EnvironmentSnapshot {
    pub fn is_fresh(&self) -> bool {
        !self.config_present
            && !self.database_present
            && self.source_count == 0
            && self.identification_data_count == 0
            && !self.legacy_config_present
            && !self.legacy_data_present
    }

    pub fn installed_emulator_count(&self) -> usize {
        // Emulators found, not installs: an emulator with two installs, or
        // VICE with its several programs, is still one emulator.
        self.lifecycle
            .iter()
            .filter(|projection| !projection.installations.is_empty())
            .count()
    }

    pub fn source_needs_attention(&self) -> bool {
        !self.unavailable_sources.is_empty() || self.source_error.is_some()
    }

    pub fn setup_ready_count(&self, library: &Library) -> usize {
        usize::from(self.source_count > 0 && !self.source_needs_attention())
            + usize::from(self.installed_emulator_count() > 0)
            + usize::from(self.identification_data_ready)
            + usize::from(library.games.iter().any(|game| game.identified))
    }

    pub fn setup_attention_count(&self, library: &Library) -> usize {
        usize::from(self.both_roots_conflict)
            + usize::from(self.source_needs_attention())
            + usize::from(self.database_upgrade_required)
            + usize::from(!library.games.is_empty() && self.installed_emulator_count() == 0)
    }
}

impl Default for EnvironmentSnapshot {
    fn default() -> Self {
        Self {
            config_path: None,
            data_path: None,
            config_present: false,
            database_present: false,
            database_schema: None,
            required_schema: archivefs_core::latest_schema_version(),
            database_upgrade_required: false,
            database_error: None,
            source_count: 0,
            available_sources: 0,
            unavailable_sources: Vec::new(),
            source_error: None,
            identification_data_count: 0,
            identification_data_ready: false,
            dat_setup: None,
            lifecycle: Vec::new(),
            lifecycle_chosen_notes: BTreeMap::new(),
            lifecycle_checked_choices: BTreeMap::new(),
            retroarch_cores: std::collections::BTreeSet::new(),
            retroarch_cores_by_install: Default::default(),
            legacy_config_present: false,
            legacy_data_present: false,
            both_roots_conflict: false,
            active_config_root: None,
            active_data_root: None,
            starter_config_path: None,
            creatable_mount_root: None,
            play_states: BTreeMap::new(),
        }
    }
}

/// What the Setup page says about the library database. Read on the
/// backend's queue, so never beside a load, upgrade or restore the queue
/// runs; repair and recovery have workers of their own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DatabaseFacts {
    pub schema: Option<i64>,
    pub error: Option<String>,
    pub upgrade_required: bool,
}

impl DatabaseFacts {
    pub(super) fn read() -> Self {
        let data_path = archivefs_core::default_database_path().ok();
        let present = data_path.as_deref().is_some_and(path_present);
        let (schema, error) = if present {
            // The schema number only: no full check of every page, which
            // took seconds on a large library and would hold the queue.
            let health = data_path
                .as_deref()
                .map(archivefs_core::check_database_health);
            let schema = health.as_ref().and_then(|health| health.schema_version);
            let error = health.as_ref().and_then(|health| {
                if health.never_set_up() {
                    return health
                        .error
                        .as_deref()
                        .map(|error| super::error_summary::plain_error(error).summary);
                }
                ((!health.database_opens || health.error.is_some()) && schema.is_none())
                    .then(|| "The library database could not be opened safely.".to_string())
            });
            (schema, error)
        } else {
            (None, None)
        };
        // An index-only upgrade is asked about above the page; the library
        // opens without it.
        let upgrade_required = schema
            .is_some_and(|schema| schema < archivefs_core::latest_schema_version())
            && data_path
                .as_deref()
                .and_then(archivefs_core::pending_index_only_upgrade)
                .is_none();
        Self {
            schema,
            error,
            upgrade_required,
        }
    }
}

impl EnvironmentSnapshot {
    pub(super) fn set_database(&mut self, facts: DatabaseFacts) {
        self.database_schema = facts.schema;
        self.database_error = facts.error;
        self.database_upgrade_required = facts.upgrade_required;
    }
}

/// Gather all filesystem/process probes used by the v2 onboarding and Doctor,
/// except the library database (see [`DatabaseFacts`]). Runs on its own
/// thread beside the GUI-v2 background queue.
pub(super) fn gather() -> EnvironmentSnapshot {
    let began = std::time::Instant::now();
    let step = |name: &str| {
        log::debug!(
            "Setup check: {name} done at {} ms",
            began.elapsed().as_millis()
        );
    };
    let config_path = archivefs_core::default_config_path().ok();
    let data_path = archivefs_core::default_database_path().ok();
    let config_present = config_path.as_deref().is_some_and(path_present);
    let database_present = data_path.as_deref().is_some_and(path_present);

    let diagnostics = config_path
        .as_deref()
        .map(archivefs_core::run_setup_diagnostics_read_only);
    let active_config_root = diagnostics.as_ref().and_then(|report| {
        report
            .config_path
            .as_ref()
            .and_then(|path| path.parent())
            .map(PathBuf::from)
    });
    step("diagnostics");
    let active_data_root = data_path
        .as_ref()
        .and_then(|path| path.parent().map(PathBuf::from));

    let (source_count, available_sources, unavailable_sources, source_error) =
        match archivefs_core::load_source_folder_configs_default() {
            Ok(sources) => {
                // Each enabled source looked at once (through the gate).
                let (present, unavailable): (Vec<_>, Vec<_>) = sources
                    .iter()
                    .filter(|source| source.enabled)
                    .partition(|source| path_present(&source.path));
                let unavailable = unavailable
                    .into_iter()
                    .map(|source| source.path.clone())
                    .collect::<Vec<_>>();
                let available = present.len();
                (sources.len(), available, unavailable, None)
            }
            Err(_error) if !config_present => (0, 0, Vec::new(), None),
            Err(error) => (0, 0, Vec::new(), Some(error.to_string())),
        };

    step("sources");
    crate::dat_catalogue_picker::check_unchecked_catalogues_at_startup();
    let dat_setup = crate::dat_catalogue_picker::load_inventory_snapshot()
        .ok()
        .map(|snapshot| {
            archivefs_core::dat::catalogue_selection::setup_status::DatSetupStatus::from_catalogues(
                &archivefs_core::dat::catalogue_selection::list_installed_catalogues(
                    snapshot.inputs(),
                ),
            )
        });
    let identification_data_count = dat_setup.as_ref().map_or(0, |status| status.configured);
    let identification_data_ready = dat_setup.as_ref().is_some_and(|status| status.ready > 0);

    step("catalogues");
    let (lifecycle, lifecycle_chosen_notes, lifecycle_checked_choices) = lifecycle_projections();
    step("emulator installations");
    let retroarch_cores = installed_retroarch_cores();
    step("RetroArch cores");
    // The library database itself is looked at by `DatabaseFacts::read`, on
    // the queue after loading: never while a load, upgrade, repair or
    // restore has it open.
    let required_schema = archivefs_core::latest_schema_version();

    let (legacy_config_present, legacy_data_present, both_roots_conflict) = legacy_roots();

    let starter_config_path = diagnostics.as_ref().and_then(|report| {
        (report.config_missing && report.config_path_error.is_none())
            .then(|| report.config_path.clone())
            .flatten()
    });
    let creatable_mount_root = diagnostics.as_ref().and_then(|report| {
        report
            .can_create_mount_root
            .then(|| report.mount_root.clone())
            .flatten()
    });
    let (database_schema, database_error, database_upgrade_required) = (None, None, false);
    EnvironmentSnapshot {
        config_path,
        data_path,
        config_present,
        database_present,
        database_schema,
        required_schema,
        database_upgrade_required,
        database_error,
        source_count,
        available_sources,
        unavailable_sources,
        source_error,
        identification_data_count,
        identification_data_ready,
        dat_setup,
        lifecycle,
        lifecycle_chosen_notes,
        lifecycle_checked_choices,
        retroarch_cores: retroarch_cores.merged(),
        retroarch_cores_by_install: retroarch_cores,
        legacy_config_present,
        legacy_data_present,
        both_roots_conflict,
        active_config_root,
        active_data_root,
        starter_config_path,
        creatable_mount_root,
        play_states: {
            let states = play_states();
            step("what Play does for each emulator");
            states
        },
    }
}

/// Core names (`puae` for `puae_libretro.so`) in the folders each RetroArch
/// reads: the system or user RetroArch, and the Flatpak in its own sandbox.
/// Names only; nothing is run, and only blueMSX is opened, since some packages
/// ship another emulator under its name.
fn installed_retroarch_cores() -> archivefs_core::emulator_candidates::RetroArchCores {
    let mut native = vec![
        PathBuf::from("/usr/lib/x86_64-linux-gnu/libretro"),
        PathBuf::from("/usr/lib/libretro"),
    ];
    let mut flatpak = Vec::new();
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        native.push(home.join(".config/retroarch/cores"));
        flatpak.push(home.join(".var/app/org.libretro.RetroArch/config/retroarch/cores"));
    }
    let (mut native, flatpak) = (core_names(native), core_names(flatpak));
    // The system RetroArch plays the turbo R with the Flatpak's core too.
    let shown = archivefs_core::launch::msx_turbo_r::CORE_SHOWN;
    native.extend(flatpak.get(shown).cloned());
    archivefs_core::emulator_candidates::RetroArchCores { native, flatpak }
}

fn core_names(folders: Vec<PathBuf>) -> std::collections::BTreeSet<String> {
    let mut cores = std::collections::BTreeSet::new();
    for folder in folders {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten().take(2048) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(core) = name.strip_suffix("_libretro.so") {
                use archivefs_core::launch::msx_turbo_r;
                if core == msx_turbo_r::CORE_STEM && msx_turbo_r::core_has_turbo_r(&entry.path()) {
                    cores.insert(msx_turbo_r::CORE_SHOWN.to_string());
                }
                cores.insert(core.to_string());
            }
        }
    }
    cores
}

/// Through the storage gate: a folder on a drive that does not answer is
/// counted as not available now, never waited on.
fn path_present(path: &std::path::Path) -> bool {
    let asked = path.to_path_buf();
    archivefs_core::look_through_a_gate(path, move || match fs::symlink_metadata(&asked) {
        Ok(_) => true,
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    })
    .unwrap_or(false)
}

/// The emulators Setup lists, with the saved installation choices applied,
/// what was found about chosen programs the scan did not list, and the
/// choices looked at. On the setup check's worker.
fn lifecycle_projections() -> (
    Vec<EmulatorLifecycleProjection>,
    BTreeMap<String, crate::emulator_install_choice::ChosenNote>,
    BTreeMap<String, crate::emulator_install_choice::Choice>,
) {
    let overrides = crate::emulator_setup_overrides::EmulatorPathOverrides::load();
    let mut selected_bindings = crate::emulator_setup_overrides::OverridableEmulator::ALL
        .into_iter()
        .filter_map(|emulator| {
            let id = match emulator.adapter_id() {
                "mame" => "MAME",
                "pcsx2" => "PCSX2",
                "rpcs3" => "RPCS3",
                "ppsspp" => "PPSSPP",
                "duckstation" => "DuckStation",
                "xemu" => "xemu",
                "stella" => "Stella",
                _ => return None,
            };
            overrides.executable(emulator).map(|path| {
                (
                    id.to_string(),
                    executable_override_binding(path.to_path_buf()),
                )
            })
        })
        .collect::<BTreeMap<_, _>>();
    if let Some(path) = saved_retroarch_selection() {
        selected_bindings.insert(
            "RetroArch".to_string(),
            ExactBinding::NativeExecutable { path },
        );
    }
    let mut projections = inspect_discovered_emulator_lifecycles_with_selections(selected_bindings)
        .into_iter()
        .filter(|projection| LIFECYCLE_DISPLAY_IDS.contains(&projection.emulator_id.as_str()))
        .collect::<Vec<_>>();
    for emulator_id in LIFECYCLE_DISPLAY_IDS {
        if !projections
            .iter()
            .any(|projection| projection.emulator_id == *emulator_id)
            && SUPPORTED_EMULATOR_IDS.contains(emulator_id)
        {
            projections.push(inspect_emulator_lifecycle(
                &archivefs_core::emulator_lifecycle::LifecycleContext::default(),
                emulator_id,
            ));
        }
    }
    let choices = crate::emulator_install_choice::all();
    let notes = crate::emulator_install_choice::add_chosen_programs(&mut projections, &choices);
    crate::emulator_install_choice::apply(&mut projections, &choices, &choices);
    projections.sort_by(|left, right| left.emulator_id.cmp(&right.emulator_id));
    (projections, notes, choices)
}

/// RetroArch's own saved installation choice (the same sidecar launch
/// discovery honours), as a lifecycle selection. Only a saved native program
/// that the lifecycle view itself lists (by resolved path on PATH) is used:
/// a saved AppImage is not inventoried here, and treating it as a native
/// selection would wrongly report the choice as missing.
fn saved_retroarch_selection() -> Option<PathBuf> {
    use archivefs_core::emulator_environment::HostReadOnlyFilesystem;
    use archivefs_core::emulator_environment::retroarch::installation_selection::{
        EXECUTABLE_OVERRIDE_FILE, load_executable_override_at,
    };
    use archivefs_core::emulator_environment::retroarch::native_retroarch_executables_on_path;
    let file = archivefs_core::app_dirs::config_path(EXECUTABLE_OVERRIDE_FILE).ok()?;
    let saved = load_executable_override_at(&file).ok().flatten()?;
    native_retroarch_executables_on_path(&HostReadOnlyFilesystem, env::var_os("PATH").as_deref())
        .contains(&saved)
        .then_some(saved)
}

/// Executable overrides persist only an exact path, not package/ownership
/// provenance. PATH inventory represents such unclassified candidates as
/// `UnknownExternal`; reconstructing the override as `NativeExecutable`
/// makes the same path fail exact-binding equality after restart.
fn executable_override_binding(path: PathBuf) -> ExactBinding {
    ExactBinding::UnknownExternal { path }
}

fn legacy_roots() -> (bool, bool, bool) {
    let Some(home) = env::var_os("HOME").map(PathBuf::from) else {
        return (false, false, false);
    };
    let legacy_config = home.join(".config/archivefs");
    let legacy_data = home.join(".local/share/archivefs");
    let legacy_config_present = path_present(&legacy_config);
    let legacy_data_present = path_present(&legacy_data);
    // A conflict only when resolution itself refuses to choose: an empty
    // EmuWiz folder beside an established legacy setup is not one.
    let both = archivefs_core::app_dirs::two_established_setups();
    (legacy_config_present, legacy_data_present, both)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_on_a_silent_drive_counts_as_not_available_without_waiting() {
        use archivefs_core::bounded_paths::{PathGate, with_gate};
        use archivefs_core::repair::duplicate_storage::StorageMap;
        let mounted = "/environment-silent-drive-test";
        let gate = std::sync::Arc::new(PathGate::with(
            StorageMap::from_mountinfo(&format!(
                "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {mounted} rw - nfs4 server:/x rw\n"
            )),
            std::time::Duration::from_millis(150),
            std::time::Duration::from_secs(30),
        ));
        let (release, held) = std::sync::mpsc::channel::<()>();
        let source = std::path::PathBuf::from(format!("{mounted}/games"));
        assert_eq!(gate.ask(&source, move || held.recv().is_ok()), None);
        let started = std::time::Instant::now();
        assert!(!with_gate(&gate, || path_present(&source)));
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        let here = tempfile::tempdir().unwrap();
        assert!(path_present(here.path()));
        release.send(()).unwrap();
    }

    #[test]
    fn a_default_snapshot_is_conservative_and_not_fresh_when_legacy_exists() {
        let mut snapshot = EnvironmentSnapshot::default();
        assert!(snapshot.is_fresh());
        snapshot.legacy_data_present = true;
        assert!(!snapshot.is_fresh());
    }

    #[test]
    fn missing_sources_are_attention_not_empty_library() {
        let mut snapshot = EnvironmentSnapshot {
            source_count: 1,
            ..EnvironmentSnapshot::default()
        };
        snapshot
            .unavailable_sources
            .push(PathBuf::from("/mnt/games"));
        assert!(snapshot.source_needs_attention());
        assert!(!snapshot.is_fresh());
    }

    #[test]
    fn persisted_executable_override_matches_unclassified_path_inventory() {
        let path = PathBuf::from("/home/test/.local/bin/mame");
        assert_eq!(
            executable_override_binding(path.clone()),
            ExactBinding::UnknownExternal { path }
        );
    }
}

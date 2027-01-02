//! Candidate-first Emulator Setup presentation.
//!
//! The candidate list is deliberately projected from core's reviewed launch
//! compatibility table. This keeps setup honest: a GUI card is not created
//! merely because an executable name sounds plausible, and the final adapter
//! preflight remains the authority for launching a particular game.

use archivefs_core::diagnostics::{DoctorCategory, DoctorSeverity, Finding, Measurement};
use archivefs_core::emulator_environment::es_de::{
    self, DiscoveryError, EligibilityBlocker, EsDeEnvironmentReport, ExecutableSearchOutcome,
    ProfileKind,
};
use archivefs_core::launch::{LAUNCH_COMPATIBILITY, LaunchCompatibility};
use eframe::egui;

use crate::emulator_setup_overrides::{
    EmulatorPathOverrides, OverridableEmulator, PickedConfigurationFolder, PickedExecutable,
    classify_picked_configuration_folder, classify_picked_executable,
};
use crate::ui::{components as widgets, theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CandidateState {
    Ready,
    Warnings,
    NeedsSetup,
    Blocked,
    NotChecked,
}

impl CandidateState {
    fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::Warnings => "Warnings",
            Self::NeedsSetup => "Needs setup",
            Self::Blocked => "Blocked",
            Self::NotChecked => "Not checked",
        }
    }

    fn tone(self) -> widgets::StatusTone {
        match self {
            Self::Ready => widgets::StatusTone::Success,
            Self::Warnings => widgets::StatusTone::Warning,
            Self::NeedsSetup | Self::NotChecked => widgets::StatusTone::Pending,
            Self::Blocked => widgets::StatusTone::Blocked,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EmulatorSetupCandidate {
    pub(crate) platform_id: &'static str,
    pub(crate) adapter_id: &'static str,
    pub(crate) name: &'static str,
    pub(crate) state: CandidateState,
    pub(crate) reason: String,
    pub(crate) evidence: Vec<String>,
}

#[derive(Debug, Default)]
pub(crate) struct EmulatorSetupPageState {
    pub(crate) platform_filter: String,
    pub(crate) search: String,
    /// Read-only ES-DE discovery result, cached for the lifetime of this
    /// page state so `show` does not re-probe the filesystem every frame.
    /// Cleared only by constructing a fresh `EmulatorSetupPageState`
    /// (e.g. the "Check emulators" flow does not currently refresh this -
    /// see [`show_frontends`]).
    frontend_report: Option<Result<EsDeEnvironmentReport, DiscoveryError>>,
    /// The most recent invalid-picker rejection, shown inline on the
    /// offending emulator's card until the next pick attempt replaces or
    /// clears it. Never persisted - purely a same-session UI message.
    picker_rejection: Option<(OverridableEmulator, String)>,
    /// Atari800 / Caprice32 program choice (their own setup file).
    native_program: crate::emulator_setup::native_program::NativeProgramState,
}

impl EmulatorSetupPageState {
    /// Shows `message` on `emulator`'s card until the next pick.
    pub(crate) fn reject(&mut self, emulator: OverridableEmulator, message: String) {
        self.picker_rejection = Some((emulator, message));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetroArchSetupStatus {
    NotChecked,
    Checking,
    Ready,
    NeedsSetup,
    Blocked,
}

impl RetroArchSetupStatus {
    fn candidate_state(self) -> CandidateState {
        match self {
            Self::NotChecked | Self::Checking => CandidateState::NotChecked,
            Self::Ready => CandidateState::Ready,
            Self::NeedsSetup => CandidateState::NeedsSetup,
            Self::Blocked => CandidateState::Blocked,
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::NotChecked => "RetroArch profiles have not been checked yet.",
            Self::Checking => "RetroArch profile discovery is in progress.",
            Self::Ready => "An eligible RetroArch profile was discovered.",
            Self::NeedsSetup => "RetroArch needs a usable profile or core folder.",
            Self::Blocked => "RetroArch profile discovery needs attention.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EmulatorSetupAction {
    CheckEmulators,
    /// A validated executable was picked for this adapter - persist it and
    /// recheck. Never carries a path this module has not already validated
    /// with [`classify_picked_executable`].
    SetExecutableOverride(OverridableEmulator, std::path::PathBuf),
    /// A validated configuration folder was picked for this adapter -
    /// persist it and recheck.
    SetConfigurationFolderOverride(OverridableEmulator, std::path::PathBuf),
    /// Remove the executable override and re-run automatic detection.
    ResetExecutableOverride(OverridableEmulator),
    /// Remove the configuration-folder override and re-run automatic
    /// detection.
    ResetConfigurationFolderOverride(OverridableEmulator),
    /// Start the chosen Xenia program once, with no game, so it makes its
    /// own settings folder (a Xenia that has never been started has none).
    StartXeniaOnce(std::path::PathBuf),
}

/// An emulator nothing has looked for yet; its card has the button that does.
const NOT_LOOKED_FOR: &str = "EmuWiz has not looked for it on this computer yet.";
const NOT_FOUND: &str =
    "EmuWiz looked for it on this computer and did not find it. Install it, then look again.";

/// The whole finding is that the emulator is not here: nothing is wrong with
/// an installation.
fn says_not_found(explanation: &str) -> bool {
    [
        " executable/profile was not found",
        " executable was not found",
    ]
    .iter()
    .any(|end| {
        explanation
            .strip_suffix(end)
            .is_some_and(|name| !name.contains([';', '.', '\n']) && name.len() < 40)
    })
}

/// Room for an opened card, so that its buttons are in view too.
const OPENED_CARD_HEIGHT: f32 = 380.0;

pub(crate) fn adapter_name(adapter_id: &str) -> &'static str {
    match adapter_id {
        "amiga_whdload" => "Amiga WHDLoad",
        "amiberry" => "Amiberry",
        "fsuae" => "FS-UAE",
        "duckstation" => "DuckStation",
        "pcsx2" => "PCSX2",
        "ppsspp" => "PPSSPP",
        "rpcs3" => "RPCS3",
        "shadps4" => "shadPS4",
        "vita3k" => "Vita3K",
        "azahar" => "Azahar",
        "xemu" => "xemu",
        "xenia" => "Xenia",
        "dolphin" => "Dolphin",
        "flycast" => "Flycast",
        "melonds" => "melonDS",
        "desmume" => "DeSmuME",
        "hatari" => "Hatari",
        "beebjit" => "beebjit",
        "freej2me" => "FreeJ2ME-Plus",
        "pumpkinos" => "PumpkinOS",
        "ryujinx" => "Ryujinx",
        "mgba" => "mGBA",
        "mesen" => "Mesen 2",
        "snes9x" => "Snes9x",
        "rmg" => "RMG",
        "mame" => "MAME",
        "fbneo" => "FBNeo",
        "cemu" => "Cemu",
        "scummvm" => "ScummVM",
        "sameboy" => "SameBoy",
        "mame_software" => "MAME",
        "dosbox" => "DOSBox",
        "dosbox-staging" => "DOSBox Staging",
        "stella" => "Stella",
        "atari800" => "Atari800",
        "caprice32" => "Caprice32",
        "vice" => "VICE",
        "openmsx" => "openMSX",
        "fuse" => "Fuse",
        "tsugaru" => "Tsugaru",
        "xroar" => "XRoar",
        _ => "Supported emulator",
    }
}

fn finding_for<'a>(findings: &'a [Finding], adapter_id: &str, name: &str) -> Option<&'a Finding> {
    // Doctor states one finding per discovered profile (a native one, a
    // Flatpak one, an AppImage one...). The emulator is as ready as its best
    // profile: a ready profile is never hidden behind another one's warning.
    let mut matching = findings.iter().filter(|finding| {
        matches!(
            finding.category,
            DoctorCategory::Emulators | DoctorCategory::EmulatorProfiles
        ) && [name, adapter_id].iter().any(|needle| {
            finding.title.contains(needle)
                || finding.explanation.contains(needle)
                || finding.evidence.iter().any(|line| line.contains(needle))
        })
    });
    let first = matching.next()?;
    if finding_is_ready(first) {
        return Some(first);
    }
    Some(
        matching
            .find(|finding| finding_is_ready(finding))
            .unwrap_or(first),
    )
}

/// Read the readiness verdict produced by Doctor's existing adapter-specific
/// inspection.  Older findings expressed the same fact in their title; keep
/// that compatibility while preferring the typed measurement so standalone
/// adapters are not dependent on wording chosen for their prose.
fn finding_is_ready(finding: &Finding) -> bool {
    finding.severity == DoctorSeverity::Info
        && (matches!(
            finding.measurements.get("ready"),
            Some(Measurement::Flag(true))
        ) || finding
            .title
            .to_ascii_lowercase()
            .contains("ready to launch"))
}

fn candidate_from_mapping(
    mapping: &LaunchCompatibility,
    adapter_id: &'static str,
    findings: Option<&[Finding]>,
) -> EmulatorSetupCandidate {
    let name = adapter_name(adapter_id);
    if adapter_id == "mame_software" {
        // MAME plays these systems through one of its own machines plus the
        // game as media; the machine's BIOS zip is the player's to supply.
        let machine = archivefs_core::launch::mame_software::SOFTWARE_MACHINES
            .iter()
            .find(|machine| machine.platform == mapping.platform_id);
        let reason = match machine {
            Some(machine) if machine.bios_set.is_empty() => format!(
                "MAME plays this system through its \"{}\" machine. It needs MAME installed and no system ROM.",
                machine.machine
            ),
            Some(machine) => format!(
                "MAME plays this system through its \"{}\" machine. It needs MAME installed and the machine's BIOS zip, \"{}.zip\", which you supply in a MAME ROM folder; EmuWiz does not include it. Opening a game here shows whether anything is still missing.",
                machine.machine, machine.bios_set
            ),
            None => "MAME plays this system through one of its machines. Opening a game here shows whether anything is still missing.".to_string(),
        };
        return EmulatorSetupCandidate {
            platform_id: mapping.platform_id,
            adapter_id,
            name,
            state: CandidateState::NotChecked,
            reason,
            evidence: Vec::new(),
        };
    }
    if adapter_id == "shadps4" {
        return EmulatorSetupCandidate {
            platform_id: mapping.platform_id,
            adapter_id,
            name,
            state: CandidateState::NotChecked,
            reason: "Choose a core executable here, then open a PS4 game's Launch details. The shared AUTO/PREFERRED/FORCED resolver selects its installation/profile; game compatibility remains unverified.".into(),
            evidence: Vec::new(),
        };
    }
    if let Some(reason) = match adapter_id {
        "freej2me" => Some(
            "Plays Java mobile phone games (.jar). Needs Java and your own download of FreeJ2ME-Plus; no firmware. Opening a phone game shows whether anything is still missing.",
        ),
        "pumpkinos" => Some(
            "Plays Palm OS programs (.prc). Needs your own download of PumpkinOS; no Palm ROM. Opening a Palm game shows whether anything is still missing.",
        ),
        _ => None,
    } {
        return EmulatorSetupCandidate {
            platform_id: mapping.platform_id,
            adapter_id,
            name,
            state: CandidateState::NotChecked,
            reason: reason.into(),
            evidence: Vec::new(),
        };
    }
    let Some(findings) = findings else {
        return EmulatorSetupCandidate {
            platform_id: mapping.platform_id,
            adapter_id,
            name,
            state: CandidateState::NotChecked,
            reason: NOT_LOOKED_FOR.to_string(),
            evidence: Vec::new(),
        };
    };
    let Some(finding) = finding_for(findings, adapter_id, name) else {
        return EmulatorSetupCandidate {
            platform_id: mapping.platform_id,
            adapter_id,
            name,
            state: CandidateState::NeedsSetup,
            reason: NOT_FOUND.to_string(),
            evidence: Vec::new(),
        };
    };
    if says_not_found(&finding.explanation) {
        return EmulatorSetupCandidate {
            platform_id: mapping.platform_id,
            adapter_id,
            name,
            state: CandidateState::NeedsSetup,
            reason: NOT_FOUND.to_string(),
            evidence: finding.evidence.clone(),
        };
    }
    let state = if finding.severity.is_blocking() {
        CandidateState::Blocked
    } else if finding.severity == DoctorSeverity::Warning {
        CandidateState::Warnings
    } else if finding_is_ready(finding) {
        CandidateState::Ready
    } else {
        CandidateState::NeedsSetup
    };
    EmulatorSetupCandidate {
        platform_id: mapping.platform_id,
        adapter_id,
        name,
        state,
        reason: finding.explanation.clone(),
        evidence: finding.evidence.clone(),
    }
}

pub(crate) fn build_candidates(
    findings: Option<&[Finding]>,
    retroarch: RetroArchSetupStatus,
    platform_filter: Option<&str>,
    search: &str,
) -> Vec<EmulatorSetupCandidate> {
    let search = search.trim().to_ascii_lowercase();
    let matches_filter = |platform_id: &str| {
        platform_filter.is_none_or(|filter| filter.is_empty() || filter == platform_id)
    };
    let matches_search = |candidate: &EmulatorSetupCandidate| {
        search.is_empty()
            || candidate.name.to_ascii_lowercase().contains(&search)
            || candidate.platform_id.to_ascii_lowercase().contains(&search)
            || archivefs_core::platform::display_name_for(candidate.platform_id)
                .to_ascii_lowercase()
                .contains(&search)
            || candidate.adapter_id.to_ascii_lowercase().contains(&search)
    };
    let mut candidates = Vec::new();
    for mapping in LAUNCH_COMPATIBILITY {
        if !matches_filter(mapping.platform_id) {
            continue;
        }
        for &adapter_id in mapping.standalone_adapters {
            let candidate = candidate_from_mapping(mapping, adapter_id, findings);
            if matches_search(&candidate) {
                candidates.push(candidate);
            }
        }
        if !mapping.retroarch_core_hints.is_empty() {
            let candidate = EmulatorSetupCandidate {
                platform_id: mapping.platform_id,
                adapter_id: "retroarch",
                name: "RetroArch",
                state: retroarch.candidate_state(),
                reason: retroarch.reason().to_string(),
                evidence: mapping
                    .retroarch_core_hints
                    .iter()
                    .map(|hint| format!("Reviewed core candidate: {hint}"))
                    .collect(),
            };
            if matches_search(&candidate) {
                candidates.push(candidate);
            }
        }
    }
    candidates
}

const CANDIDATE_CARD_MIN_WIDTH: f32 = 320.0;
const CANDIDATE_CARD_MAX_WIDTH: f32 = 360.0;
const CANDIDATE_CARD_GAP: f32 = 16.0;
const CANDIDATE_CARD_MAX_COLUMNS: usize = 6;

/// The candidate grid deliberately has a modest maximum card width.  A setup
/// card is explanatory copy rather than a dashboard tile, so stretching it
/// across a very wide desktop makes the page harder to scan and leaves the
/// final row looking accidental.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CandidateGridLayout {
    columns: usize,
    card_width: f32,
    row_width: f32,
}

fn candidate_grid_layout(available_width: f32, candidate_count: usize) -> CandidateGridLayout {
    debug_assert!(candidate_count > 0);

    let available_width = available_width.max(0.0);
    let columns_that_fit = ((available_width + CANDIDATE_CARD_GAP)
        / (CANDIDATE_CARD_MIN_WIDTH + CANDIDATE_CARD_GAP))
        .floor() as usize;
    let columns = columns_that_fit
        .clamp(1, CANDIDATE_CARD_MAX_COLUMNS)
        .min(candidate_count);
    let card_width = ((available_width - CANDIDATE_CARD_GAP * columns.saturating_sub(1) as f32)
        / columns as f32)
        .clamp(0.0, CANDIDATE_CARD_MAX_WIDTH);

    CandidateGridLayout {
        columns,
        card_width,
        row_width: card_width * columns as f32
            + CANDIDATE_CARD_GAP * columns.saturating_sub(1) as f32,
    }
}

/// Native-dialog file filter for an executable pick - no extension
/// restriction (Linux executables commonly carry no extension, e.g.
/// `pcsx2-qt`, or an unusual one, e.g. `.AppImage`), but still a *file*
/// picker, never a folder picker.
fn pick_executable_candidate(
    ui: &egui::Ui,
    emulator: OverridableEmulator,
    start: bool,
) -> Option<std::path::PathBuf> {
    let slot = egui::Id::new(("emulator_exe_pick", format!("{emulator:?}")));
    if start {
        crate::ui::picker::request(
            ui.ctx(),
            slot,
            crate::ui::picker::PickRequest::file("Choose the emulator program", &["*"]),
        );
    }
    crate::ui::picker::take(ui.ctx(), slot)
}

/// A Xenia that has never been started has no settings folder, and EmuWiz
/// does not make one: the person starts Xenia once and it makes its own.
/// Shown only while the standard folder is missing.
fn xenia_first_start_action(
    ui: &mut egui::Ui,
    chosen: &std::path::Path,
) -> Option<EmulatorSetupAction> {
    let data_home = archivefs_core::patch_manager::xenia_data_home_from_environment()?;
    if archivefs_core::patch_manager::standard_xenia_configuration_root(&data_home).is_some() {
        return None;
    }
    ui.label(XENIA_FIRST_START_TEXT);
    widgets::action_button(
        ui,
        "Start Xenia once",
        widgets::ActionStyle::Secondary,
        true,
    )
    .clicked()
    .then(|| EmulatorSetupAction::StartXeniaOnce(chosen.to_path_buf()))
}

pub(crate) const XENIA_FIRST_START_TEXT: &str = "Xenia has not been started on this computer yet, so it has no settings folder. Start it once (it makes the folder itself), close it, then press Check emulators. EmuWiz changes nothing in it.";

fn pick_configuration_folder_candidate(
    ui: &egui::Ui,
    emulator: OverridableEmulator,
    start: bool,
) -> Option<std::path::PathBuf> {
    let slot = egui::Id::new(("emulator_cfg_pick", format!("{emulator:?}")));
    if start {
        crate::ui::picker::request(
            ui.ctx(),
            slot,
            crate::ui::picker::PickRequest::folder("Choose the emulator configuration folder"),
        );
    }
    crate::ui::picker::take(ui.ctx(), slot)
}

/// A compact "Executable"/"Configuration folder" remediation row for one
/// adapter. Renders nothing for a kind [`OverridableEmulator`] does not
/// actually support (never a fake picker), validates a picked path *before*
/// returning an action (never save junk just because a dialog returned a
/// path), and never itself persists anything - the caller (`main.rs`) owns
/// [`EmulatorPathOverrides`] and re-runs the existing Doctor/readiness check
/// after applying whichever action comes back.
fn show_path_override_controls(
    ui: &mut egui::Ui,
    emulator: OverridableEmulator,
    overrides: &EmulatorPathOverrides,
    picker_rejection: &mut Option<(OverridableEmulator, String)>,
) -> Option<EmulatorSetupAction> {
    let mut action = None;
    if emulator.supports_executable_override() {
        ui.add_space(theme::SPACE_XS);
        ui.horizontal_wrapped(|ui| {
            ui.strong("Executable");
            match overrides.executable(emulator) {
                Some(path) => ui.label(egui::RichText::new(path.display().to_string()).small()),
                None => ui.label(
                    egui::RichText::new("Not set - using automatic detection")
                        .small()
                        .color(theme::muted(ui)),
                ),
            };
        });
        ui.horizontal_wrapped(|ui| {
            let choose = widgets::action_button(
                ui,
                "Choose executable…",
                widgets::ActionStyle::Secondary,
                true,
            )
            .clicked();
            if let Some(picked) = pick_executable_candidate(ui, emulator, choose) {
                match classify_picked_executable(&picked) {
                    PickedExecutable::Usable => {
                        // Xenia's program is never found by name, so the
                        // choice itself is checked: a regular file, no link,
                        // a Linux program (ELF or AppImage). It is not run
                        // to find out.
                        let refusal = (emulator == OverridableEmulator::Xenia)
                            .then(|| {
                                archivefs_core::patch_manager::validate_chosen_xenia_executable(
                                    &picked,
                                )
                                .err()
                            })
                            .flatten();
                        match refusal {
                            Some(refusal) => {
                                *picker_rejection = Some((
                                    emulator,
                                    format!("That cannot be used as Xenia: {}.", refusal.detail),
                                ));
                            }
                            None => {
                                *picker_rejection = None;
                                action = Some(EmulatorSetupAction::SetExecutableOverride(
                                    emulator, picked,
                                ));
                            }
                        }
                    }
                    PickedExecutable::NotAFile => {
                        *picker_rejection = Some((
                            emulator,
                            "That is not a file - choose the emulator's executable file itself."
                                .to_string(),
                        ));
                    }
                    PickedExecutable::NotExecutable => {
                        *picker_rejection = Some((
                            emulator,
                            "That file is not marked executable, so EmuWiz cannot launch it."
                                .to_string(),
                        ));
                    }
                }
            }
            if overrides.executable(emulator).is_some()
                && widgets::action_button(
                    ui,
                    "Reset to automatic",
                    widgets::ActionStyle::Quiet,
                    true,
                )
                .clicked()
            {
                *picker_rejection = None;
                action = Some(EmulatorSetupAction::ResetExecutableOverride(emulator));
            }
        });
        if let Some((rejected_emulator, message)) = picker_rejection.as_ref()
            && *rejected_emulator == emulator
        {
            widgets::banner(
                ui,
                "Executable not usable",
                message,
                widgets::StatusTone::Warning,
            );
        }
        if emulator == OverridableEmulator::Xenia
            && let Some(chosen) = overrides.executable(emulator)
            && let Some(first_start) = xenia_first_start_action(ui, chosen)
        {
            action = Some(first_start);
        }
    }
    if emulator.supports_configuration_folder_override() {
        ui.add_space(theme::SPACE_XS);
        ui.horizontal_wrapped(|ui| {
            ui.strong("Configuration folder");
            match overrides.configuration_folder(emulator) {
                Some(path) => ui.label(egui::RichText::new(path.display().to_string()).small()),
                None => ui.label(
                    egui::RichText::new("Not set - using automatic detection")
                        .small()
                        .color(theme::muted(ui)),
                ),
            };
        });
        ui.horizontal_wrapped(|ui| {
            let choose =
                widgets::action_button(ui, "Choose folder…", widgets::ActionStyle::Secondary, true)
                    .clicked();
            if let Some(picked) = pick_configuration_folder_candidate(ui, emulator, choose) {
                match classify_picked_configuration_folder(&picked) {
                    PickedConfigurationFolder::Directory => {
                        action = Some(EmulatorSetupAction::SetConfigurationFolderOverride(
                            emulator, picked,
                        ));
                    }
                    PickedConfigurationFolder::Unusable => {
                        *picker_rejection = Some((
                            emulator,
                            "That is not a folder EmuWiz can read.".to_string(),
                        ));
                    }
                }
            }
            if overrides.configuration_folder(emulator).is_some()
                && widgets::action_button(
                    ui,
                    "Reset to automatic",
                    widgets::ActionStyle::Quiet,
                    true,
                )
                .clicked()
            {
                action = Some(EmulatorSetupAction::ResetConfigurationFolderOverride(
                    emulator,
                ));
            }
        });
    }
    action
}

/// What is wrong with the copy the player saved for this emulator, in the
/// sentence Play uses ("The copy of DuckStation you chose can't be found…"),
/// so this card never reads "not checked" while the saved choice is gone.
/// `None` when nothing is saved, the copy is fine, or the answer is not known
/// yet (the disk is read on a worker, never here).
fn saved_choice_problem(candidate: &EmulatorSetupCandidate) -> Option<String> {
    use crate::emulator_setup::chosen_copy;
    use crate::emulator_setup::program_facts::Facts;
    let choice_id = chosen_copy::choice_id_for(candidate.name, candidate.adapter_id)?;
    let display_name = chosen_copy::display_name_of(candidate.adapter_id)?;
    archivefs_core::emulator_install_choice::get(choice_id)?;
    let Facts::Known(facts) = chosen_copy::copies_known(choice_id, candidate.platform_id) else {
        return None;
    };
    problem_sentence(display_name, facts.as_ref())
}

/// The sentence for one emulator's saved-copy facts; `None` when the copy is fine.
fn problem_sentence(
    display_name: &str,
    facts: &crate::emulator_setup::program_facts::ProgramFacts,
) -> Option<String> {
    use crate::emulator_setup::chosen_copy;
    let crate::emulator_setup::program_facts::ProgramFacts::Copies {
        chosen,
        problem: Some(problem),
        ..
    } = facts
    else {
        return None;
    };
    let chosen = chosen.as_ref().map(|path| path.display().to_string());
    Some(chosen_copy::sentence_here(
        display_name,
        problem,
        chosen.as_deref(),
    ))
}

pub(crate) fn show(
    ui: &mut egui::Ui,
    state: &mut EmulatorSetupPageState,
    findings: Option<&[Finding]>,
    checking: bool,
    retroarch: RetroArchSetupStatus,
    focused_emulator: Option<&str>,
    overrides: &EmulatorPathOverrides,
) -> Option<EmulatorSetupAction> {
    let mut action = None;
    // One emulator's own page: its cards only, so there is nothing to filter.
    let alone = crate::gui_v2::setup_target::is_alone(ui.ctx());
    let simple = crate::simple_mode::active(ui.ctx());
    if simple && !alone {
        ui.heading("Set up emulators");
        ui.label("An emulator is the program that plays your games. Choose a platform, then check which programs are ready. Verification with imported data does not require one.");
    }
    ui.horizontal_wrapped(|ui| {
        if !alone {
            ui.label("Platform");
            egui::ComboBox::from_id_salt("emulator-setup-platform")
                .selected_text(if state.platform_filter.is_empty() {
                    if simple {
                        "Choose a platform"
                    } else {
                        "All platforms"
                    }
                } else {
                    archivefs_core::platform::display_name_for(&state.platform_filter)
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut state.platform_filter,
                        String::new(),
                        if simple {
                            "Choose a platform"
                        } else {
                            "All platforms"
                        },
                    );
                    for mapping in LAUNCH_COMPATIBILITY {
                        ui.selectable_value(
                            &mut state.platform_filter,
                            mapping.platform_id.to_string(),
                            archivefs_core::platform::display_name_for(mapping.platform_id),
                        );
                    }
                });
            ui.label("Search");
            ui.add(
                egui::TextEdit::singleline(&mut state.search)
                    .hint_text("Search emulators…")
                    .desired_width((ui.available_width() - 60.0).clamp(180.0, 360.0)),
            );
        }
        if widgets::action_button(
            ui,
            if checking {
                "Checking…"
            } else {
                "Check Emulators"
            },
            widgets::ActionStyle::Primary,
            !checking,
        )
        .clicked()
        {
            action = Some(EmulatorSetupAction::CheckEmulators);
        }
    });
    ui.add_space(theme::SPACE_MD);

    if simple && !alone && state.platform_filter.is_empty() {
        ui.label("Choose a platform above to see its programs and next steps. Checking reads your setup; it does not install or change anything.");
        return action;
    }

    let mut candidates = build_candidates(
        findings,
        retroarch,
        (!alone && !state.platform_filter.is_empty()).then_some(state.platform_filter.as_str()),
        if alone { "" } else { &state.search },
    );
    if alone {
        candidates.retain(|candidate| {
            !crate::gui_v2::setup_target::hides(ui.ctx(), candidate.adapter_id)
        });
        if candidates.is_empty() {
            return action;
        }
    }
    if candidates.is_empty() {
        widgets::empty_state(
            ui,
            "No emulator candidates match",
            "Try another platform or search, or run the emulator check.",
            None,
        );
        return action;
    }
    // One card per emulator: systems whose card would say exactly the same
    // (same emulator, state and reason) share it, with the systems in one line.
    let mut groups: Vec<(EmulatorSetupCandidate, Vec<&'static str>)> = Vec::new();
    for candidate in candidates {
        match groups.iter_mut().find(|(first, _)| {
            first.adapter_id == candidate.adapter_id
                && first.state == candidate.state
                && first.reason == candidate.reason
        }) {
            Some((_, systems)) => systems.push(candidate.platform_id),
            None => {
                let platform = candidate.platform_id;
                groups.push((candidate, vec![platform]));
            }
        }
    }
    let grid = if simple {
        CandidateGridLayout {
            columns: 1,
            card_width: ui.available_width().min(900.0),
            row_width: ui.available_width().min(900.0),
        }
    } else {
        candidate_grid_layout(ui.available_width(), groups.len())
    };
    // The opened emulator is brought into view once, at its first card: an
    // emulator with a card per system (Amiberry: Amiga, CD32, CDTV) must not
    // end with the view on the last of them.
    let focus_scrolled = std::cell::Cell::new(false);
    for row in groups.chunks(grid.columns) {
        // `ui.horizontal` centres its children on the cross (vertical) axis
        // by default - with cards of differing heights (a "Ready" card's
        // extra "Technical details" line, a longer reason, ...) that made
        // every row look staggered/masonry-like even though the layout
        // below is genuinely row-major (`chunks(grid.columns)`, one row per
        // `ui.horizontal`). Top-aligning the row is the actual fix: shorter
        // cards keep their own natural height, but every card's *top* edge
        // now lines up with the rest of its row.
        // Every card keeps the height of its own content. Making the cards of
        // a row as tall as the tallest one let a single opened card stretch
        // its unrelated neighbours into tall empty boxes (owner's real-use
        // test of dev.10.7), so only the common minimum height is shared.
        let row_height: f32 = 96.0;
        ui.with_layout(egui::Layout::left_to_right(egui::Align::TOP), |ui| {
            // Rows start at the left, including a short last row. The gap
            // between cards is exactly `CANDIDATE_CARD_GAP` (added after each
            // card below): the theme's own item spacing is switched off here,
            // because it was added on top of that gap and pushed the last
            // column past the right edge.
            let card_spacing = ui.spacing().item_spacing.x;
            ui.spacing_mut().item_spacing.x = 0.0;
            for (index, (candidate, systems)) in row.iter().enumerate() {
                ui.allocate_ui_with_layout(
                    egui::vec2(grid.card_width, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        // Inside a card the theme's spacing applies as usual
                        // (name, badge, details); only the row had it off.
                        ui.spacing_mut().item_spacing.x = card_spacing;
                        let focused = focused_emulator.is_some_and(|focus| {
                            focus.eq_ignore_ascii_case(candidate.name)
                                || focus.eq_ignore_ascii_case(candidate.adapter_id)
                        });
                        if focused && !focus_scrolled.replace(true) {
                            ui.scroll_to_rect(
                                egui::Rect::from_min_size(
                                    ui.cursor().min,
                                    egui::vec2(grid.card_width, OPENED_CARD_HEIGHT),
                                ),
                                Some(egui::Align::Center),
                            );
                        }
                        widgets::aligned_card(ui, grid.card_width, row_height, |ui| {
                            ui.scope(|ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(egui::RichText::new(candidate.name).strong());
                                let label = if simple { match candidate.state {
                                    CandidateState::Ready => "Ready",
                                    CandidateState::Warnings | CandidateState::Blocked => "Needs attention",
                                    CandidateState::NeedsSetup | CandidateState::NotChecked => "Needs setup",
                                } } else { candidate.state.label() };
                                if simple { ui.strong(label); }
                                // Its own page says its one status at the top.
                                else if !alone { widgets::status_badge(ui, label, candidate.state.tone()); }
                            });
                            ui.label(
                                egui::RichText::new(
                                    {
                                        let names: Vec<_> = systems
                                            .iter()
                                            .map(|id| archivefs_core::platform::display_name_for(id))
                                            .collect();
                                        match names.len().checked_sub(4) {
                                            Some(more) if more > 0 => {
                                                format!("{} +{more} more", names[..4].join(", "))
                                            }
                                            _ => names.join(", "),
                                        }
                                    },
                                )
                                .color(theme::muted(ui)),
                            );
                            if simple { ui.label("Open Change setup to see what is configured and what to do next. Your games are unchanged."); }
                            egui::CollapsingHeader::new(if simple { "Change setup" } else { "Setup details" })
                                .id_salt(("candidate-setup", candidate.adapter_id, candidate.platform_id, alone))
                                // RetroArch has a card per system; only a
                                // single emulator's few cards start open.
                                .default_open(alone && candidate.adapter_id != "retroarch")
                                .open(focused.then_some(true))
                                .show(ui, |ui| {
                            // The copies above were found, so this check's
                            // "not looked for" would contradict them.
                            let found_above = crate::gui_v2::setup_target::alone_and_found(ui.ctx())
                                && (candidate.reason == NOT_LOOKED_FOR
                                    || candidate.reason == NOT_FOUND);
                            if !found_above {
                                ui.label(&candidate.reason);
                            }
                            let saved_problem = saved_choice_problem(candidate);
                            if let Some(line) = &saved_problem {
                                ui.colored_label(egui::Color32::from_rgb(235, 178, 76), line);
                            }
                            // The sentence above points at this button: the
                            // action is given where the problem is said.
                            let look_again_here = saved_problem.is_some()
                                && candidate.reason != NOT_LOOKED_FOR
                                && candidate.reason != NOT_FOUND;
                            if look_again_here
                                && ui
                                    .add_enabled(
                                        !checking,
                                        egui::Button::new(if checking {
                                            "Looking for it…"
                                        } else {
                                            "Look again"
                                        }),
                                    )
                                    .clicked()
                            {
                                action = Some(EmulatorSetupAction::CheckEmulators);
                            }
                            if !found_above
                                && (candidate.reason == NOT_LOOKED_FOR || candidate.reason == NOT_FOUND)
                                && ui
                                    .add_enabled(
                                        !checking,
                                        egui::Button::new(if checking {
                                            "Looking for it…"
                                        } else if candidate.reason == NOT_FOUND {
                                            "Look again"
                                        } else {
                                            "Look for it now"
                                        }),
                                    )
                                    .clicked()
                            {
                                action = Some(EmulatorSetupAction::CheckEmulators);
                            }
                            if matches!(
                                candidate.state,
                                CandidateState::NotChecked | CandidateState::NeedsSetup
                            ) && let Some(download) =
                                archivefs_core::emulator_download::emulator_download_spec(
                                    candidate.adapter_id,
                                )
                            {
                                ui.hyperlink_to("Official page", download.project_url);
                            }
                            if let Some(emulator) =
                                OverridableEmulator::from_adapter_id(candidate.adapter_id)
                                && let Some(remediation_action) = show_path_override_controls(
                                    ui,
                                    emulator,
                                    overrides,
                                    &mut state.picker_rejection,
                                )
                            {
                                action = Some(remediation_action);
                            }
                            if candidate.adapter_id == "mame" {
                                crate::mame_folders::show(ui);
                            }
                            if let Some(program) =
                                crate::emulator_setup::native_program::NativeProgram::for_adapter(
                                    candidate.adapter_id,
                                )
                            {
                                crate::emulator_setup::native_program::show(
                                    ui,
                                    program,
                                    &mut state.native_program,
                                );
                            }
                            if candidate.state == CandidateState::Ready {
                                ui.label(egui::RichText::new("Eligible evidence was found; final launch checks still run when you play.").small().color(theme::muted(ui)));
                            }
                            if !candidate.evidence.is_empty() {
                                widgets::technical_details(ui, ("emulator-candidate", candidate.adapter_id, candidate.platform_id), |ui| {
                                    for line in &candidate.evidence {
                                        ui.label(line);
                                    }
                                });
                            }
                            });
                            });
                        });
                    },
                );
                if index + 1 < row.len() {
                    ui.add_space(CANDIDATE_CARD_GAP);
                }
            }
        });
        ui.add_space(CANDIDATE_CARD_GAP);
    }

    if !alone {
        ui.add_space(theme::SECTION_GAP);
        show_frontends(ui, state);
    }

    action
}

/// A friendly, non-technical reason ES-DE was found but is not yet ready -
/// covers every [`EligibilityBlocker`] variant explicitly (no wildcard arm)
/// so a new blocker added upstream fails to compile here rather than
/// silently falling back to a generic message.
fn frontend_blocker_reason(blocker: &EligibilityBlocker) -> &'static str {
    match blocker {
        EligibilityBlocker::ExecutableMissing => "the ES-DE executable was not found on your PATH",
        EligibilityBlocker::ExecutableUnsafe => {
            "the ES-DE executable was found, but is not safely usable (not a plain executable file)"
        }
        EligibilityBlocker::ConfigurationRootMissing => {
            "its configuration directory (~/ES-DE) was not found"
        }
        EligibilityBlocker::ConfigurationRootUnsafe => {
            "its configuration directory exists, but is not usable"
        }
        EligibilityBlocker::ConflictingCandidates => {
            "more than one ES-DE install was found pointing at the same configuration, so \
             EmuWiz will not guess which one to use"
        }
    }
}

/// Frontends (currently just ES-DE) are not emulators - they organize and
/// launch games across many emulators - so they are deliberately kept out
/// of the `LAUNCH_COMPATIBILITY`-driven candidate grid above and shown in
/// their own small, clearly-labelled subsection instead. See "ES-DE
/// INTEGRATION VISIBILITY + SETUP FIX V1": this reads
/// `archivefs_core::emulator_environment::es_de` (already-mature,
/// read-only discovery used elsewhere by the Playing Library "Publish to
/// ES-DE" flow) and projects it here for the first time - it performs no
/// writes and does not modify any ES-DE configuration.
fn show_frontends(ui: &mut egui::Ui, state: &mut EmulatorSetupPageState) {
    if state.frontend_report.is_none() {
        state.frontend_report = Some(es_de::discover_es_de_environment_default());
    }

    widgets::section_header(
        ui,
        "Frontends",
        Some(
            "Frontends like ES-DE organize and launch games across many emulators. They are \
             set up separately from the individual emulators above.",
        ),
    );

    widgets::card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("ES-DE").strong());
            ui.label(egui::RichText::new("Frontend").color(theme::muted(ui)));
        });

        match state
            .frontend_report
            .as_ref()
            .expect("populated immediately above")
        {
            Err(err) => {
                widgets::status_badge(ui, "Not detected", widgets::StatusTone::Pending);
                ui.label(format!("EmuWiz could not check for ES-DE: {err}"));
            }
            Ok(report) => {
                let native = report
                    .profiles
                    .iter()
                    .find(|profile| profile.profile_kind == ProfileKind::Native);
                // A `Native` profile is always produced by discovery (it
                // reflects the documented default `~/ES-DE` home whether or
                // not anything is actually there), so `None` here is a
                // defensive fallback rather than a reachable state today -
                // "detected" is judged by whether the `es-de` executable
                // itself was actually found, not by that profile's mere
                // existence.
                let not_installed = native.is_none_or(|profile| {
                    profile.executable.outcome != ExecutableSearchOutcome::Found
                });
                if not_installed {
                    widgets::status_badge(ui, "Not detected", widgets::StatusTone::Pending);
                    ui.label(
                        "ES-DE was not found. Install it and EmuWiz will detect it here \
                         automatically - nothing is required from you now.",
                    );
                } else {
                    match native.expect("not_installed is false only when native is Some") {
                        profile if profile.eligible => {
                            widgets::status_badge(ui, "Detected", widgets::StatusTone::Success);
                            ui.label("ES-DE is installed.");
                            ui.label(format!(
                                "ROM library home: {}",
                                profile.home_directory.path.display
                            ));
                            ui.label(format!(
                                "EmuWiz found {} configured system{}.",
                                profile.systems.len(),
                                if profile.systems.len() == 1 { "" } else { "s" }
                            ));
                            if profile.systems_may_be_incomplete {
                                ui.label(
                                    egui::RichText::new(
                                        "EmuWiz could not read ES-DE's full bundled systems list, \
                                     so this count may be incomplete.",
                                    )
                                    .small()
                                    .color(theme::muted(ui)),
                                );
                            }
                            ui.label(
                            egui::RichText::new(
                                "Per-system emulator and BIOS readiness is not checked here yet \
                                 - use Playing Library's \"Publish to ES-DE\" flow to review and \
                                 publish games.",
                            )
                            .small()
                            .color(theme::muted(ui)),
                        );
                        }
                        profile => {
                            widgets::status_badge(ui, "Needs setup", widgets::StatusTone::Warning);
                            ui.label("ES-DE was found, but is not ready yet:");
                            for blocker in &profile.blockers {
                                ui.label(format!("• {}", frontend_blocker_reason(blocker)));
                            }
                        }
                    }
                }

                widgets::technical_details(ui, ("frontend-esde", "es-de", "status"), |ui| {
                    ui.label(format!("Discovery complete: {}", report.discovery_complete));
                    for profile in &report.profiles {
                        ui.label(format!(
                            "Profile {:?} ({:?}): eligible={}",
                            profile.profile_kind, profile.provenance, profile.eligible
                        ));
                        ui.label(format!(
                            "  executable: {:?} via {:?}",
                            profile.executable.outcome, profile.executable.provenance
                        ));
                        ui.label(format!(
                            "  home directory probe: {:?}",
                            profile.home_directory.probe
                        ));
                        for finding in &profile.systems_files {
                            ui.label(format!(
                                "  systems file [{:?}] {}: {:?}",
                                finding.role, finding.path.display, finding.read
                            ));
                        }
                    }
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::emulator_environment::HostReadOnlyFilesystem;

    #[test]
    fn a_gone_saved_copy_is_said_on_the_setup_card_in_plays_words() {
        use crate::emulator_setup::program_facts::ProgramFacts;
        use archivefs_core::emulator_install_choice::ChosenCopyProblem;
        let gone = ProgramFacts::Copies {
            chosen: Some("/apps/DuckStation/duck.AppImage".into()),
            problem: Some(ChosenCopyProblem::Gone),
            others: vec![],
        };
        let said = problem_sentence("DuckStation", &gone).expect("a sentence");
        assert!(
            said.contains("DuckStation you chose can't be found"),
            "{said}"
        );
        assert!(said.contains("/apps/DuckStation/duck.AppImage"), "{said}");
        let fine = ProgramFacts::Copies {
            chosen: None,
            problem: None,
            others: vec![],
        };
        assert_eq!(problem_sentence("DuckStation", &fine), None);
    }

    #[test]
    fn the_setup_card_never_sends_the_player_to_the_page_they_are_on() {
        use crate::emulator_setup::program_facts::ProgramFacts;
        use archivefs_core::emulator_install_choice::ChosenCopyProblem;
        for problem in [ChosenCopyProblem::NotReady, ChosenCopyProblem::Gone] {
            let facts = ProgramFacts::Copies {
                chosen: None,
                problem: Some(problem),
                others: vec![],
            };
            let said = problem_sentence("xemu", &facts).expect("a sentence");
            assert!(!said.contains("Emulator Setup"), "{said}");
        }
        let not_ready = ProgramFacts::Copies {
            chosen: None,
            problem: Some(ChosenCopyProblem::NotReady),
            others: vec![],
        };
        let said = problem_sentence("xemu", &not_ready).expect("a sentence");
        assert!(said.contains("press Look again on this card"), "{said}");
    }

    fn finding(name: &str, severity: DoctorSeverity, title: &str) -> Finding {
        Finding {
            id: format!("test.{name}"),
            category: DoctorCategory::EmulatorProfiles,
            subsystem: archivefs_core::diagnostics::DoctorSubsystem::EmulatorProfiles,
            severity,
            title: title.to_string(),
            explanation: format!("Evidence for {name}"),
            why_it_matters: None,
            next_step: None,
            evidence: vec![format!("{name} executable")],
            affected: None,
            recovery: None,
            repair: None,
            measurements: std::collections::BTreeMap::new(),
        }
    }

    /// An emulator that is simply not here is "Needs setup" with a way on,
    /// not a warning in the checker's own words; a real finding is kept.
    #[test]
    fn an_emulator_that_was_not_found_says_so_plainly() {
        let state_and_reason = |explanation: &str| {
            let mut cemu = finding("Cemu", DoctorSeverity::Warning, "Cemu readiness");
            cemu.explanation = explanation.to_string();
            build_candidates(Some(&[cemu]), RetroArchSetupStatus::NotChecked, None, "")
                .into_iter()
                .find(|c| c.adapter_id == "cemu")
                .map(|c| (c.state, c.reason))
                .expect("the Cemu card")
        };
        assert_eq!(
            state_and_reason("Cemu executable/profile was not found"),
            (CandidateState::NeedsSetup, NOT_FOUND.to_string())
        );
        let other = "Cemu MLC is missing; its executable was not found";
        assert_eq!(
            state_and_reason(other),
            (CandidateState::Warnings, other.to_string())
        );
    }

    /// One finding per profile: a ready Flatpak profile must not be hidden
    /// behind the warning of an empty native profile listed before it.
    #[test]
    fn an_emulator_with_one_ready_profile_is_ready_whatever_the_others_say() {
        let mut empty = finding(
            "PPSSPP",
            DoctorSeverity::Warning,
            "PPSSPP is not ready to launch",
        );
        empty.explanation = "PPSSPP cannot launch a game yet: no PPSSPP program was found.".into();
        let mut ready = finding("PPSSPP", DoctorSeverity::Info, "PPSSPP is ready to launch");
        ready
            .measurements
            .insert("ready".into(), Measurement::Flag(true));
        let state_of = |findings: &[Finding]| {
            build_candidates(Some(findings), RetroArchSetupStatus::NotChecked, None, "")
                .into_iter()
                .find(|c| c.adapter_id == "ppsspp")
                .map(|c| c.state)
                .expect("the PPSSPP card")
        };
        assert_eq!(
            state_of(&[empty.clone(), ready.clone()]),
            CandidateState::Ready
        );
        assert_eq!(state_of(&[ready, empty.clone()]), CandidateState::Ready);
        assert_eq!(state_of(&[empty]), CandidateState::Warnings);
    }

    #[test]
    fn multiple_arcade_and_amiga_candidates_remain_separate() {
        let candidates = build_candidates(None, RetroArchSetupStatus::NotChecked, None, "");
        assert!(
            candidates
                .iter()
                .any(|c| c.platform_id == "Arcade" && c.adapter_id == "mame")
        );
        assert!(
            candidates
                .iter()
                .any(|c| c.platform_id == "Arcade" && c.adapter_id == "fbneo")
        );
        assert!(
            candidates
                .iter()
                .any(|c| c.platform_id == "Amiga" && c.adapter_id == "amiberry")
        );
        assert!(
            candidates
                .iter()
                .any(|c| c.platform_id == "Amiga" && c.adapter_id == "fsuae")
        );
    }

    #[test]
    fn ps4_setup_uses_shared_registration_and_does_not_claim_compatibility() {
        let candidates = build_candidates(None, RetroArchSetupStatus::NotChecked, None, "");
        let candidate = candidates
            .iter()
            .find(|candidate| candidate.platform_id == "PS4" && candidate.adapter_id == "shadps4")
            .unwrap();
        assert_eq!(candidate.name, "shadPS4");
        assert_eq!(candidate.state, CandidateState::NotChecked);
        assert!(candidate.reason.contains("AUTO/PREFERRED/FORCED"));
        assert!(
            candidate
                .reason
                .contains("compatibility remains unverified")
        );
        assert!(OverridableEmulator::ShadPs4.supports_executable_override());
        assert!(!OverridableEmulator::ShadPs4.supports_configuration_folder_override());
    }

    #[test]
    fn native_game_boy_candidates_include_sameboy_from_shared_registration() {
        let candidates = build_candidates(None, RetroArchSetupStatus::NotChecked, None, "");
        assert!(
            candidates
                .iter()
                .any(|c| c.platform_id == "Game Boy" && c.adapter_id == "mgba")
        );
        let sameboy = candidates
            .iter()
            .find(|c| c.platform_id == "Game Boy" && c.adapter_id == "sameboy")
            .expect("Game Boy SameBoy candidate");
        assert_eq!(sameboy.name, "SameBoy");
        assert!(
            candidates
                .iter()
                .any(|c| c.platform_id == "Game Boy Color" && c.adapter_id == "sameboy")
        );
        assert_eq!(
            candidates
                .iter()
                .filter(|c| c.platform_id == "Game Boy" && c.adapter_id == "sameboy")
                .count(),
            1,
            "SameBoy is derived once from the shared compatibility registration"
        );
        assert!(
            candidates
                .iter()
                .any(|c| c.platform_id == "Game Boy" && c.adapter_id == "mesen")
        );
        assert!(
            candidates
                .iter()
                .any(|c| c.platform_id == "Game Boy Color" && c.adapter_id == "mesen")
        );
    }

    #[test]
    fn snes9x_and_retroarch_are_distinct_snes_candidates_with_no_auto_winner() {
        let candidates = build_candidates(None, RetroArchSetupStatus::NotChecked, Some("SNES"), "");
        let snes9x = candidates
            .iter()
            .find(|c| c.platform_id == "SNES" && c.adapter_id == "snes9x")
            .expect("standalone Snes9x candidate");
        let retroarch = candidates
            .iter()
            .find(|c| c.platform_id == "SNES" && c.adapter_id == "retroarch")
            .expect("RetroArch candidate");
        // Two separate rows, neither collapsed into the other and neither
        // marked as the chosen one.
        assert_eq!(snes9x.name, "Snes9x");
        assert_eq!(retroarch.name, "RetroArch");
        assert_ne!(snes9x.adapter_id, retroarch.adapter_id);
    }

    #[test]
    fn rmg_candidate_uses_its_own_name_not_the_generic_fallback() {
        // Regression: `adapter_name()` had no `"rmg"` arm, so the N64 RMG row
        // rendered the generic "Supported emulator" fallback instead of "RMG".
        let candidates = build_candidates(None, RetroArchSetupStatus::NotChecked, Some("N64"), "");
        let rmg = candidates
            .iter()
            .find(|c| c.platform_id == "N64" && c.adapter_id == "rmg")
            .expect("standalone RMG candidate for N64");
        assert_eq!(rmg.name, "RMG");
        assert_ne!(rmg.name, "Supported emulator");
    }

    #[test]
    fn mame_software_systems_are_named_mame_and_say_what_the_player_supplies() {
        for (platform, machine) in [
            ("Acorn Archimedes", "aa310"),
            ("Acorn Electron", "electron"),
            ("CasioLoopy", "casloopy"),
            ("Apple IIGS", "apple2gs"),
            ("Sega Beena", "beena"),
        ] {
            let candidates =
                build_candidates(None, RetroArchSetupStatus::NotChecked, Some(platform), "");
            let card = candidates
                .iter()
                .find(|c| c.adapter_id == "mame_software")
                .unwrap_or_else(|| panic!("{platform}: no MAME card"));
            assert_eq!(card.name, "MAME", "{platform}");
            assert!(
                card.reason.contains(&format!("\"{machine}\" machine"))
                    && card.reason.contains(&format!("{machine}.zip"))
                    && card.reason.contains("you supply"),
                "{platform}: {}",
                card.reason
            );
        }
        // No card of any system falls back to the generic name.
        for candidate in build_candidates(None, RetroArchSetupStatus::NotChecked, None, "") {
            assert_ne!(
                candidate.name, "Supported emulator",
                "{} / {}",
                candidate.platform_id, candidate.adapter_id
            );
        }
    }

    #[test]
    fn systems_are_shown_and_searched_by_the_name_people_write() {
        use archivefs_core::platform::display_name_for;
        assert_eq!(display_name_for("WiiU"), "Nintendo Wii U");
        assert_eq!(display_name_for("CasioLoopy"), "Casio Loopy");
        // A search for the written name finds the card whose stored id differs.
        let found = build_candidates(None, RetroArchSetupStatus::NotChecked, None, "wii u");
        assert!(
            found
                .iter()
                .any(|c| c.platform_id == "WiiU" && c.adapter_id == "cemu"),
            "searching the written name finds the Wii U card"
        );
    }

    #[test]
    fn dosbox_staging_candidate_uses_canonical_name() {
        let candidates = build_candidates(None, RetroArchSetupStatus::NotChecked, Some("DOS"), "");
        let dosbox = candidates
            .iter()
            .find(|candidate| {
                candidate.platform_id == "DOS" && candidate.adapter_id == "dosbox-staging"
            })
            .expect("DOSBox Staging candidate for DOS");
        assert_eq!(dosbox.name, "DOSBox Staging");
        assert_eq!(dosbox.state, CandidateState::NotChecked);
    }

    #[test]
    fn atari2600_stella_and_retroarch_candidates_coexist_with_no_automatic_winner() {
        let candidates = build_candidates(None, RetroArchSetupStatus::NotChecked, None, "");
        assert!(
            candidates
                .iter()
                .any(|c| c.platform_id == "Atari2600" && c.adapter_id == "stella"),
        );
        assert!(
            candidates
                .iter()
                .any(|c| c.platform_id == "Atari2600" && c.adapter_id == "retroarch"),
        );
        assert_eq!(
            candidates
                .iter()
                .filter(|c| c.platform_id == "Atari2600")
                .count(),
            2,
            "Stella and RetroArch must both surface as separate candidates, never merged"
        );
        assert_eq!(
            candidates
                .iter()
                .find(|c| c.platform_id == "Atari2600" && c.adapter_id == "stella")
                .map(|c| c.name),
            Some("Stella")
        );
    }

    #[test]
    fn c64_vice_and_retroarch_candidates_coexist_with_no_automatic_winner() {
        let candidates = build_candidates(None, RetroArchSetupStatus::NotChecked, None, "");
        assert!(
            candidates
                .iter()
                .any(|c| c.platform_id == "Commodore 64" && c.adapter_id == "vice"),
        );
        assert!(
            candidates
                .iter()
                .any(|c| c.platform_id == "Commodore 64" && c.adapter_id == "retroarch"),
        );
        assert_eq!(
            candidates
                .iter()
                .filter(|c| c.platform_id == "Commodore 64")
                .count(),
            2,
            "VICE and RetroArch must both surface as separate candidates, never merged"
        );
        assert_eq!(
            candidates
                .iter()
                .find(|c| c.platform_id == "Commodore 64" && c.adapter_id == "vice")
                .map(|c| c.name),
            Some("VICE")
        );
    }

    #[test]
    fn state_projection_is_conservative_and_explains_missing_installation() {
        let findings = vec![finding(
            "Dolphin",
            DoctorSeverity::Info,
            "Dolphin ready to launch",
        )];
        let candidates = build_candidates(
            Some(&findings),
            RetroArchSetupStatus::NotChecked,
            Some("GameCube"),
            "",
        );
        assert_eq!(candidates[0].state, CandidateState::Ready);
        let missing = candidates
            .iter()
            .find(|c| c.adapter_id == "dolphin")
            .unwrap();
        assert!(missing.reason.contains("Evidence"));
    }

    #[test]
    fn typed_ready_measurement_promotes_standalone_without_title_wording() {
        let mut ready = finding("PPSSPP", DoctorSeverity::Info, "PPSSPP profile inspected");
        ready
            .measurements
            .insert("ready".to_string(), Measurement::Flag(true));
        let candidates = build_candidates(
            Some(&[ready]),
            RetroArchSetupStatus::NotChecked,
            Some("PSP"),
            "",
        );
        let ppsspp = candidates
            .iter()
            .find(|candidate| candidate.adapter_id == "ppsspp")
            .expect("PPSSPP candidate");
        assert_eq!(ppsspp.state, CandidateState::Ready);
    }

    #[test]
    fn warnings_and_blockers_are_not_promoted_to_ready() {
        let findings = vec![
            finding("MAME", DoctorSeverity::Warning, "MAME setup warning"),
            finding("FBNeo", DoctorSeverity::Error, "FBNeo blocked"),
        ];
        let candidates = build_candidates(
            Some(&findings),
            RetroArchSetupStatus::NotChecked,
            Some("Arcade"),
            "",
        );
        assert_eq!(
            candidates
                .iter()
                .find(|c| c.adapter_id == "mame")
                .unwrap()
                .state,
            CandidateState::Warnings
        );
        assert_eq!(
            candidates
                .iter()
                .find(|c| c.adapter_id == "fbneo")
                .unwrap()
                .state,
            CandidateState::Blocked
        );
    }

    #[test]
    fn isolation_and_filtering_are_deterministic() {
        let vita = build_candidates(
            None,
            RetroArchSetupStatus::NotChecked,
            Some("PlayStation Vita"),
            "",
        );
        assert!(
            vita.iter()
                .all(|candidate| candidate.adapter_id == "vita3k")
        );
        let azahar = build_candidates(
            None,
            RetroArchSetupStatus::NotChecked,
            Some("Nintendo 3DS"),
            "azahar",
        );
        assert_eq!(azahar.len(), 1);
    }

    #[test]
    fn candidate_grid_is_responsive_without_stretching_cards() {
        let narrow = candidate_grid_layout(600.0, 12);
        assert_eq!(narrow.columns, 1);
        assert!(narrow.row_width <= 600.0);

        let compact_desktop = candidate_grid_layout(1_024.0, 12);
        assert_eq!(compact_desktop.columns, 3);
        assert!(compact_desktop.row_width <= 1_024.0);

        let desktop = candidate_grid_layout(1_100.0, 12);
        assert_eq!(desktop.columns, 3);
        assert!(desktop.card_width <= CANDIDATE_CARD_MAX_WIDTH);
        assert!(desktop.row_width <= 1_100.0);

        let wide_desktop = candidate_grid_layout(1_440.0, 12);
        assert_eq!(wide_desktop.columns, 4);
        assert!(
            (CANDIDATE_CARD_MIN_WIDTH..=CANDIDATE_CARD_MAX_WIDTH)
                .contains(&wide_desktop.card_width)
        );
        // Four cards that fill the width exactly are within it, not past it.
        assert!(wide_desktop.row_width <= 1_440.0);

        let wide = candidate_grid_layout(1_920.0, 12);
        assert_eq!(wide.columns, 5);
        assert_eq!(wide.card_width, CANDIDATE_CARD_MAX_WIDTH);
        assert!(wide.row_width < 1_920.0);
    }

    #[test]
    fn candidate_grid_keeps_small_result_sets_compact_and_overflow_free() {
        let single = candidate_grid_layout(1_920.0, 1);
        assert_eq!(single.columns, 1);
        assert_eq!(single.card_width, CANDIDATE_CARD_MAX_WIDTH);
        assert!(single.row_width <= 1_920.0);

        let pair = candidate_grid_layout(1_440.0, 2);
        assert_eq!(pair.columns, 2);
        assert_eq!(pair.card_width, CANDIDATE_CARD_MAX_WIDTH);
        assert!(pair.row_width <= 1_440.0);
    }

    // --- physical row layout (PHYSICAL RUNTIME UX REPAIR V2) ---------------
    //
    // The real regression: `ui.horizontal` centres its children on the
    // cross (vertical) axis by default. VICE's card (no extra evidence
    // line) and RetroArch's "Ready" card (an extra "Technical details"
    // line) have different natural heights, so the same genuinely
    // row-major layout (`chunks(grid.columns)`, one `ui.horizontal`/row)
    // rendered the shorter card's top edge lower than the taller card's -
    // looking exactly like an accidental masonry layout even though no
    // masonry algorithm was ever in play.

    fn text_top_y(output: &egui::FullOutput, needle: &str) -> Option<f32> {
        fn walk(shape: &egui::Shape, needle: &str) -> Option<f32> {
            match shape {
                egui::Shape::Text(text) if text.galley.text() == needle => Some(text.pos.y),
                egui::Shape::Vec(nested) => nested.iter().find_map(|s| walk(s, needle)),
                _ => None,
            }
        }
        output
            .shapes
            .iter()
            .find_map(|clipped| walk(&clipped.shape, needle))
    }

    #[test]
    fn candidate_rows_top_align_cards_of_different_heights() {
        let context = egui::Context::default();
        let mut state = EmulatorSetupPageState {
            platform_filter: "Commodore 64".to_string(),
            search: String::new(),
            ..Default::default()
        };
        let output = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(700.0, 900.0),
                )),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    let _ = show(
                        ui,
                        &mut state,
                        None,
                        false,
                        RetroArchSetupStatus::Ready,
                        None,
                        &EmulatorPathOverrides::default(),
                    );
                });
            },
        );
        let vice_top = text_top_y(&output, "VICE").expect("VICE card must render");
        let retroarch_top = text_top_y(&output, "RetroArch").expect("RetroArch card must render");
        assert!(
            (vice_top - retroarch_top).abs() < 2.0,
            "cards in the same row must have aligned top edges: VICE at {vice_top}, \
             RetroArch at {retroarch_top}"
        );
    }

    /// Every drawn card frame (rounded, filled, stroked, as tall as a card)
    /// on a page of the given width, after two frames so the equal row
    /// heights, measured on the first, have been applied.
    fn drawn_cards(width: f32) -> Vec<egui::Rect> {
        fn walk(shape: &egui::Shape, found: &mut Vec<egui::Rect>) {
            match shape {
                egui::Shape::Rect(rect)
                    if rect.corner_radius == egui::CornerRadius::same(8)
                        && rect.fill != egui::Color32::TRANSPARENT
                        && rect.stroke.width > 0.0
                        && rect.rect.height() >= 90.0
                        && rect.rect.width() >= 200.0
                        // The full-width "Frontends" box below the grid is
                        // not one of the cards.
                        && rect.rect.width() <= CANDIDATE_CARD_MAX_WIDTH + 1.0 =>
                {
                    found.push(rect.rect);
                }
                egui::Shape::Vec(nested) => nested.iter().for_each(|s| walk(s, found)),
                _ => {}
            }
        }
        let context = egui::Context::default();
        let mut state = EmulatorSetupPageState::default();
        let mut found = Vec::new();
        for _ in 0..2 {
            found.clear();
            let output = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 4_000.0),
                    )),
                    ..Default::default()
                },
                |context| {
                    egui::CentralPanel::default().show(context, |ui| {
                        let _ = show(
                            ui,
                            &mut state,
                            None,
                            false,
                            RetroArchSetupStatus::Ready,
                            None,
                            &EmulatorPathOverrides::default(),
                        );
                    });
                },
            );
            for clipped in &output.shapes {
                walk(&clipped.shape, &mut found);
            }
        }
        found
    }

    #[test]
    fn cards_stay_inside_the_window_start_at_the_left_and_match_heights_per_row() {
        for width in [1_280.0_f32, 1_366.0, 1_920.0] {
            let cards = drawn_cards(width);
            assert!(
                cards.len() >= 6,
                "{width}: only {} cards drawn",
                cards.len()
            );
            // Group by the row each card's top edge belongs to.
            let mut rows: Vec<Vec<egui::Rect>> = Vec::new();
            for card in &cards {
                match rows.last_mut() {
                    Some(row) if (row[0].min.y - card.min.y).abs() < 1.0 => row.push(*card),
                    _ => rows.push(vec![*card]),
                }
            }
            let left = rows[0][0].min.x;
            let columns = rows[0].len();
            for (number, row) in rows.iter().enumerate() {
                for card in row {
                    assert!(
                        card.max.x <= width,
                        "{width}: row {number} card ends at {} past the right edge",
                        card.max.x
                    );
                }
                for pair in row.windows(2) {
                    assert!(
                        pair[1].min.x >= pair[0].max.x,
                        "{width}: row {number} cards overlap"
                    );
                }
                assert!(
                    (row[0].min.x - left).abs() < 1.0,
                    "{width}: row {number} does not start at the left"
                );
                for card in row {
                    assert!(
                        (card.height() - row[0].height()).abs() < 1.0,
                        "{width}: row {number} cards differ in height"
                    );
                }
                if number + 1 < rows.len() {
                    assert_eq!(row.len(), columns, "{width}: row {number} is not full");
                } else {
                    assert!(
                        row.len() <= columns,
                        "{width}: last row is wider than the rest"
                    );
                }
            }
            // As many columns as really fit: what is left after the last
            // column is less than one more card and its gap.
            let spare = width - rows[0].last().unwrap().max.x;
            assert!(
                spare < CANDIDATE_CARD_MIN_WIDTH + CANDIDATE_CARD_GAP + left,
                "{width}: room for another column was left unused (spare {spare})"
            );
        }
    }

    // --- ES-DE frontend visibility (ES-DE INTEGRATION VISIBILITY + SETUP V1) ---
    //
    // These tests never touch the real ES-DE discovery machinery's default
    // (`discover_es_de_environment_default`, which reads real process
    // `$HOME`/`$PATH`) - each builds its own bounded temp fixture and an
    // explicit `DiscoveryEnvironment`, exactly mirroring the pattern already
    // used by `playing_library_page.rs`'s own ES-DE tests, so results never
    // depend on whatever is actually installed on the machine running the
    // test.

    struct EsDeFixture {
        root: std::path::PathBuf,
    }

    impl EsDeFixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "archivefs-gui-esde-setup-{name}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        /// The directory ES-DE discovery actually probes for the `Native`
        /// profile - `<HOME>/ES-DE`, not `HOME` itself (see
        /// `discover_es_de_environment`'s `home_dir.join("ES-DE")`).
        fn es_de_home(&self) -> std::path::PathBuf {
            self.root.join("ES-DE")
        }

        fn env(&self) -> es_de::DiscoveryEnvironment {
            es_de::DiscoveryEnvironment {
                home: Some(self.root.clone().into_os_string()),
                path: None,
                explicit_bundled_systems_files: Vec::new(),
                appimage_search_roots: Vec::new(),
                explicit_root: None,
                explicit_appimages: Vec::new(),
                explicit_portables: Vec::new(),
            }
        }

        fn snapshot(&self) -> Vec<std::path::PathBuf> {
            fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
                let Ok(entries) = std::fs::read_dir(dir) else {
                    return;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        walk(&path, out);
                    } else {
                        out.push(path);
                    }
                }
            }
            let mut out = Vec::new();
            walk(&self.root, &mut out);
            out.sort();
            out
        }
    }

    impl Drop for EsDeFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn render_frontends(state: &mut EmulatorSetupPageState) -> egui::FullOutput {
        let context = egui::Context::default();
        context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 900.0),
                )),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    show_frontends(ui, state);
                });
            },
        )
    }

    fn output_contains(output: &egui::FullOutput, needle: &str) -> bool {
        fn walk(shape: &egui::Shape, needle: &str) -> bool {
            match shape {
                egui::Shape::Text(text) => text.galley.text().contains(needle),
                egui::Shape::Vec(nested) => nested.iter().any(|s| walk(s, needle)),
                _ => false,
            }
        }
        output
            .shapes
            .iter()
            .any(|clipped| walk(&clipped.shape, needle))
    }

    // --- Remediation controls (per-emulator executable/configuration-folder
    // overrides) ---------------------------------------------------------

    fn render_override_controls(
        emulator: OverridableEmulator,
        overrides: &EmulatorPathOverrides,
        picker_rejection: &mut Option<(OverridableEmulator, String)>,
        screen: egui::Vec2,
    ) -> egui::FullOutput {
        let context = egui::Context::default();
        context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen)),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    let _ = show_path_override_controls(ui, emulator, overrides, picker_rejection);
                });
            },
        )
    }

    /// The executable picker appears only for an adapter that actually
    /// supports it.
    #[test]
    fn executable_picker_appears_only_when_supported() {
        let overrides = EmulatorPathOverrides::default();
        let mut rejection = None;
        let with_executable = render_override_controls(
            OverridableEmulator::Pcsx2,
            &overrides,
            &mut rejection,
            egui::vec2(1024.0, 600.0),
        );
        assert!(output_contains(&with_executable, "Choose executable…"));

        let without_executable = render_override_controls(
            OverridableEmulator::Dolphin,
            &overrides,
            &mut rejection,
            egui::vec2(1024.0, 600.0),
        );
        assert!(!output_contains(&without_executable, "Choose executable…"));
    }

    /// The configuration-folder picker appears only for an adapter that
    /// actually supports it.
    #[test]
    fn config_folder_picker_appears_only_when_supported() {
        let overrides = EmulatorPathOverrides::default();
        let mut rejection = None;
        let with_folder = render_override_controls(
            OverridableEmulator::Dolphin,
            &overrides,
            &mut rejection,
            egui::vec2(1024.0, 600.0),
        );
        assert!(output_contains(&with_folder, "Choose folder…"));

        let without_folder = render_override_controls(
            OverridableEmulator::Pcsx2,
            &overrides,
            &mut rejection,
            egui::vec2(1024.0, 600.0),
        );
        assert!(!output_contains(&without_folder, "Choose folder…"));
    }

    /// An adapter this pass does not cover (ScummVM, RetroArch - which keeps
    /// its own dedicated core-folder card) never gets a fake picker:
    /// `OverridableEmulator::from_adapter_id` is the only gate `show`
    /// consults before calling `show_path_override_controls` at all.
    #[test]
    fn unsupported_adapter_never_maps_to_an_overridable_emulator() {
        assert_eq!(OverridableEmulator::from_adapter_id("scummvm"), None);
        assert_eq!(OverridableEmulator::from_adapter_id("retroarch"), None);
        assert_eq!(
            OverridableEmulator::from_adapter_id("rpcs3"),
            Some(OverridableEmulator::Rpcs3)
        );
    }

    /// A set override shows its path and a "Reset to automatic" action; an
    /// unset one shows neither the path nor the reset action.
    #[test]
    fn override_path_and_reset_action_reflect_real_state() {
        let mut overrides = EmulatorPathOverrides::default();
        let mut rejection = None;
        let unset = render_override_controls(
            OverridableEmulator::Pcsx2,
            &overrides,
            &mut rejection,
            egui::vec2(1024.0, 600.0),
        );
        assert!(output_contains(
            &unset,
            "Not set - using automatic detection"
        ));
        assert!(!output_contains(&unset, "Reset to automatic"));

        overrides.pcsx2_executable = Some(std::path::PathBuf::from("/opt/PCSX2/pcsx2-qt"));
        let set = render_override_controls(
            OverridableEmulator::Pcsx2,
            &overrides,
            &mut rejection,
            egui::vec2(1024.0, 600.0),
        );
        assert!(output_contains(&set, "/opt/PCSX2/pcsx2-qt"));
        assert!(output_contains(&set, "Reset to automatic"));
    }

    /// An invalid executable pick is reported inline, never silently saved -
    /// this exercises the exact rejection path `classify_picked_executable`
    /// feeds.
    #[test]
    fn invalid_executable_rejection_is_shown_only_on_the_offending_card() {
        let overrides = EmulatorPathOverrides::default();
        let mut rejection = Some((
            OverridableEmulator::Pcsx2,
            "That file is not marked executable, so EmuWiz cannot launch it.".to_string(),
        ));
        let pcsx2_output = render_override_controls(
            OverridableEmulator::Pcsx2,
            &overrides,
            &mut rejection,
            egui::vec2(1024.0, 600.0),
        );
        assert!(output_contains(&pcsx2_output, "Executable not usable"));

        let mut rejection_for_other = Some((
            OverridableEmulator::Pcsx2,
            "That file is not marked executable, so EmuWiz cannot launch it.".to_string(),
        ));
        let rpcs3_output = render_override_controls(
            OverridableEmulator::Rpcs3,
            &overrides,
            &mut rejection_for_other,
            egui::vec2(1024.0, 600.0),
        );
        assert!(!output_contains(&rpcs3_output, "Executable not usable"));
    }

    /// Remediation controls remain reachable at a small (~1024x600)
    /// viewport.
    #[test]
    fn remediation_controls_are_reachable_at_a_small_viewport() {
        let overrides = EmulatorPathOverrides::default();
        let mut rejection = None;
        let output = render_override_controls(
            OverridableEmulator::Rpcs3,
            &overrides,
            &mut rejection,
            egui::vec2(1024.0, 600.0),
        );
        assert!(output_contains(&output, "Choose executable…"));
        assert!(output_contains(&output, "Choose folder…"));
    }

    /// A blocked PCSX2 candidate, driven through the real `show` entrypoint
    /// with a genuine `Finding`, still surfaces its remediation action - the
    /// same wiring `main.rs` uses, not just the helper in isolation.
    #[test]
    fn blocked_candidate_shows_remediation_action_through_the_real_entrypoint() {
        let findings = vec![finding(
            "PCSX2",
            DoctorSeverity::Error,
            "PCSX2 executable was not found",
        )];
        let mut state = EmulatorSetupPageState {
            platform_filter: "PS2".to_string(),
            search: String::new(),
            ..Default::default()
        };
        let overrides = EmulatorPathOverrides::default();
        let context = egui::Context::default();
        let output = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1024.0, 900.0),
                )),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    let _ = show(
                        ui,
                        &mut state,
                        Some(&findings),
                        false,
                        RetroArchSetupStatus::NotChecked,
                        Some("PCSX2"),
                        &overrides,
                    );
                });
            },
        );
        assert!(output_contains(&output, "Choose executable…"));
    }

    #[test]
    fn es_de_not_installed_shows_not_detected_and_is_labelled_frontend() {
        let fixture = EsDeFixture::new("not-installed");
        let report = es_de::discover_es_de_environment(&HostReadOnlyFilesystem, &fixture.env())
            .expect("discovery with an explicit HOME never fails");
        let mut state = EmulatorSetupPageState {
            frontend_report: Some(Ok(report)),
            ..Default::default()
        };
        let output = render_frontends(&mut state);
        assert!(output_contains(&output, "ES-DE"), "ES-DE must be visible");
        assert!(
            output_contains(&output, "Frontend"),
            "ES-DE must be labelled as a frontend, not an emulator"
        );
        assert!(output_contains(&output, "Not detected"));
    }

    #[test]
    fn es_de_installed_and_eligible_reports_systems_without_claiming_full_readiness() {
        let fixture = EsDeFixture::new("eligible");
        // A usable home directory plus a real, executable `es-de` on PATH -
        // the two things `EsDeProfile::eligible` requires.
        let bin_dir = fixture.root.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let executable = bin_dir.join("es-de");
        std::fs::write(&executable, "#!/bin/sh\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::create_dir_all(fixture.es_de_home().join("custom_systems")).unwrap();
        std::fs::write(
            fixture.es_de_home().join("custom_systems/es_systems.xml"),
            r#"<?xml version="1.0"?>
<systemList>
  <system>
    <name>nes</name>
    <fullname>Nintendo Entertainment System</fullname>
    <path>%ROMPATH%/nes</path>
    <extension>.nes .zip</extension>
    <command>%EMULATOR_RETROARCH% %ROM%</command>
    <platform>nes</platform>
    <theme>nes</theme>
  </system>
</systemList>
"#,
        )
        .unwrap();
        let mut env = fixture.env();
        env.path = Some(bin_dir.clone().into_os_string());
        let report = es_de::discover_es_de_environment(&HostReadOnlyFilesystem, &env)
            .expect("discovery with an explicit HOME never fails");
        assert!(
            report
                .profiles
                .iter()
                .any(|profile| profile.profile_kind == ProfileKind::Native && profile.eligible),
            "fixture must actually be eligible for this test to be meaningful"
        );
        let mut state = EmulatorSetupPageState {
            frontend_report: Some(Ok(report)),
            ..Default::default()
        };
        let output = render_frontends(&mut state);
        assert!(output_contains(&output, "Detected"));
        assert!(output_contains(&output, "1 configured system."));
        // V1 deliberately never claims per-system emulator/BIOS readiness -
        // it only reports what ES-DE discovery itself can see.
        assert!(output_contains(&output, "not checked here yet"));
    }

    #[test]
    fn es_de_executable_found_but_config_root_missing_is_reported_as_needs_setup() {
        let fixture = EsDeFixture::new("found-but-blocked");
        // An `es-de` executable really is on PATH here (so this is not the
        // "Not detected" case), but `<HOME>/ES-DE` itself is never created -
        // `EligibilityBlocker::ConfigurationRootMissing` should block
        // eligibility and the specific reason must be shown, not a silent
        // "Ready".
        let bin_dir = fixture.root.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let executable = bin_dir.join("es-de");
        std::fs::write(&executable, "#!/bin/sh\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut env = fixture.env();
        env.path = Some(bin_dir.into_os_string());
        let report = es_de::discover_es_de_environment(&HostReadOnlyFilesystem, &env)
            .expect("discovery with an explicit HOME never fails");
        let native = report
            .profiles
            .iter()
            .find(|profile| profile.profile_kind == ProfileKind::Native)
            .expect("a Native profile is always produced");
        assert_eq!(native.executable.outcome, ExecutableSearchOutcome::Found);
        assert!(
            !native.eligible,
            "fixture must actually be blocked for this test to be meaningful"
        );
        let mut state = EmulatorSetupPageState {
            frontend_report: Some(Ok(report)),
            ..Default::default()
        };
        let output = render_frontends(&mut state);
        assert!(output_contains(&output, "Needs setup"));
        assert!(
            output_contains(
                &output,
                "its configuration directory (~/ES-DE) was not found"
            ),
            "the specific blocker reason must be shown, not a generic message"
        );
    }

    #[test]
    fn malformed_systems_file_renders_without_panicking() {
        let fixture = EsDeFixture::new("malformed");
        std::fs::create_dir_all(fixture.es_de_home().join("custom_systems")).unwrap();
        std::fs::write(
            fixture.es_de_home().join("custom_systems/es_systems.xml"),
            "<systemList><system><name>broken</name>",
        )
        .unwrap();
        let report = es_de::discover_es_de_environment(&HostReadOnlyFilesystem, &fixture.env())
            .expect("a malformed file is a soft diagnostic, never a hard discovery error");
        // The fixture is deliberately truncated (an unclosed `<system>`) -
        // core's own parser is expected to fail soft: no fabricated system
        // record, plus a diagnostic explaining why, never a panic and never
        // an invented "successfully parsed" system.
        let native = report
            .profiles
            .iter()
            .find(|profile| profile.profile_kind == ProfileKind::Native)
            .expect("a Native profile is always produced");
        assert!(
            native.systems.is_empty(),
            "an unclosed <system> element must never be fabricated into a parsed system"
        );
        assert!(
            native
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "systems_file_unclosed_element_at_eof"),
            "fixture must actually be malformed for this test to be meaningful"
        );
        let mut state = EmulatorSetupPageState {
            frontend_report: Some(Ok(report)),
            ..Default::default()
        };
        // The real assertion is simply that this does not panic.
        let output = render_frontends(&mut state);
        assert!(output_contains(&output, "ES-DE"));
    }

    #[test]
    fn technical_details_are_collapsed_by_default() {
        let fixture = EsDeFixture::new("collapsed");
        let report = es_de::discover_es_de_environment(&HostReadOnlyFilesystem, &fixture.env())
            .expect("discovery with an explicit HOME never fails");
        let mut state = EmulatorSetupPageState {
            frontend_report: Some(Ok(report)),
            ..Default::default()
        };
        let output = render_frontends(&mut state);
        assert!(
            !output_contains(&output, "Discovery complete:"),
            "technical details must stay collapsed until the user opens them"
        );
        assert!(output_contains(&output, "Technical details"));
    }

    #[test]
    fn discovery_never_writes_to_the_fixture() {
        let fixture = EsDeFixture::new("no-writes");
        std::fs::create_dir_all(fixture.es_de_home().join("custom_systems")).unwrap();
        std::fs::write(
            fixture.es_de_home().join("custom_systems/es_systems.xml"),
            "<systemList/>",
        )
        .unwrap();
        let before = fixture.snapshot();
        let report = es_de::discover_es_de_environment(&HostReadOnlyFilesystem, &fixture.env())
            .expect("discovery with an explicit HOME never fails");
        let mut state = EmulatorSetupPageState {
            frontend_report: Some(Ok(report)),
            ..Default::default()
        };
        let _ = render_frontends(&mut state);
        assert_eq!(
            before,
            fixture.snapshot(),
            "neither discovery nor rendering the setup card may write to ES-DE's directories"
        );
    }

    #[test]
    fn full_setup_page_still_shows_generic_emulator_candidates_alongside_frontends() {
        let context = egui::Context::default();
        let mut state = EmulatorSetupPageState {
            platform_filter: "Commodore 64".to_string(),
            search: String::new(),
            ..Default::default()
        };
        let output = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 1200.0),
                )),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    let _ = show(
                        ui,
                        &mut state,
                        None,
                        false,
                        RetroArchSetupStatus::Ready,
                        None,
                        &EmulatorPathOverrides::default(),
                    );
                });
            },
        );
        assert!(
            output_contains(&output, "VICE"),
            "adding the frontends section must not remove existing emulator candidates"
        );
        assert!(
            output_contains(&output, "ES-DE"),
            "ES-DE must now be visible on the same page"
        );
        assert!(output_contains(&output, "Frontend"));
    }
}

//! PCSX2 environment and verified per-game status, with explicit guarded PS2
//! PSU restore/Undo actions in Save Vault. Per-game config, patch, cheat,
//! texture, memory-card and save-state mappings require an authoritative
//! verified PS2 serial and, separately, an authoritative executable CRC.
//!
//! # PCSX2 is not an identity authority
//!
//! This module never resolves or guesses a PS2 serial or executable CRC
//! itself. It only ever accepts them, already verified, from its caller
//! (see [`gather_pcsx2_status`]'s `verified_ps2_serial`/
//! `verified_executable_crc` parameters) and passes them straight through
//! to
//! [`archivefs_core::patch_manager::Pcsx2GameRequest`], the exact same
//! identity-safety boundary
//! [`archivefs_core::patch_manager::pcsx2_local`] itself enforces core-side
//! (see that module's own doc comment). When no verified serial is
//! available this panel still shows PCSX2's own local environment health
//! (detected, config readable, BIOS), but never claims a title-specific
//! mapping - no per-game config, patch/cheat state, texture pack, memory
//! card, or save-state ownership is ever shown for an unresolved,
//! ambiguous, or conflicting selection.
//!
//! # Explicit mutation boundary
//!
//! This module never starts PCSX2, edits a config file, enables a patch or
//! cheat, or installs a texture pack. Card writes require an explicit reviewed
//! restore or Undo through the guarded, journaled core APIs.
//! Loading is always an explicit action, off the UI thread, following the
//! same generation-guarded background-load convention this crate already
//! uses elsewhere (`thread::spawn` + `mpsc::channel` + a stale-result
//! generation check) - see the RPCS3 panel (`rpcs3_page.rs`) for the
//! identical pattern this module mirrors.

mod background;
mod restore_recovery;

#[cfg(test)]
pub(crate) use background::save_fixture_tests::ps2_inventory_fixture;

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use archivefs_core::memory_card_inventory::restore_guard::{
    ProcScanQuiescence, Ps2GuardedRestore, Ps2RestorePhase, apply_ps2_psu_restore_guarded,
    default_ps2_restore_guard_options, default_ps2_restore_journal_dir,
    discover_ps2_restore_journals, recover_all_interrupted_ps2_restores,
    undo_ps2_psu_restore_guarded, unix_now,
};
use archivefs_core::memory_card_inventory::{
    MemoryCardHealth, MemoryCardInventory, Ps2ClusterChainHealth, Ps2DirectoryEntry,
    Ps2DirectoryEntryKind, Ps2FileExportError, Ps2FileExportPlan, Ps2FileExportResult,
    Ps2InventoryWarning, Ps2PsuExportError, Ps2PsuExportPlan, Ps2PsuExportResult,
    Ps2PsuRestoreError, Ps2PsuRestorePlan, Ps2SaveDirectory, Ps2SaveFile, apply_ps2_file_export,
    apply_ps2_psu_export, plan_ps2_file_export, plan_ps2_psu_export, plan_ps2_psu_restore,
};
use archivefs_core::patch_manager::{
    Pcsx2BiosVerification, Pcsx2GameInspection, Pcsx2GameRequest, Pcsx2InstallationType,
    Pcsx2MemcardKind, Pcsx2MemcardSlot, Pcsx2MemcardSlotSource, Pcsx2MemcardSlotState,
    Pcsx2MemcardSlots, Pcsx2Profile, Pcsx2ProfileDiscoveryRoots, Pcsx2SerialMapping,
    discover_pcsx2_profiles, inspect_pcsx2_game,
};
use eframe::egui;

use crate::emulator_setup::play_copy::{self, PlayCopy, SavedChoice};
use crate::ui::components as widgets;

// ---------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pcsx2FoundProfile {
    pub(crate) configuration_path: PathBuf,
    pub(crate) installation_type: Pcsx2InstallationType,
    /// What makes it the copy Play uses; a restore rechecks it.
    pub(crate) play_copy: play_copy::SameCopy,
}

/// Another copy of PCSX2, not the one Play uses, that has memory cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OtherCopyCards {
    pub(crate) display: String,
    pub(crate) folder: PathBuf,
}

impl OtherCopyCards {
    pub(crate) fn sentence(&self) -> String {
        format!(
            "Another PCSX2 copy ({}) has memory cards in {}; Play does not use it.",
            self.display,
            self.folder.display()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Pcsx2StatusOutcome {
    /// No PCSX2 Play could start was found in any documented location.
    NotFound,
    /// Not exactly one copy is the one Play starts (several and none
    /// chosen, the chosen one cannot be used, or the saved choices could
    /// not be read): nothing is shown or changed for a copy Play would not
    /// use. Never `Exact` or `NotFound`.
    NotDecided(PlayCopy<()>),
    Found {
        profile: Pcsx2FoundProfile,
        inspection: Box<Pcsx2GameInspection>,
        memory_cards: Vec<MemoryCardInventory>,
        /// Other copies with memory cards, so their saves are not lost
        /// from sight; Play does not use them.
        other_copies: Vec<OtherCopyCards>,
    },
}

/// Real, read-only environment probing: resolves discovery roots from the
/// process environment, discovers documented PCSX2 profiles (no home
/// directory recursion), and - when one is eligible - inspects it for the
/// supplied verified identity (never re-derived here; see this module's
/// own doc comment). Must not be called on every frame; callers gate it
/// behind an explicit action, the same convention every other gather in
/// this crate uses.
pub(crate) fn gather_pcsx2_status(
    verified_ps2_serial: Option<String>,
    verified_executable_crc: Option<String>,
) -> Pcsx2StatusOutcome {
    // Play's own roots and the saved choice: the one settings folder Play
    // starts, or why there is none.
    let saved = SavedChoice::current("pcsx2");
    let roots = match play_copy::pcsx2_play_roots(&play_copy::managed_appimages("PCSX2")) {
        Ok(roots) => roots,
        Err(_) => {
            return outcome_without_copy(play_copy::decide::<Pcsx2Profile>(Vec::new(), 0, &saved));
        }
    };
    let (profile, same_copy) = match play_copy::pcsx2_play_copy(&roots, &saved) {
        PlayCopy::Exact(profile, same_copy) => (profile, same_copy),
        other => return outcome_without_copy(other),
    };
    let other_copies = other_copies_with_cards(&roots, &profile.configuration_path);
    let request = Pcsx2GameRequest {
        verified_ps2_serial,
        verified_executable_crc,
        emulator_serial: None,
    };
    let inspection = inspect_pcsx2_game(&profile, &request);
    // Cards PCSX2 actually assigns to a slot come first (they may live in a
    // custom folder the shared-card scan never sees), then any other card
    // image found in the default folder. Each path is inspected once.
    let mut card_paths: Vec<&Path> = inspection.memcard_slots.assigned_card_files().collect();
    for card in inspection.memcards.iter().filter(|card| card.present) {
        if !card_paths.contains(&card.path.as_path()) {
            card_paths.push(&card.path);
        }
    }
    let memory_cards = card_paths
        .into_iter()
        .filter_map(|path| archivefs_core::memory_card_inventory::inspect_memory_card(path).ok())
        .collect();
    Pcsx2StatusOutcome::Found {
        profile: Pcsx2FoundProfile {
            configuration_path: profile.configuration_path,
            installation_type: profile.installation_type,
            play_copy: same_copy,
        },
        inspection: Box::new(inspection),
        memory_cards,
        other_copies,
    }
}

fn outcome_without_copy<P>(answer: PlayCopy<P>) -> Pcsx2StatusOutcome {
    match answer {
        PlayCopy::NotFound | PlayCopy::Exact(..) => Pcsx2StatusOutcome::NotFound,
        other => Pcsx2StatusOutcome::NotDecided(other.without_profile()),
    }
}

/// Every other PCSX2 copy (found with the saved choice ignored) whose
/// settings name or hold a memory card. Read-only.
fn other_copies_with_cards(
    roots: &Pcsx2ProfileDiscoveryRoots,
    play_folder: &Path,
) -> Vec<OtherCopyCards> {
    let profiles = archivefs_core::emulator_install_choice::without_choice(|| {
        discover_pcsx2_profiles(roots)
            .map(|discovery| discovery.profiles)
            .unwrap_or_default()
    });
    profiles
        .into_iter()
        .filter(|profile| profile.configuration_path != play_folder)
        .filter_map(|profile| {
            let inspection = inspect_pcsx2_game(&profile, &Pcsx2GameRequest::default());
            let card = inspection
                .memcard_slots
                .assigned_card_files()
                .find(|path| path.is_file())
                .map(Path::to_path_buf)
                .or_else(|| {
                    inspection
                        .memcards
                        .iter()
                        .find(|card| card.present)
                        .map(|card| card.path.clone())
                })?;
            let folder = inspection
                .memcard_slots
                .folder
                .clone()
                .or_else(|| card.parent().map(Path::to_path_buf))?;
            Some(OtherCopyCards {
                display: installation_type_label(profile.installation_type).to_string(),
                folder,
            })
        })
        .collect()
}

// ---------------------------------------------------------------------
// State
// ---------------------------------------------------------------------

#[derive(Default)]
pub(crate) enum Pcsx2StatusState {
    #[default]
    Idle,
    Loading {
        generation: u64,
        receiver: Receiver<(u64, Pcsx2StatusOutcome)>,
    },
    Ready {
        #[allow(dead_code)]
        generation: u64,
        outcome: Pcsx2StatusOutcome,
    },
}

fn pick_memory_card(context: &egui::Context, clicked: bool) -> Option<PathBuf> {
    crate::ui::picker::Dialog::new()
        .set_title("Choose PS2 memory-card image to inspect")
        .pick_file_if(context, clicked)
}

pub(crate) enum Pcsx2StatusAction {
    /// Load (or reload) PCSX2 status. The only action this panel ever
    /// asks for - there is no mutating action in this vocabulary.
    Load,
    ChooseMemoryCard(PathBuf),
    UsePcsx2MemoryCard,
    /// Go to Emulator Setup to choose which PCSX2 Play uses.
    OpenEmulatorSetup,
}

#[derive(Default)]
pub(crate) struct Pcsx2SaveVaultState {
    pub(crate) manual_path: Option<PathBuf>,
    pub(crate) source: Pcsx2SaveCardSource,
    pub(crate) manual_inventory: Option<Result<MemoryCardInventory, String>>,
    pub(crate) manual_loading: Option<Receiver<Result<MemoryCardInventory, String>>>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pcsx2SaveCardSource {
    #[default]
    Pcsx2,
    Manual,
}

const SAVED_PS2_CARD_PATH: &str = "pcsx2_save_vault_card.txt";

pub(crate) fn load_saved_ps2_card_path() -> Option<PathBuf> {
    let path = archivefs_core::app_dirs::config_path(SAVED_PS2_CARD_PATH).ok()?;
    let value = std::fs::read_to_string(path).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| PathBuf::from(value))
}

pub(crate) fn save_saved_ps2_card_path(path: &Path) {
    if let Ok(config_path) = archivefs_core::app_dirs::config_path(SAVED_PS2_CARD_PATH) {
        let _ = std::fs::write(config_path, path.to_string_lossy().as_bytes());
    }
}

// ---------------------------------------------------------------------
// Label helpers
// ---------------------------------------------------------------------

fn installation_type_label(kind: Pcsx2InstallationType) -> &'static str {
    match kind {
        Pcsx2InstallationType::Native => "Native",
        Pcsx2InstallationType::NativeAlternate => "Native (alternate data location)",
        Pcsx2InstallationType::FlatpakUser => "Flatpak (user)",
        Pcsx2InstallationType::FlatpakSystem => "Flatpak (system)",
        Pcsx2InstallationType::Portable => "Portable/AppImage",
    }
}

fn bios_label(status: Pcsx2BiosVerification) -> (&'static str, widgets::StatusTone) {
    match status {
        Pcsx2BiosVerification::Verified => ("Ready", widgets::StatusTone::Success),
        Pcsx2BiosVerification::PresentUnverified => {
            ("Present (unverified)", widgets::StatusTone::Pending)
        }
        Pcsx2BiosVerification::Missing => ("Missing", widgets::StatusTone::Warning),
        Pcsx2BiosVerification::Unreadable => ("Unreadable", widgets::StatusTone::Warning),
        Pcsx2BiosVerification::EmulatorChooses => {
            ("PCSX2 chooses one itself", widgets::StatusTone::Pending)
        }
    }
}

// ---------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------

/// Draws the "PCSX2" section. `verified_ps2_serial`/`verified_executable_crc`
/// must already be authoritative (or `None`) - this panel never derives
/// either. Returns an action the caller should perform; drawing itself
/// never mutates anything.
#[cfg(test)]
pub(crate) fn show_pcsx2_panel(
    ui: &mut egui::Ui,
    advanced_mode: bool,
    verified_ps2_serial: Option<&str>,
    state: &Pcsx2StatusState,
) -> Option<Pcsx2StatusAction> {
    let mut save_vault = Pcsx2SaveVaultState::default();
    show_pcsx2_panel_with_save_vault(
        ui,
        advanced_mode,
        verified_ps2_serial,
        state,
        &mut save_vault,
    )
}

/// A saves-first presentation of the existing card inspection and guarded
/// export/restore controls. Emulator details remain in the PCSX2 setup page.
pub(crate) fn poll_save_vault(context: &egui::Context) {
    background::poll(context);
}

pub(crate) fn show_save_vault_landing(
    ui: &mut egui::Ui,
    advanced_mode: bool,
    _verified_ps2_serial: Option<&str>,
    state: &Pcsx2StatusState,
    save_vault: &mut Pcsx2SaveVaultState,
) -> Option<Pcsx2StatusAction> {
    background::status(ui);
    widgets::workflow_header(
        ui,
        "PS2 Save Vault",
        "Inspect, export and restore saves with a verified backup before changes.",
    );
    let mut action = None;
    if widgets::action_button(
        ui,
        "Check PCSX2 Cards",
        widgets::ActionStyle::Primary,
        !matches!(state, Pcsx2StatusState::Loading { .. }),
    )
    .clicked()
    {
        action = Some(Pcsx2StatusAction::Load);
    }
    let mut play_folder = None;
    match state {
        Pcsx2StatusState::Ready {
            outcome:
                Pcsx2StatusOutcome::Found {
                    profile,
                    other_copies,
                    ..
                },
            ..
        } => {
            widgets::path_value(ui, "Inspected PCSX2 profile", &profile.configuration_path);
            for other in other_copies {
                ui.label(other.sentence());
            }
            play_folder = Some(&profile.play_copy);
        }
        Pcsx2StatusState::Ready {
            outcome: Pcsx2StatusOutcome::NotDecided(answer),
            ..
        } if play_copy::show_unanswered(ui, "PCSX2", answer) => {
            action = Some(Pcsx2StatusAction::OpenEmulatorSetup);
        }
        _ => {}
    }
    let cards = match state {
        Pcsx2StatusState::Ready {
            outcome: Pcsx2StatusOutcome::Found { memory_cards, .. },
            ..
        } => memory_cards.as_slice(),
        _ => &[],
    };
    ui.label("Choose a card, then select a save to export. Restore and undo retain their review and safety checks.");
    if save_vault.source == Pcsx2SaveCardSource::Pcsx2
        && !matches!(state, Pcsx2StatusState::Ready { .. })
    {
        ui.label(if matches!(state, Pcsx2StatusState::Loading { .. }) {
            "Checking PCSX2 cards…"
        } else {
            "PCSX2 cards have not been checked yet. Check them or choose a memory-card image."
        });
        let clicked = ui.button("Choose another memory-card image…").clicked();
        if let Some(path) = pick_memory_card(ui.ctx(), clicked) {
            action = Some(Pcsx2StatusAction::ChooseMemoryCard(path));
        }
        restore_recovery::show(ui, advanced_mode);
        show_psu_restore_dialog(ui, advanced_mode);
        return action;
    }
    ui.add_enabled_ui(!background::busy(ui.ctx()), |ui| {
        show_save_vault(ui, advanced_mode, cards, play_folder, save_vault)
    })
    .inner
    .or(action)
}

pub(crate) fn show_pcsx2_panel_with_save_vault(
    ui: &mut egui::Ui,
    advanced_mode: bool,
    verified_ps2_serial: Option<&str>,
    state: &Pcsx2StatusState,
    save_vault: &mut Pcsx2SaveVaultState,
) -> Option<Pcsx2StatusAction> {
    let mut action = None;
    widgets::section_header(
        ui,
        "PCSX2",
        Some("Local PS2 emulator environment and, for the selected title, its PCSX2 assets."),
    );

    match state {
        Pcsx2StatusState::Idle => {
            widgets::card(ui, |ui| {
                ui.label("PCSX2 status has not been checked yet.");
                if widgets::action_button(ui, "Check PCSX2", widgets::ActionStyle::Secondary, true)
                    .clicked()
                {
                    action = Some(Pcsx2StatusAction::Load);
                }
            });
        }
        Pcsx2StatusState::Loading { .. } => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Checking local PCSX2 installation…");
            });
        }
        Pcsx2StatusState::Ready { outcome, .. } => {
            let refresh =
                widgets::action_button(ui, "Refresh", widgets::ActionStyle::Quiet, true).clicked();
            action = show_outcome(ui, advanced_mode, verified_ps2_serial, outcome, save_vault)
                .or_else(|| refresh.then_some(Pcsx2StatusAction::Load));
        }
    }

    action
}

fn show_outcome(
    ui: &mut egui::Ui,
    advanced_mode: bool,
    verified_ps2_serial: Option<&str>,
    outcome: &Pcsx2StatusOutcome,
    save_vault: &mut Pcsx2SaveVaultState,
) -> Option<Pcsx2StatusAction> {
    let Pcsx2StatusOutcome::Found {
        profile,
        inspection,
        memory_cards,
        other_copies,
    } = outcome
    else {
        if let Pcsx2StatusOutcome::NotDecided(answer) = outcome {
            // Several copies, an unusable choice and unreadable choices each
            // say their own thing; none shows any copy's saves.
            return play_copy::show_unanswered(ui, "PCSX2", answer)
                .then_some(Pcsx2StatusAction::OpenEmulatorSetup);
        }
        widgets::empty_state(
            ui,
            "PCSX2 not found",
            "No PCSX2 installation was found in any documented location (native, Flatpak, or a \
             configured custom path).",
            None,
        );
        return None;
    };

    widgets::card(ui, |ui| {
        widgets::status_badge(ui, "Emulator detected", widgets::StatusTone::Success);
        let (bios_headline, bios_tone) = bios_label(inspection.bios.verification);
        ui.label(format!("BIOS: {bios_headline}"));
        let _ = bios_tone;
        show_memcard_slots(ui, advanced_mode, &inspection.memcard_slots);
        for other in other_copies {
            ui.label(other.sentence());
        }

        if verified_ps2_serial.is_none() {
            ui.label(
                "No verified PS2 serial is available for the current selection - showing \
                 PCSX2's own environment only.",
            );
        } else if inspection.serial_mapping == Pcsx2SerialMapping::VerifiedPs2Serial {
            ui.label("PS2 serial matched");
            if let Some(config) = &inspection.per_game_config {
                ui.label(format!(
                    "Per-game config: {}",
                    if config.exists { "Found" } else { "Not found" }
                ));
            }
            if let Some(patches) = &inspection.patches
                && !patches.files.is_empty()
            {
                ui.label(format!(
                    "Patches/cheats: {} file(s) found",
                    patches.files.len()
                ));
            }
            if let Some(textures) = &inspection.textures
                && textures.present
            {
                ui.label(format!("Texture pack: {} file(s)", textures.file_count));
            }
            if inspection
                .memcards
                .iter()
                .any(|card| card.kind == Pcsx2MemcardKind::PerGameFolder && card.present)
            {
                ui.label("Memory card: per-game folder found");
            } else if inspection
                .memcards
                .iter()
                .any(|card| card.kind == Pcsx2MemcardKind::Shared && card.present)
            {
                ui.label("Memory card: shared card present");
            }
            if inspection.savestates.matched_count > 0 {
                ui.label(format!(
                    "Save states: {} found",
                    inspection.savestates.matched_count
                ));
            }
            if inspection.controllers.profile_configured {
                ui.label("Controller config: configured");
            }
        } else {
            ui.label("PS2 serial matched, but no title-specific PCSX2 data was found locally.");
        }

        if !advanced_mode {
            return;
        }
        widgets::technical_details(
            ui,
            ("pcsx2_technical_detail", &profile.configuration_path),
            |ui| {
                ui.label(format!(
                    "Installation kind: {}",
                    installation_type_label(profile.installation_type)
                ));
                widgets::path_value(ui, "Configuration root", &profile.configuration_path);
                if let Some(id) = verified_ps2_serial {
                    widgets::copyable_value(ui, "Verified PS2 serial", id);
                }
                if let Some(serial) = &inspection.serial {
                    widgets::copyable_value(ui, "PCSX2 serial mapping input", serial);
                }
                ui.label(format!("Serial mapping: {:?}", inspection.serial_mapping));
                if let Some(bios_path) = &inspection.bios.path {
                    widgets::path_value(ui, "BIOS path", bios_path);
                }
                if let Some(config) = &inspection.per_game_config
                    && config.exists
                {
                    widgets::path_value(ui, "Per-game config path", &config.path);
                }
                if let Some(patches) = &inspection.patches {
                    ui.label(format!("Patch files inspected: {}", patches.files.len()));
                }
                if let Some(patch_match) = &inspection.patch_match {
                    ui.label(format!("Patch match state: {:?}", patch_match.state));
                }
                if let Some(textures) = &inspection.textures
                    && textures.present
                {
                    widgets::path_value(ui, "Texture pack path", &textures.path);
                }
                for card in &inspection.memcards {
                    if card.present {
                        widgets::path_value(ui, "Memory card path", &card.path);
                    }
                }
                if !inspection.health.warnings.is_empty() {
                    ui.label("Warnings:");
                    for warning in &inspection.health.warnings {
                        ui.add(egui::Label::new(warning.as_str()).selectable(true).wrap());
                    }
                }
            },
        );
    });
    show_save_vault(
        ui,
        advanced_mode,
        memory_cards,
        Some(&profile.play_copy),
        save_vault,
    )
}

/// One plain-language line for a PCSX2 memory-card slot.
fn memcard_slot_summary(slot: &Pcsx2MemcardSlot) -> (String, widgets::StatusTone) {
    let n = slot.slot;
    let name = slot.filename.as_deref().unwrap_or("");
    let default = if slot.source == Pcsx2MemcardSlotSource::Default {
        " (PCSX2 default)"
    } else {
        ""
    };
    match slot.state {
        Pcsx2MemcardSlotState::Enabled if slot.folder_card => (
            format!("Slot {n}: {name} (folder memory card; contents not inspected){default}"),
            widgets::StatusTone::Success,
        ),
        Pcsx2MemcardSlotState::Enabled => (
            format!("Slot {n}: {name}{default}"),
            widgets::StatusTone::Success,
        ),
        Pcsx2MemcardSlotState::Disabled if name.is_empty() => {
            (format!("Slot {n}: off"), widgets::StatusTone::Info)
        }
        Pcsx2MemcardSlotState::Disabled => (
            format!("Slot {n}: off ({name} is not inserted)"),
            widgets::StatusTone::Info,
        ),
        Pcsx2MemcardSlotState::Missing => (
            format!("Slot {n}: {name} - card file not found{default}"),
            widgets::StatusTone::Warning,
        ),
        Pcsx2MemcardSlotState::Unassigned => (
            format!("Slot {n}: no card assigned"),
            widgets::StatusTone::Info,
        ),
        Pcsx2MemcardSlotState::Unsupported => (
            format!(
                "Slot {n}: unknown - {}",
                slot.detail
                    .as_deref()
                    .unwrap_or("EmuWiz could not read this slot's setting.")
            ),
            widgets::StatusTone::Warning,
        ),
    }
}

fn show_memcard_slots(ui: &mut egui::Ui, advanced_mode: bool, slots: &Pcsx2MemcardSlots) {
    if slots.slots.is_empty() {
        return;
    }
    ui.label("Memory cards PCSX2 uses (read from its settings):");
    for slot in &slots.slots {
        let (text, tone) = memcard_slot_summary(slot);
        widgets::status_badge(ui, text, tone);
        if advanced_mode && let Some(path) = &slot.path {
            widgets::path_value(ui, &format!("Slot {} path", slot.slot), path);
        }
    }
    if advanced_mode && let Some(folder) = &slots.folder {
        widgets::path_value(ui, "Memory-card folder", folder);
    }
    for note in &slots.notes {
        ui.add(egui::Label::new(note.as_str()).wrap());
    }
}

/// `play_folder`: the PCSX2 Play uses, whose settings folder the PCSX2
/// cards belong to; a restore into one of them first checks that Play still
/// uses that copy.
fn show_save_vault(
    ui: &mut egui::Ui,
    advanced_mode: bool,
    pcsx2_cards: &[MemoryCardInventory],
    play_folder: Option<&play_copy::SameCopy>,
    save_vault: &mut Pcsx2SaveVaultState,
) -> Option<Pcsx2StatusAction> {
    let mut source_action = None;
    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label("Save source:");
            if ui
                .selectable_label(
                    save_vault.source == Pcsx2SaveCardSource::Pcsx2,
                    "Current PCSX2 card",
                )
                .clicked()
            {
                source_action = Some(Pcsx2StatusAction::UsePcsx2MemoryCard);
            }
            let clicked = widgets::action_button(
                ui,
                "Choose another memory-card image…",
                widgets::ActionStyle::Secondary,
                true,
            )
            .clicked();
            if let Some(path) = pick_memory_card(ui.ctx(), clicked) {
                source_action = Some(Pcsx2StatusAction::ChooseMemoryCard(path));
            }
        });
        if let Some(path) = &save_vault.manual_path {
            ui.label(format!("Last manually selected card: {}", path.display()));
        }
        match save_vault.source {
            Pcsx2SaveCardSource::Pcsx2 => {
                ui.label("Source origin: PCSX2 configuration (inspection only)");
                show_memory_card_contents(ui, advanced_mode, pcsx2_cards, play_folder);
            }
            Pcsx2SaveCardSource::Manual => {
                let Some(path) = save_vault.manual_path.as_ref() else {
                    ui.label("No manual memory-card image has been selected.");
                    return;
                };
                ui.label("Source origin: Manual selection (inspection only)");
                widgets::path_value(ui, "Selected card", path);
                if save_vault.manual_loading.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Reading selected memory card…");
                    });
                } else if let Some(result) = &save_vault.manual_inventory {
                    match result {
                        Ok(card) => show_memory_card_contents(
                            ui,
                            advanced_mode,
                            std::slice::from_ref(card),
                            None,
                        ),
                        Err(error) => {
                            widgets::empty_state(ui, "Memory card could not be read", error, None);
                        }
                    }
                } else {
                    ui.label("Selected card is waiting for inspection.");
                }
            }
        }
    });
    source_action
}

fn memory_card_health(health: MemoryCardHealth) -> (&'static str, widgets::StatusTone) {
    match health {
        MemoryCardHealth::Healthy => ("Healthy", widgets::StatusTone::Success),
        MemoryCardHealth::StructuralWarning | MemoryCardHealth::CorruptionSuspected => {
            ("Warning", widgets::StatusTone::Warning)
        }
        MemoryCardHealth::Malformed
        | MemoryCardHealth::Truncated
        | MemoryCardHealth::UnsupportedVariant
        | MemoryCardHealth::OutOfRangeMetadata => {
            ("Partially readable", widgets::StatusTone::Warning)
        }
        MemoryCardHealth::Unknown => ("Unknown", widgets::StatusTone::Pending),
    }
}

fn chain_health_label(chain: &Ps2ClusterChainHealth) -> (&'static str, widgets::StatusTone) {
    if chain.warnings.iter().any(|warning| {
        matches!(
            warning.kind,
            archivefs_core::memory_card_inventory::Ps2CorruptionKind::FatLoop
                | archivefs_core::memory_card_inventory::Ps2CorruptionKind::InvalidFatReference
                | archivefs_core::memory_card_inventory::Ps2CorruptionKind::ClusterOutOfRange
        )
    }) {
        ("Corrupt", widgets::StatusTone::Warning)
    } else if !chain.complete {
        ("Incomplete", widgets::StatusTone::Warning)
    } else if chain
        .clusters
        .windows(2)
        .any(|clusters| clusters[1] != clusters[0].saturating_add(1))
    {
        ("Fragmented but readable", widgets::StatusTone::Success)
    } else if !chain.warnings.is_empty() {
        ("Warning", widgets::StatusTone::Warning)
    } else {
        ("Healthy", widgets::StatusTone::Success)
    }
}

fn save_health_label(directory: &Ps2SaveDirectory) -> (&'static str, widgets::StatusTone) {
    if !directory.warnings.is_empty() || !directory.entry.warnings.is_empty() {
        ("Needs review", widgets::StatusTone::Warning)
    } else {
        chain_health_label(&directory.chain_health)
    }
}

fn timestamp_label(
    timestamp: Option<&archivefs_core::memory_card_inventory::Ps2Timestamp>,
) -> Option<String> {
    timestamp.map(|value| {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {}",
            value.year,
            value.month,
            value.day,
            value.hour,
            value.minute,
            value.second,
            value.timezone
        )
    })
}

fn raw_name_label(entry: &Ps2DirectoryEntry) -> String {
    raw_name_bytes_label(&entry.raw_name)
}

fn raw_name_bytes_label(raw_name: &[u8]) -> String {
    let bytes = raw_name
        .iter()
        .copied()
        .take_while(|byte| *byte != 0)
        .collect::<Vec<_>>();
    bytes
        .iter()
        .map(|byte| match byte {
            0x20..=0x7e => (*byte as char).to_string(),
            value => format!("\\x{value:02x}"),
        })
        .collect()
}

fn warning_lines<'a>(warnings: impl IntoIterator<Item = &'a Ps2InventoryWarning>) -> Vec<String> {
    warnings
        .into_iter()
        .map(|warning| warning.message.clone())
        .collect()
}

fn save_size(directory: &Ps2SaveDirectory) -> u64 {
    directory
        .files
        .iter()
        .map(|file| file.declared_size_bytes)
        .sum()
}

fn file_health(file: &Ps2SaveFile) -> (&'static str, widgets::StatusTone) {
    chain_health_label(&file.chain_health)
}

#[derive(Clone)]
enum ExportDialogState {
    Confirm(Ps2FileExportPlan),
    Success(Ps2FileExportResult),
    Refused(String),
}

#[derive(Clone)]
enum PsuExportDialogState {
    /// Boxed: this plan dwarfs the other variants and the whole value is
    /// cloned out of egui's temp store on every frame the dialog is open.
    Confirm(Box<Ps2PsuExportPlan>),
    Success(Ps2PsuExportResult),
    Refused(String),
}

#[derive(Clone)]
enum PsuRestoreDialogState {
    Conflict {
        card: Box<MemoryCardInventory>,
        source_psu: PathBuf,
        backup_path: PathBuf,
        message: String,
    },
    Confirm(Box<Ps2PsuRestorePlan>),
    Success(Box<Ps2GuardedRestore>),
    UndoConfirm(PathBuf),
    UndoReviewed {
        path: PathBuf,
        journal: Box<archivefs_core::memory_card_inventory::restore_guard::Ps2RestoreJournal>,
    },
    Attention(String),
    Undone,
    Refused(String),
}

fn export_dialog_id() -> egui::Id {
    egui::Id::new("ps2_memory_card_file_export")
}

fn psu_export_dialog_id() -> egui::Id {
    egui::Id::new("ps2_memory_card_psu_export")
}

fn psu_restore_dialog_id() -> egui::Id {
    egui::Id::new("ps2_memory_card_psu_restore")
}

/// The PCSX2 settings folder a restore preview was made for (`None` for a
/// card the player picked by hand).
#[derive(Clone)]
struct PlannedPlayFolder(Option<play_copy::SameCopy>);

fn restore_play_folder_id() -> egui::Id {
    egui::Id::new("ps2_memory_card_psu_restore_play_folder")
}

/// Right before a restore writes into a PCSX2 card: Play must still use the
/// settings folder the preview was made for. A hand-picked card has none.
/// Runs on the restore worker.
fn play_copy_unchanged(planned: Option<&play_copy::SameCopy>) -> Result<(), String> {
    let Some(planned) = planned else {
        return Ok(());
    };
    restore_target_unchanged(planned, &play_copy::pcsx2_play_copy_now())
}

fn restore_target_unchanged(
    planned: &play_copy::SameCopy,
    now: &PlayCopy<Pcsx2Profile>,
) -> Result<(), String> {
    play_copy::still_the_copy("PCSX2", planned, now)
}

fn safe_export_filename(file: &Ps2DirectoryEntry) -> (String, bool) {
    let name = file.display_name.trim();
    let safe = !name.is_empty()
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|character| character.is_control() || character == '/' || character == '\\');
    if safe {
        (name.to_string(), false)
    } else {
        let mut derived = name
            .chars()
            .map(|character| {
                if character.is_control() || character == '/' || character == '\\' {
                    '_'
                } else {
                    character
                }
            })
            .collect::<String>();
        if derived.trim_matches('_').is_empty() || derived == "." || derived == ".." {
            derived = "ps2-file.bin".to_string();
        }
        (derived, true)
    }
}

fn safe_psu_filename(directory: &Ps2DirectoryEntry) -> (String, bool) {
    let (name, sanitised) = safe_export_filename(directory);
    (format!("{name}.psu"), sanitised)
}

fn psu_export_blocked(directory: &Ps2SaveDirectory) -> bool {
    directory.entry.kind != Ps2DirectoryEntryKind::Directory
        || !directory.entry.warnings.is_empty()
        || !directory.warnings.is_empty()
        || !directory.chain_health.complete
        || !directory.chain_health.warnings.is_empty()
        || directory
            .children
            .iter()
            .any(|entry| entry.kind != Ps2DirectoryEntryKind::Unused)
        || directory.files.iter().any(|file| {
            file.entry.kind != Ps2DirectoryEntryKind::RegularFile
                || !file.entry.warnings.is_empty()
                || !file.chain_health.complete
                || !file.chain_health.warnings.is_empty()
                || file.entry.created.is_none()
                || file.entry.modified.is_none()
        })
}

fn psu_export_error_message(error: &Ps2PsuExportError) -> String {
    match error {
        Ps2PsuExportError::SourceChanged => {
            "The memory card changed since it was inspected. PSU export was refused; inspect it again and retry.".into()
        }
        Ps2PsuExportError::DestinationExists(path) => format!(
            "The destination already exists, so EmuWiz did not overwrite it:\n{}",
            path.display()
        ),
        Ps2PsuExportError::UnsafeDestination(path) => format!(
            "The PSU destination is unsafe (including a symlink), so export was refused:\n{}",
            path.display()
        ),
        Ps2PsuExportError::InvalidPlan(detail) => {
            format!("PSU export was refused because this save is not safe: {detail}")
        }
        Ps2PsuExportError::Io(detail) => format!("PSU export could not be completed: {detail}"),
    }
}

fn show_psu_export_dialog(ui: &mut egui::Ui, advanced_mode: bool) {
    let id = psu_export_dialog_id();
    let Some(state) = ui.data_mut(|data| data.get_temp::<PsuExportDialogState>(id)) else {
        return;
    };
    let mut close = false;
    crate::ui::components::centered_window("Export PS2 save as PSU")
        .enabled(!background::busy(ui.ctx()))
        .id(id)
        .collapsible(false)
        .resizable(false)
        .show(ui.ctx(), |ui| match &state {
            PsuExportDialogState::Confirm(plan) => {
                ui.heading("Export this complete PS2 save as a PSU file");
                ui.label("EmuWiz reads the card only. The original save and memory card remain unchanged.");
                ui.label(format!("Memory card: {}", plan.source_card_path.display()));
                ui.label(format!("Save directory: {}", plan.save_display_name));
                if plan.save_display_name != raw_name_bytes_label(&plan.save_raw_name) {
                    ui.label(format!("Original PS2 directory name: {}", raw_name_bytes_label(&plan.save_raw_name)));
                }
                ui.label(format!("Files: {}", plan.files.len()));
                ui.label(format!("Total logical save size: {} bytes", save_size_from_files(&plan.files)));
                ui.label("Format: PSU (PS2 save container)");
                ui.label(format!("Destination: {}", plan.destination.display()));
                ui.label("Source-card identity: verified (SHA-256 bound to this export plan)");
                if advanced_mode {
                    ui.label("Metadata: raw names, timestamps, modes, attributes, logical lengths, and card data-page bytes preserved.");
                    for file in &plan.files {
                        ui.label(format!("Member: {} ({} bytes)", file.entry.display_name, file.declared_size_bytes));
                    }
                }
                ui.horizontal(|ui| {
                    if widgets::action_button(ui, "Export Save as PSU", widgets::ActionStyle::Primary, true).clicked() {
                        let plan = plan.clone();
                        close = background::start(ui.ctx(), "Exporting complete save", move || background::Outcome::PsuExport(match apply_ps2_psu_export(&plan) {
                            Ok(result) => PsuExportDialogState::Success(result),
                            Err(error) => PsuExportDialogState::Refused(psu_export_error_message(&error)),
                        }));
                    }
                    if widgets::action_button(ui, "Cancel", widgets::ActionStyle::Quiet, true).clicked() {
                        close = true;
                    }
                });
            }
            PsuExportDialogState::Success(result) => {
                ui.heading("PS2 save exported as PSU");
                ui.label(format!("Destination: {}", result.destination.display()));
                ui.label(format!("Size: {} bytes", result.output_bytes));
                ui.label(format!("SHA-256: {}", result.sha256));
                ui.label(format!("Files: {}", result.file_count));
                ui.label("The source PS2 memory card and original save were unchanged.");
                if widgets::action_button(ui, "Close", widgets::ActionStyle::Secondary, true).clicked() {
                    close = true;
                }
            }
            PsuExportDialogState::Refused(message) => {
                ui.heading("PSU export refused");
                ui.label(message.as_str());
                ui.label("No memory-card data was changed.");
                if widgets::action_button(ui, "Close", widgets::ActionStyle::Secondary, true).clicked() {
                    close = true;
                }
            }
        });
    if close {
        ui.data_mut(|data| data.remove::<PsuExportDialogState>(id));
    } else {
        ui.data_mut(|data| data.insert_temp(id, state));
    }
}

fn save_size_from_files(files: &[Ps2SaveFile]) -> u64 {
    files.iter().map(|file| file.declared_size_bytes).sum()
}

fn export_blocked(file: &Ps2SaveFile) -> bool {
    file.entry.kind != Ps2DirectoryEntryKind::RegularFile
        || !file.entry.warnings.is_empty()
        || !file.chain_health.complete
        || file.chain_health.warnings.iter().any(|warning| {
            warning.kind
                != archivefs_core::memory_card_inventory::Ps2CorruptionKind::FileSizeExceedsChain
        })
}

fn export_error_message(error: &Ps2FileExportError) -> String {
    match error {
        Ps2FileExportError::SourceChanged => {
            "The memory card changed since it was inspected. Export was refused; inspect it again and retry.".into()
        }
        Ps2FileExportError::DestinationExists(path) => {
            format!("The destination already exists, so EmuWiz did not overwrite it:\n{}", path.display())
        }
        Ps2FileExportError::UnsafeDestination(path) => {
            format!("The destination is unsafe (including a symlink), so export was refused:\n{}", path.display())
        }
        Ps2FileExportError::InvalidPlan(detail) => format!("Export was refused because this file is not safe to reconstruct: {detail}"),
        Ps2FileExportError::Io(detail) => format!("Export could not be completed: {detail}"),
    }
}

fn show_export_dialog(ui: &mut egui::Ui) {
    let id = export_dialog_id();
    let Some(state) = ui.data_mut(|data| data.get_temp::<ExportDialogState>(id)) else {
        return;
    };
    let mut close = false;
    crate::ui::components::centered_window("Export one PS2 file")
        .enabled(!background::busy(ui.ctx()))
        .id(id)
        .collapsible(false)
        .resizable(false)
        .show(ui.ctx(), |ui| match &state {
            ExportDialogState::Confirm(plan) => {
                ui.heading("Export one file from this PS2 memory card");
                ui.label(
                    "EmuWiz reads the card only. Exporting does not modify the PS2 memory card.",
                );
                ui.label(format!("Memory card: {}", plan.source_card_path.display()));
                ui.label(format!("File: {}", plan.display_name));
                if plan.display_name != raw_name_bytes_label(&plan.raw_name) {
                    ui.label(format!(
                        "Original PS2 filename: {}",
                        raw_name_bytes_label(&plan.raw_name)
                    ));
                }
                ui.label(format!(
                    "Logical file size: {} bytes",
                    plan.declared_size_bytes
                ));
                ui.label(format!("Destination: {}", plan.destination.display()));
                ui.label("Source-card identity: verified (SHA-256 bound to this export plan)");
                if !plan.warnings.is_empty() {
                    ui.label(format!("Warning: {}", plan.warnings.join(" ")));
                }
                ui.horizontal(|ui| {
                    if widgets::action_button(
                        ui,
                        "Export File",
                        widgets::ActionStyle::Primary,
                        true,
                    )
                    .clicked()
                    {
                        let plan = plan.clone();
                        close = background::start(ui.ctx(), "Exporting save member", move || {
                            background::Outcome::FileExport(match apply_ps2_file_export(&plan) {
                                Ok(result) => ExportDialogState::Success(result),
                                Err(error) => {
                                    ExportDialogState::Refused(export_error_message(&error))
                                }
                            })
                        });
                    }
                    if widgets::action_button(ui, "Cancel", widgets::ActionStyle::Quiet, true)
                        .clicked()
                    {
                        close = true;
                    }
                });
            }
            ExportDialogState::Success(result) => {
                ui.heading("File exported");
                ui.label(format!(
                    "Exported: {}",
                    result
                        .destination
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("PS2 file")
                ));
                ui.label(format!("Destination: {}", result.destination.display()));
                ui.label(format!("Size: {} bytes", result.bytes_written));
                ui.label(format!("SHA-256: {}", result.sha256));
                ui.label("The source PS2 memory card was unchanged.");
                if widgets::action_button(ui, "Close", widgets::ActionStyle::Secondary, true)
                    .clicked()
                {
                    close = true;
                }
            }
            ExportDialogState::Refused(message) => {
                ui.heading("Export refused");
                ui.label(message.as_str());
                ui.label("No memory-card data was changed.");
                if widgets::action_button(ui, "Close", widgets::ActionStyle::Secondary, true)
                    .clicked()
                {
                    close = true;
                }
            }
        });
    if close {
        ui.data_mut(|data| data.remove::<ExportDialogState>(id));
    } else {
        ui.data_mut(|data| data.insert_temp(id, state));
    }
}

/// Shown when the kernel reports that some program has the card open. Says
/// nothing about which program: only process evidence says "PCSX2 is running".
pub(crate) const CARD_IN_USE: &str = "Memory card is in use. Another application may have it open. Close applications accessing this card and try again.";

pub(crate) fn psu_restore_error_message(error: &Ps2PsuRestoreError) -> String {
    match error {
        Ps2PsuRestoreError::ExistingSave(name) => {
            format!("Save already exists on this card: {name}")
        }
        Ps2PsuRestoreError::InsufficientSpace {
            required,
            available,
        } => format!(
            "Not enough free space: the restore needs {required} blocks, but only {available} are available."
        ),
        Ps2PsuRestoreError::VerificationFailed(detail) => {
            format!("Memory card failed verification: {detail}")
        }
        Ps2PsuRestoreError::BackupVerificationFailed => {
            "Backup verification failed; the card was not modified.".into()
        }
        Ps2PsuRestoreError::StaleUndo => {
            "Undo refused because the memory card changed after the restore.".into()
        }
        Ps2PsuRestoreError::UnsupportedAtomicExchange => "This filesystem cannot safely exchange card files. Restore and Undo are blocked; the card was not changed.".into(),
        Ps2PsuRestoreError::SourceChanged => {
            "The PSU file changed since preview; inspect it again before restoring.".into()
        }
        Ps2PsuRestoreError::CardChanged => {
            "The memory card changed since preview; inspect it again before restoring.".into()
        }
        Ps2PsuRestoreError::BackupExists(path) => {
            format!(
                "Backup already exists, so EmuWiz will not overwrite it: {}",
                path.display()
            )
        }
        Ps2PsuRestoreError::InvalidPlan(detail) => format!("Restore was refused: {detail}"),
        Ps2PsuRestoreError::Io(detail) => format!("Restore could not be completed: {detail}"),
        Ps2PsuRestoreError::EmulatorRunning => {
            "A PS2 emulator (PCSX2) is running. Close it completely, then try again. The card was not changed.".into()
        }
        Ps2PsuRestoreError::CardInUse => format!("{CARD_IN_USE} The card was not changed."),
        Ps2PsuRestoreError::StorageUnprotected => {
            archivefs_core::save_storage_guard::refused_here()
        }
        Ps2PsuRestoreError::EmulatorStateUnknown => {
            "EmuWiz could not inspect every live process, so it did not change the card. Close the emulator and inaccessible processes or correct /proc permissions, then retry.".into()
        }
        Ps2PsuRestoreError::UnsupportedRepresentation(detail) => format!(
            "This card image cannot be restored safely: {detail}. The card was not changed."
        ),
        Ps2PsuRestoreError::JournalCorrupt(detail) => {
            format!("The restore record is damaged ({detail}); nothing was changed. Your backup, if one was made, is untouched.")
        }
        Ps2PsuRestoreError::RollbackFailed {
            detail,
            backup_path,
            ..
        } => format!(
            "The restore failed AND putting the card back also failed ({detail}). Preserve the card and all displaced files. The backup remains at {}. Obtain independent recovery review before using this card.",
            backup_path.display()
        ),
        Ps2PsuRestoreError::RecoveryRequired(detail) => {
            format!("This needs attention before it can continue: {detail}")
        }
    }
}

fn show_psu_restore_dialog(ui: &mut egui::Ui, advanced_mode: bool) {
    let id = psu_restore_dialog_id();
    let Some(mut state) = ui.data_mut(|data| data.get_temp::<PsuRestoreDialogState>(id)) else {
        return;
    };
    let mut close = false;
    let mut next_state = None;
    crate::ui::components::centered_window("Restore PS2 save")
        .enabled(!background::busy(ui.ctx()))
        .id(id)
        .collapsible(false)
        .resizable(false)
        .show(ui.ctx(), |ui| {
            match &state {
            PsuRestoreDialogState::Conflict {
                card,
                source_psu,
                backup_path,
                message,
            } => {
                ui.heading("Save already exists");
                ui.label(message);
                ui.label(format!("Source PSU: {}", source_psu.display()));
                ui.label(format!("Target card: {}", card.path.display()));
                ui.label(format!("Backup: {}", backup_path.display()));
                ui.label("Replace existing save? The original card will be backed up and verified first.");
                ui.horizontal(|ui| {
                    if widgets::action_button(ui, "Replace existing save", widgets::ActionStyle::Primary, true).clicked() {
                        let (card, source_psu, backup_path) = (card.clone(), source_psu.clone(), backup_path.clone());
                        close = background::start(ui.ctx(), "Preparing replacement preview", move || background::Outcome::Restore(match plan_ps2_psu_restore(&card, &source_psu, &backup_path, true) {
                            Ok(plan) => PsuRestoreDialogState::Confirm(Box::new(plan)),
                            Err(error) => PsuRestoreDialogState::Refused(psu_restore_error_message(&error)),
                        }));
                    }
                    if widgets::action_button(ui, "Cancel", widgets::ActionStyle::Quiet, true).clicked() {
                        close = true;
                    }
                });
            }
            PsuRestoreDialogState::Confirm(plan) => {
                ui.heading("Preview PS2 save restore");
                ui.label("No card data has been changed. Confirm only after reviewing this operation.");
                ui.label(format!("Target card: {}", plan.source_card_path.display()));
                ui.label(format!("Save: {}", plan.save_display_name));
                ui.label(format!("Source PSU: {}", plan.source_psu_path.display()));
                ui.label(format!("Files: {}", plan.file_count));
                ui.label(format!("Required blocks: {} · Free blocks: {}", plan.required_clusters, plan.free_clusters));
                ui.label(format!("Backup before write: {}", plan.backup_path.display()));
                ui.label(if plan.replace_existing { "Action: replace the existing save" } else { "Action: add the save" });
                if advanced_mode {
                    ui.label(format!("Card SHA-256 before write: {}", plan.target_card_sha256));
                    ui.label(format!("PSU SHA-256: {}", plan.source_psu_sha256));
                }
                ui.horizontal(|ui| {
                    if widgets::action_button(ui, "Create backup and restore", widgets::ActionStyle::Primary, true).clicked() {
                        let plan = plan.clone();
                        let planned = ui
                            .data_mut(|data| data.get_temp::<PlannedPlayFolder>(restore_play_folder_id()))
                            .and_then(|planned| planned.0);
                        close = background::start(ui.ctx(), "Creating verified backup and restoring save", move || background::Outcome::Restore(
                            match play_copy_unchanged(planned.as_ref()) {
                                Err(sentence) => PsuRestoreDialogState::Refused(sentence),
                                Ok(()) => match restore_recovery::process_gate(&plan.source_card_path, &plan.save_display_name).and_then(|()| default_ps2_restore_guard_options()).and_then(|options| {
                                    let _writing = crate::save_writes::writing();
                                    apply_ps2_psu_restore_guarded(&plan, &ProcScanQuiescence::new(), &options)
                                }) {
                                    Ok(done) => PsuRestoreDialogState::Success(Box::new(done)),
                                    Err(error) => PsuRestoreDialogState::Refused(psu_restore_error_message(&error)),
                                },
                            }
                        ));
                    }
                    if widgets::action_button(ui, "Cancel", widgets::ActionStyle::Quiet, true).clicked() {
                        close = true;
                    }
                });
            }
            PsuRestoreDialogState::Success(done) => {
                let result = &done.result;
                ui.heading("Restore completed and verified");
                ui.label(format!("Save: {}", result.save_display_name));
                ui.label(format!("Backup created: {}", result.backup_path.display()));
                ui.label(format!("Backup SHA-256: {}", result.backup_sha256));
                ui.label(format!("Verified card SHA-256: {}", result.post_restore_card_sha256));
                ui.label("The card was re-opened and the restored save was found.");
                ui.horizontal(|ui| {
                    if widgets::action_button(ui, "Undo last restore", widgets::ActionStyle::Secondary, true).clicked() {
                        next_state = Some(PsuRestoreDialogState::UndoConfirm(done.journal_path.clone()));
                    }
                    if widgets::action_button(ui, "Close", widgets::ActionStyle::Quiet, true).clicked() {
                        close = true;
                    }
                });
            }
            PsuRestoreDialogState::UndoConfirm(path) => {
                let path = path.clone();
                close = background::start(ui.ctx(), "Reading Undo preview", move || background::Outcome::Restore(
                    match archivefs_core::memory_card_inventory::restore_guard::load_ps2_restore_journal(&path) {
                        Ok(journal) => PsuRestoreDialogState::UndoReviewed { path, journal: Box::new(journal) },
                        Err(error) => PsuRestoreDialogState::Refused(psu_restore_error_message(&error)),
                    }
                ));
            }
            PsuRestoreDialogState::UndoReviewed { path, journal } => {
                next_state = restore_recovery::confirm_undo_reviewed(ui, path, journal, advanced_mode);
                if background::busy(ui.ctx()) { close = true; }
                if widgets::action_button(ui, "Cancel", widgets::ActionStyle::Quiet, true).clicked() { close = true; }
            }
            PsuRestoreDialogState::Attention(message) => {
                ui.heading("Save Vault needs review");
                ui.label(message);
                if ui.button("Close").clicked() { close = true; }
            }
            PsuRestoreDialogState::Undone => {
                ui.heading("Restore undone");
                ui.label("The verified backup restored the exact original card bytes.");
                if widgets::action_button(ui, "Close", widgets::ActionStyle::Secondary, true).clicked() {
                    close = true;
                }
            }
            PsuRestoreDialogState::Refused(message) => {
                ui.heading("Restore refused or incomplete");
                ui.label(message);
                ui.label("Review the details and any recovery record before retrying. This is not a completed restore.");
                if widgets::action_button(ui, "Close", widgets::ActionStyle::Secondary, true).clicked() {
                    close = true;
                }
            }
            }
        });
    if next_state.is_some() {
        restore_recovery::invalidate(ui);
    }
    if close {
        ui.data_mut(|data| data.remove::<PsuRestoreDialogState>(id));
    } else {
        if let Some(next_state) = next_state {
            state = next_state;
        }
        ui.data_mut(|data| data.insert_temp(id, state));
    }
}

fn show_memory_card_contents(
    ui: &mut egui::Ui,
    advanced_mode: bool,
    memory_cards: &[MemoryCardInventory],
    play_folder: Option<&play_copy::SameCopy>,
) {
    background::status(ui);
    widgets::section_header(
        ui,
        "Save Vault · Memory Card Contents",
        Some(
            "Inspect, export, and explicitly restore complete PS2 saves as PSU files. Restore always previews the change, creates a verified backup, and re-checks the card after writing.",
        ),
    );
    restore_recovery::show(ui, advanced_mode);
    if memory_cards.is_empty() {
        ui.label("No readable memory card was found for this PCSX2 profile.");
        show_psu_restore_dialog(ui, advanced_mode);
        return;
    }
    for (card_index, card) in memory_cards.iter().enumerate() {
        let (health, tone) = memory_card_health(card.health);
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("PS2 Memory Card");
                widgets::status_badge(ui, health, tone);
            });
            widgets::path_value(ui, "Source card", &card.path);
            if card.health == MemoryCardHealth::Healthy
                && card.ps2_inventory.is_some()
                && card.ps2_geometry.is_some()
            {
                let clicked = widgets::action_button(
                    ui,
                    "Restore PSU save…",
                    widgets::ActionStyle::Secondary,
                    true,
                )
                .clicked();
                // Both choices belong to this card: the backup place is asked
                // for once the save is chosen.
                let chosen = crate::ui::picker::Dialog::new()
                    .of(&card.path)
                    .set_title("Choose a local PSU save to restore")
                    .add_filter("PS2 save package", &["psu"])
                    .pick_file_if(ui.ctx(), clicked);
                let source_id = egui::Id::new(("ps2-restore-source", &card.path));
                let ask_place = chosen.is_some();
                if let Some(chosen) = chosen {
                    ui.ctx()
                        .data_mut(|data| data.insert_temp(source_id, chosen));
                }
                {
                    let default_name = card
                        .path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map_or_else(|| "memory-card".to_string(), ToString::to_string);
                    let backup_path = crate::ui::picker::Dialog::new()
                        .of(&card.path)
                        .set_title("Choose backup location before restore")
                        .set_file_name(format!("{default_name}.before-restore.backup"))
                        .save_file_if(ui.ctx(), ask_place);
                    if let Some(backup_path) = backup_path
                        && let Some(source_psu) = ui
                            .ctx()
                            .data_mut(|data| data.remove_temp::<PathBuf>(source_id))
                    {
                        let card = card.clone();
                        // The restore re-checks this before it writes.
                        let planned = play_folder.cloned();
                        ui.data_mut(|data| {
                            data.insert_temp(restore_play_folder_id(), PlannedPlayFolder(planned));
                        });
                        background::start(ui.ctx(), "Preparing restore preview", move || {
                            background::Outcome::Restore(
                                match plan_ps2_psu_restore(&card, &source_psu, &backup_path, false)
                                {
                                    Ok(plan) => PsuRestoreDialogState::Confirm(Box::new(plan)),
                                    Err(Ps2PsuRestoreError::ExistingSave(message)) => {
                                        PsuRestoreDialogState::Conflict {
                                            card: Box::new(card),
                                            source_psu,
                                            backup_path,
                                            message: format!("Save already exists: {message}"),
                                        }
                                    }
                                    Err(error) => PsuRestoreDialogState::Refused(
                                        psu_restore_error_message(&error),
                                    ),
                                },
                            )
                        });
                    }
                }
            }
            ui.label(format!(
                "{} save director{} · {} bytes · shared memory-card container",
                card.ps2_inventory
                    .as_ref()
                    .map_or(0, |inventory| inventory.save_directories.len()),
                if card
                    .ps2_inventory
                    .as_ref()
                    .map_or(0, |inventory| inventory.save_directories.len())
                    == 1
                {
                    "y"
                } else {
                    "ies"
                },
                card.card_size_bytes
            ));
            widgets::technical_details(ui, ("card-geometry", card_index), |ui| {
                if let Some(geometry) = &card.ps2_geometry {
                    ui.label(format!(
                    "Filesystem: PS2 v{} · {}",
                    geometry.version.as_deref().unwrap_or("unknown"),
                    match geometry.representation {
                        archivefs_core::memory_card_inventory::Ps2PageRepresentation::RawDataOnly => "data-only pages",
                        archivefs_core::memory_card_inventory::Ps2PageRepresentation::RawWithSpare => "pages with spare bytes",
                        archivefs_core::memory_card_inventory::Ps2PageRepresentation::Unknown => "page representation unknown",
                    }
                ));
                }
            });
            if !card.warnings.is_empty() {
                widgets::banner(
                    ui,
                    "Card warning",
                    &card.warnings.join(" "),
                    widgets::StatusTone::Warning,
                );
            }
            let Some(inventory) = &card.ps2_inventory else {
                ui.label("The card structure was recognised, but its save directory could not be read safely.");
                return;
            };
            let mut directories = inventory.save_directories.iter().collect::<Vec<_>>();
            directories.sort_by_key(|directory| directory.entry.display_name.to_lowercase());
            if directories.is_empty() {
                ui.label("No saves found on this memory card.");
            }
            for (save_index, directory) in directories.into_iter().enumerate() {
                let (save_health, save_tone) = save_health_label(directory);
                let id = ("ps2_memory_card_save", card_index, save_index);
                ui.push_id(id, |ui| {
                    ui.collapsing(
                        format!(
                            "{} · {} file{} · {} bytes",
                            directory.entry.display_name,
                            directory.files.len(),
                            if directory.files.len() == 1 { "" } else { "s" },
                            save_size(directory)
                        ),
                        |ui| {
                            ui.horizontal(|ui| {
                                widgets::status_badge(ui, save_health, save_tone);
                                if let Some(modified) = timestamp_label(directory.entry.modified.as_ref()) {
                                    ui.label(format!("Modified: {modified}"));
                                }
                                if card.ps2_geometry.is_some()
                                    && card.ps2_inventory.is_some()
                                    && !psu_export_blocked(directory)
                                {
                                    let clicked = widgets::action_button(ui, "Export Save as PSU", widgets::ActionStyle::Secondary, true).clicked();
                                    let (filename, _sanitised) = safe_psu_filename(&directory.entry);
                                    let destination = crate::ui::picker::Dialog::new()
                                        .of((&card.path, raw_name_label(&directory.entry)))
                                        .set_title("Choose destination for exported PS2 save")
                                        .set_file_name(&filename)
                                        .save_file_if(ui.ctx(), clicked);
                                    if let Some(destination) = destination {
                                        let (card, directory) = (card.clone(), directory.clone());
                                        background::start(ui.ctx(), "Preparing PSU export preview", move || background::Outcome::PsuExport(match plan_ps2_psu_export(&card, &directory, &destination) {
                                            Ok(plan) => PsuExportDialogState::Confirm(Box::new(plan)),
                                            Err(error) => PsuExportDialogState::Refused(psu_export_error_message(&error)),
                                        }));
                                    }
                                };
                            });
                            if directory.entry.display_name != raw_name_label(&directory.entry) {
                                ui.label(format!("Raw directory name: {}", raw_name_label(&directory.entry)));
                            }
                            for file in &directory.files {
                                let (file_health, file_tone) = file_health(file);
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(&file.entry.display_name);
                                    ui.label(format!("{} bytes", file.declared_size_bytes));
                                    widgets::status_badge(ui, file_health, file_tone);
                                    if let Some(modified) = timestamp_label(file.entry.modified.as_ref()) {
                                        ui.label(modified);
                                    }
                                    if !export_blocked(file) {
                                        let clicked = widgets::action_button(ui, "Export File", widgets::ActionStyle::Secondary, true).clicked();
                                        let (filename, sanitised) = safe_export_filename(&file.entry);
                                        let destination = crate::ui::picker::Dialog::new()
                                            .of((&card.path, raw_name_label(&directory.entry), raw_name_label(&file.entry)))
                                            .set_title("Choose destination for exported PS2 file")
                                            .set_file_name(&filename)
                                            .save_file_if(ui.ctx(), clicked);
                                        if let Some(destination) = destination {
                                            let (card, file) = (card.clone(), file.clone());
                                            background::start(ui.ctx(), "Preparing file export preview", move || background::Outcome::FileExport(match plan_ps2_file_export(&card, &file, &destination) {
                                                Ok(plan) => ExportDialogState::Confirm(plan),
                                                Err(error) => ExportDialogState::Refused(export_error_message(&error)),
                                            }));
                                        }
                                        let _ = sanitised;
                                    }
                                });
                                if file.entry.display_name != raw_name_label(&file.entry) {
                                    ui.weak(format!("Raw name: {}", raw_name_label(&file.entry)));
                                }
                                if !file.chain_health.warnings.is_empty() {
                                    for warning in &file.chain_health.warnings {
                                        ui.label(format!("Warning: {}", warning.message));
                                    }
                                }
                            }
                            for warning in warning_lines(directory.warnings.iter()) {
                                ui.label(format!("Warning: {warning}"));
                            }
                            if advanced_mode {
                                widgets::technical_details(ui, ("ps2_save_technical", &directory.entry.raw_entry_offset), |ui| {
                                    ui.label(format!("Raw entry offset: {}", directory.entry.raw_entry_offset));
                                    ui.label(format!("Start cluster: {}", directory.entry.start_cluster));
                                    ui.label(format!("Chain length: {}", directory.chain_health.clusters.len()));
                                    ui.label(format!("Raw mode: 0x{:08x}", directory.entry.raw_mode));
                                    for file in &directory.files {
                                        ui.label(format!("{}: raw offset {}, start cluster {}, chain length {}", file.entry.display_name, file.entry.raw_entry_offset, file.entry.start_cluster, file.chain_health.clusters.len()));
                                    }
                                });
                            }
                        },
                    );
                });
            }
            if advanced_mode {
                widgets::technical_details(ui, ("ps2_card_technical", &card.path), |ui| {
                    widgets::path_value(ui, "Card path", &card.path);
                    ui.label(format!("Shared container: {}", card.shared_container));
                    ui.label(format!("Root entries: {}", inventory.root_entries.len()));
                    ui.label(format!(
                        "Root chain length: {}",
                        inventory.root_chain_health.clusters.len()
                    ));
                    for warning in &inventory.warnings {
                        ui.label(format!("Warning: {}", warning.message));
                    }
                });
            }
        });
    }
    show_export_dialog(ui);
    show_psu_export_dialog(ui, advanced_mode);
    show_psu_restore_dialog(ui, advanced_mode);
}

#[cfg(test)]
mod tests {
    use archivefs_core::memory_card_inventory::{
        MemoryCardFormat, MemoryCardFormatConfidence, Ps2ClusterChainHealth, Ps2DirectoryEntryKind,
        Ps2MemoryCardInventory, Ps2SaveDirectory, Ps2SaveFile,
    };
    use archivefs_core::patch_manager::{
        Pcsx2BiosInfo, Pcsx2Config, Pcsx2ControllerInfo, Pcsx2Health, Pcsx2SaveStateInventory,
    };

    use super::*;

    #[test]
    fn every_guarded_restore_refusal_has_an_actionable_message() {
        let backup = PathBuf::from("/tmp/backup.card");
        for error in [
            Ps2PsuRestoreError::EmulatorRunning,
            Ps2PsuRestoreError::EmulatorStateUnknown,
            Ps2PsuRestoreError::UnsupportedRepresentation("spare".into()),
            Ps2PsuRestoreError::JournalCorrupt("checksum".into()),
            Ps2PsuRestoreError::RollbackFailed {
                detail: "disk".into(),
                backup_path: backup.clone(),
                journal_path: None,
            },
            Ps2PsuRestoreError::RecoveryRequired("look".into()),
        ] {
            let message = psu_restore_error_message(&error);
            assert!(message.len() > 30, "{error:?}");
        }
        let rollback = psu_restore_error_message(&Ps2PsuRestoreError::RollbackFailed {
            detail: "disk".into(),
            backup_path: backup.clone(),
            journal_path: None,
        });
        assert!(rollback.contains("/tmp/backup.card") && rollback.contains("AND"));
        let running = psu_restore_error_message(&Ps2PsuRestoreError::EmulatorRunning);
        assert!(running.contains("not changed"));
    }

    #[test]
    fn card_in_use_never_claims_that_pcsx2_is_running() {
        let in_use = psu_restore_error_message(&Ps2PsuRestoreError::CardInUse);
        assert!(in_use.starts_with(CARD_IN_USE), "{in_use}");
        assert!(in_use.contains("not changed"));
        assert!(
            !in_use.contains("PCSX2") && !in_use.contains("emulator"),
            "{in_use}"
        );
        let running = psu_restore_error_message(&Ps2PsuRestoreError::EmulatorRunning);
        assert!(running.contains("PCSX2") && running.contains("is running"));
        assert!(!running.contains("in use"), "{running}");
    }

    #[test]
    fn unprotectable_storage_explains_the_location_not_an_emulator() {
        let storage = psu_restore_error_message(&Ps2PsuRestoreError::StorageUnprotected);
        // The one shared sentence for every save writer on such storage.
        assert_eq!(storage, archivefs_core::save_storage_guard::refused_here());
        assert!(storage.starts_with("Nothing was changed."));
        assert!(storage.contains("Copy the save to a drive in this computer first"));
        assert!(!storage.to_lowercase().contains("close"), "{storage}");
        assert!(
            !storage.contains("PCSX2") && !storage.contains("running"),
            "{storage}"
        );
        let core = Ps2PsuRestoreError::StorageUnprotected.to_string();
        assert!(core.contains("storage location") && !core.contains("emulator"));
    }

    fn empty_inspection() -> Pcsx2GameInspection {
        Pcsx2GameInspection {
            serial: None,
            serial_mapping: Pcsx2SerialMapping::Unavailable,
            global_config: Pcsx2Config {
                path: PathBuf::from("/config/pcsx2/inis/PCSX2.ini"),
                exists: true,
                readable: true,
                settings: Default::default(),
                warnings: Vec::new(),
            },
            per_game_config: None,
            overridden_setting_keys: Vec::new(),
            patches: None,
            patch_match: None,
            textures: None,
            memcards: Vec::new(),
            memcard_slots: Default::default(),
            savestates: Pcsx2SaveStateInventory::default(),
            controllers: Pcsx2ControllerInfo::default(),
            bios: Pcsx2BiosInfo {
                path: None,
                verification: Pcsx2BiosVerification::Missing,
                filename_hint: None,
                warnings: Vec::new(),
            },
            health: Pcsx2Health {
                detected: true,
                config_readable: true,
                bios: Pcsx2BiosVerification::Missing,
                patch_data_available: false,
                serial_mapping: Pcsx2SerialMapping::Unavailable,
                warnings: Vec::new(),
            },
        }
    }

    fn found_outcome(inspection: Pcsx2GameInspection) -> Pcsx2StatusOutcome {
        Pcsx2StatusOutcome::Found {
            profile: Pcsx2FoundProfile {
                configuration_path: PathBuf::from("/config/pcsx2"),
                installation_type: Pcsx2InstallationType::Native,
                play_copy: copy_at("/config/pcsx2"),
            },
            inspection: Box::new(inspection),
            memory_cards: Vec::new(),
            other_copies: Vec::new(),
        }
    }

    fn rendered_text_contains(output: &egui::FullOutput, needle: &str) -> bool {
        fn shape_contains(shape: &egui::Shape, needle: &str) -> bool {
            match shape {
                egui::Shape::Text(text_shape) => text_shape.galley.text().contains(needle),
                egui::Shape::Vec(nested) => nested.iter().any(|s| shape_contains(s, needle)),
                _ => false,
            }
        }
        output
            .shapes
            .iter()
            .any(|clipped| shape_contains(&clipped.shape, needle))
    }

    fn run_panel(
        advanced_mode: bool,
        verified_ps2_serial: Option<&str>,
        state: &Pcsx2StatusState,
    ) -> egui::FullOutput {
        let ctx = egui::Context::default();
        let draw = |ctx: &egui::Context| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_pcsx2_panel(ui, advanced_mode, verified_ps2_serial, state);
            });
        };
        let _ = ctx.run(egui::RawInput::default(), draw);
        ctx.run(egui::RawInput::default(), draw)
    }

    #[test]
    fn memory_card_slot_assignments_are_shown_honestly() {
        let slot = |n, state, filename: Option<&str>, detail: Option<&str>| Pcsx2MemcardSlot {
            slot: n,
            state,
            source: Pcsx2MemcardSlotSource::Settings,
            filename: filename.map(str::to_string),
            path: filename.map(|f| PathBuf::from("/cards").join(f)),
            folder_card: false,
            detail: detail.map(str::to_string),
        };
        let mut inspection = empty_inspection();
        inspection.memcard_slots = Pcsx2MemcardSlots {
            folder: Some(PathBuf::from("/cards")),
            slots: vec![
                slot(1, Pcsx2MemcardSlotState::Enabled, Some("RPG.ps2"), None),
                slot(2, Pcsx2MemcardSlotState::Missing, Some("Racing.ps2"), None),
            ],
            notes: Vec::new(),
        };
        let state = Pcsx2StatusState::Ready {
            generation: 1,
            outcome: found_outcome(inspection),
        };
        let output = run_panel(false, None, &state);
        assert!(rendered_text_contains(&output, "Slot 1: RPG.ps2"));
        assert!(rendered_text_contains(
            &output,
            "Slot 2: Racing.ps2 - card file not found"
        ));

        let cases = [
            (
                slot(1, Pcsx2MemcardSlotState::Disabled, Some("A.ps2"), None),
                "Slot 1: off (A.ps2 is not inserted)",
            ),
            (
                slot(2, Pcsx2MemcardSlotState::Unassigned, None, None),
                "Slot 2: no card assigned",
            ),
            (
                slot(1, Pcsx2MemcardSlotState::Unsupported, None, Some("Odd.")),
                "Slot 1: unknown - Odd.",
            ),
        ];
        for (slot, expected) in cases {
            assert_eq!(memcard_slot_summary(&slot).0, expected);
        }
        let mut folder = slot(1, Pcsx2MemcardSlotState::Enabled, Some("F.ps2"), None);
        folder.folder_card = true;
        folder.source = Pcsx2MemcardSlotSource::Default;
        assert_eq!(
            memcard_slot_summary(&folder).0,
            "Slot 1: F.ps2 (folder memory card; contents not inspected) (PCSX2 default)"
        );
    }

    #[test]
    fn not_found_renders_an_empty_state() {
        let state = Pcsx2StatusState::Ready {
            generation: 1,
            outcome: Pcsx2StatusOutcome::NotFound,
        };
        let output = run_panel(false, None, &state);
        assert!(rendered_text_contains(&output, "PCSX2 not found"));
    }

    #[test]
    fn several_copies_an_unusable_choice_and_unreadable_choices_each_say_their_own_thing() {
        let cases = [
            (
                PlayCopy::ChooseOne { copies: 2 },
                "More than one PCSX2 is set up. Choose the one Play uses in Emulator Setup.",
            ),
            (
                PlayCopy::ChosenUnusable {
                    reason: "it can't be found".into(),
                },
                "The PCSX2 you chose can't be used: it can't be found. Open Emulator Setup to choose again.",
            ),
            (
                PlayCopy::ChoicesUnreadable {
                    kept_copy: PathBuf::from("/kept/emulator_install_choice.json.unreadable"),
                },
                "so it will not guess which PCSX2 to use. Open Emulator Setup.",
            ),
        ];
        for (answer, sentence) in cases {
            let state = Pcsx2StatusState::Ready {
                generation: 1,
                outcome: Pcsx2StatusOutcome::NotDecided(answer),
            };
            let output = run_panel(false, None, &state);
            assert!(rendered_text_contains(&output, sentence), "{sentence}");
            assert!(rendered_text_contains(&output, "Open Emulator Setup"));
            assert!(!rendered_text_contains(&output, "PCSX2 not found"));
            assert!(!rendered_text_contains(&output, "Emulator detected"));
        }
    }

    #[test]
    fn another_copy_with_memory_cards_is_named_and_marked_as_not_used_by_play() {
        let mut outcome = found_outcome(empty_inspection());
        if let Pcsx2StatusOutcome::Found { other_copies, .. } = &mut outcome {
            other_copies.push(OtherCopyCards {
                display: "Flatpak (user)".into(),
                folder: PathBuf::from("/flatpak/PCSX2/memcards"),
            });
        }
        let state = Pcsx2StatusState::Ready {
            generation: 1,
            outcome,
        };
        let output = run_panel(false, None, &state);
        assert!(rendered_text_contains(
            &output,
            "Another PCSX2 copy (Flatpak (user)) has memory cards in /flatpak/PCSX2/memcards; Play does not use it."
        ));
    }

    /// A discovered PCSX2 settings folder (synthetic, in a temporary
    /// folder), then labelled `folder`: only the folder is compared.
    fn profile_at(folder: &str) -> Pcsx2Profile {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let portable = root.join("portable");
        std::fs::create_dir_all(portable.join("inis")).unwrap();
        let mut profile = archivefs_core::emulator_install_choice::without_choice(|| {
            discover_pcsx2_profiles(&Pcsx2ProfileDiscoveryRoots {
                home: root.join("home"),
                xdg_config_home: root.join("config"),
                xdg_data_home: root.join("data"),
                documents_home: root.join("docs"),
                flatpak_system_root: root.join("flatpak"),
                appimage_directory: None,
                portable_configuration_roots: vec![portable.clone()],
                explicit_executables: Vec::new(),
                path_override: Some(Vec::new()),
            })
            .ok()
            .and_then(|discovery| {
                discovery
                    .profiles
                    .into_iter()
                    .find(|profile| profile.configuration_path == portable)
            })
        })
        .expect("the portable settings folder is discovered");
        profile.configuration_path = PathBuf::from(folder);
        profile
    }

    fn copy_at(folder: &str) -> play_copy::SameCopy {
        play_copy::SameCopy {
            folder: PathBuf::from(folder),
            program: PathBuf::from("/usr/bin/pcsx2-qt"),
            launch: archivefs_core::launch::installation::LaunchInstallation::Native,
            data: None,
        }
    }

    fn exact_at(folder: &str) -> PlayCopy<Pcsx2Profile> {
        PlayCopy::Exact(profile_at(folder), copy_at(folder))
    }

    #[test]
    fn a_restore_refuses_when_play_s_pcsx2_changed_since_the_preview() {
        let planned = copy_at("/native/PCSX2");
        // The same copy: the restore goes ahead.
        assert_eq!(
            restore_target_unchanged(&planned, &exact_at("/native/PCSX2")),
            Ok(())
        );
        // Another copy, or no single copy: nothing is written.
        let expected = "The PCSX2 Play uses changed since this page was opened. Nothing was changed. Look again.";
        assert_eq!(
            restore_target_unchanged(&planned, &exact_at("/flatpak/PCSX2")),
            Err(expected.to_string())
        );
        // The same folder started by another program is another copy.
        let other_program = play_copy::SameCopy {
            program: PathBuf::from("/opt/pcsx2/pcsx2-qt"),
            ..copy_at("/native/PCSX2")
        };
        assert_eq!(
            restore_target_unchanged(
                &planned,
                &PlayCopy::Exact(profile_at("/native/PCSX2"), other_program)
            ),
            Err(expected.to_string())
        );
        assert_eq!(
            restore_target_unchanged(&planned, &PlayCopy::ChooseOne { copies: 2 }),
            Err(expected.to_string())
        );
        // A hand-picked card has no PCSX2 copy to check.
        assert_eq!(play_copy_unchanged(None), Ok(()));
    }

    #[test]
    fn unresolved_identity_shows_environment_only_never_a_game_mapping() {
        let state = Pcsx2StatusState::Ready {
            generation: 1,
            outcome: found_outcome(empty_inspection()),
        };
        let output = run_panel(false, None, &state);
        assert!(rendered_text_contains(&output, "Emulator detected"));
        assert!(!rendered_text_contains(&output, "PS2 serial matched"));
    }

    #[test]
    fn ambiguous_or_conflicting_identity_never_produces_title_specific_mapping() {
        // Even with an inspection that *would* show title-specific data, a
        // caller must never pass a verified serial derived from anything
        // but a genuinely verified identity - this test represents the
        // Ambiguous/Conflict/Unknown case, where the caller correctly
        // passes `None` regardless of what PCSX2 itself has on disk.
        let mut inspection = empty_inspection();
        inspection.serial = Some("SLUS-20312".to_string());
        inspection.serial_mapping = Pcsx2SerialMapping::EmulatorMetadataOnly;
        let state = Pcsx2StatusState::Ready {
            generation: 1,
            outcome: found_outcome(inspection),
        };
        let output = run_panel(false, None, &state);
        assert!(!rendered_text_contains(&output, "PS2 serial matched"));
    }

    #[test]
    fn a_verified_serial_with_no_local_data_reports_that_honestly() {
        let state = Pcsx2StatusState::Ready {
            generation: 1,
            outcome: found_outcome(empty_inspection()),
        };
        let output = run_panel(false, Some("SLUS-20312"), &state);
        assert!(rendered_text_contains(
            &output,
            "PS2 serial matched, but no title-specific PCSX2 data was found locally."
        ));
    }

    #[test]
    fn bios_missing_state_is_shown() {
        let state = Pcsx2StatusState::Ready {
            generation: 1,
            outcome: found_outcome(empty_inspection()),
        };
        let output = run_panel(false, None, &state);
        assert!(rendered_text_contains(&output, "BIOS: Missing"));
    }

    #[test]
    fn per_game_config_found_is_shown_for_a_verified_match() {
        let mut inspection = empty_inspection();
        inspection.serial = Some("SLUS-20312".to_string());
        inspection.serial_mapping = Pcsx2SerialMapping::VerifiedPs2Serial;
        inspection.per_game_config = Some(Pcsx2Config {
            path: PathBuf::from("/config/pcsx2/inis/gamesettings/SLUS-20312.ini"),
            exists: true,
            readable: true,
            settings: Default::default(),
            warnings: Vec::new(),
        });
        let state = Pcsx2StatusState::Ready {
            generation: 1,
            outcome: found_outcome(inspection),
        };
        let output = run_panel(false, Some("SLUS-20312"), &state);
        assert!(rendered_text_contains(&output, "Per-game config: Found"));
    }

    #[test]
    fn gamer_mode_hides_technical_details_advanced_mode_offers_it() {
        let state = Pcsx2StatusState::Ready {
            generation: 1,
            outcome: found_outcome(empty_inspection()),
        };
        let gamer = run_panel(false, None, &state);
        let advanced = run_panel(true, None, &state);
        assert!(!rendered_text_contains(&gamer, "Technical details"));
        assert!(rendered_text_contains(&advanced, "Technical details"));
    }

    fn ps2_entry(name: &str, kind: Ps2DirectoryEntryKind, length: u32) -> Ps2DirectoryEntry {
        Ps2DirectoryEntry {
            raw_entry_offset: 512,
            raw_mode: 0x20,
            kind,
            raw_name: name.as_bytes().to_vec(),
            display_name: name.to_string(),
            length,
            start_cluster: 7,
            parent_entry: 0,
            attributes: 0,
            created: None,
            modified: None,
            warnings: Vec::new(),
        }
    }

    fn sample_ps2_card() -> MemoryCardInventory {
        let directory = Ps2SaveDirectory {
            entry: ps2_entry("BASLUS-00000SAVE", Ps2DirectoryEntryKind::Directory, 0),
            chain_health: Ps2ClusterChainHealth {
                clusters: vec![7],
                complete: true,
                warnings: Vec::new(),
            },
            children: Vec::new(),
            files: vec![Ps2SaveFile {
                entry: ps2_entry("icon.sys", Ps2DirectoryEntryKind::RegularFile, 2048),
                declared_size_bytes: 2048,
                chain_health: Ps2ClusterChainHealth {
                    clusters: vec![8],
                    complete: true,
                    warnings: Vec::new(),
                },
            }],
            warnings: Vec::new(),
        };
        MemoryCardInventory {
            path: PathBuf::from("/tmp/synthetic-card.ps2"),
            format: MemoryCardFormat::Ps2,
            format_confidence: MemoryCardFormatConfidence::ConfirmedFormat,
            health: MemoryCardHealth::Healthy,
            card_size_bytes: 8 * 1024 * 1024,
            entries: Vec::new(),
            used_blocks: None,
            free_blocks: None,
            warnings: Vec::new(),
            shared_container: true,
            ps2_geometry: None,
            ps2_inventory: Some(Ps2MemoryCardInventory {
                root_chain_health: Ps2ClusterChainHealth {
                    clusters: vec![1],
                    complete: true,
                    warnings: Vec::new(),
                },
                root_entries: vec![directory.entry.clone()],
                save_directories: vec![directory],
                warnings: Vec::new(),
            }),
        }
    }

    #[test]
    fn memory_card_contents_render_save_and_child_file_without_mutating_actions() {
        let ctx = egui::Context::default();
        let card = sample_ps2_card();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_memory_card_contents(ui, true, std::slice::from_ref(&card), None);
            });
        });
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_memory_card_contents(ui, true, std::slice::from_ref(&card), None);
            });
        });
        assert!(rendered_text_contains(&output, "PS2 Memory Card"));
        assert!(rendered_text_contains(&output, "BASLUS-00000SAVE"));
        assert!(rendered_text_contains(
            &output,
            "shared memory-card container"
        ));
        assert!(!rendered_text_contains(&output, "Export Save"));
        assert!(!rendered_text_contains(&output, "Repair"));
        assert!(!rendered_text_contains(&output, "Delete Save"));
    }

    #[test]
    fn empty_ps2_card_uses_a_neutral_empty_state() {
        let mut card = sample_ps2_card();
        card.ps2_inventory
            .as_mut()
            .unwrap()
            .save_directories
            .clear();
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_memory_card_contents(ui, false, std::slice::from_ref(&card), None);
            });
        });
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_memory_card_contents(ui, false, std::slice::from_ref(&card), None);
            });
        });
        assert!(rendered_text_contains(
            &output,
            "No saves found on this memory card."
        ));
        assert!(!rendered_text_contains(&output, "error"));
    }

    #[test]
    fn save_vault_uses_plain_health_states_and_names_the_source_card() {
        let mut card = sample_ps2_card();
        card.ps2_inventory.as_mut().unwrap().save_directories[0]
            .chain_health
            .clusters = vec![1, 4];
        assert_eq!(
            save_health_label(&card.ps2_inventory.as_ref().unwrap().save_directories[0]).0,
            "Fragmented but readable"
        );
        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_memory_card_contents(ui, false, std::slice::from_ref(&card), None);
            });
        });
        assert!(rendered_text_contains(&output, "Save Vault"));
        assert!(rendered_text_contains(&output, "Source card"));
        assert!(rendered_text_contains(
            &output,
            "Restore always previews the change"
        ));
    }

    #[test]
    fn save_vault_manual_source_is_distinct_and_fails_cleanly() {
        let state = Pcsx2StatusState::Ready {
            generation: 1,
            outcome: found_outcome(empty_inspection()),
        };
        let mut save_vault = Pcsx2SaveVaultState {
            manual_path: Some(PathBuf::from("/tmp/not-a-memory-card.ps2")),
            source: Pcsx2SaveCardSource::Manual,
            manual_inventory: Some(Err("unsupported memory-card format".to_string())),
            manual_loading: None,
        };
        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_pcsx2_panel_with_save_vault(ui, false, None, &state, &mut save_vault);
            });
        });
        assert!(rendered_text_contains(&output, "Manual selection"));
        assert!(rendered_text_contains(&output, "Selected card"));
        assert!(rendered_text_contains(
            &output,
            "unsupported memory-card format"
        ));
        assert!(rendered_text_contains(
            &output,
            "Choose another memory-card image"
        ));
    }

    #[test]
    fn directory_and_warned_files_do_not_expose_export_action() {
        let mut card = sample_ps2_card();
        card.ps2_inventory.as_mut().unwrap().save_directories[0].files[0]
            .entry
            .warnings
            .push(archivefs_core::memory_card_inventory::Ps2InventoryWarning {
                kind: archivefs_core::memory_card_inventory::Ps2CorruptionKind::InvalidFilename,
                message: "unsafe name".into(),
            });
        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_memory_card_contents(ui, false, std::slice::from_ref(&card), None);
            });
        });
        assert!(!rendered_text_contains(&output, "Export File"));
    }

    #[test]
    fn safe_filename_and_zero_length_regular_file_are_supported() {
        let valid = ps2_entry("icon.sys", Ps2DirectoryEntryKind::RegularFile, 0);
        assert_eq!(safe_export_filename(&valid), ("icon.sys".into(), false));
        let unsafe_entry = ps2_entry("bad/name", Ps2DirectoryEntryKind::RegularFile, 0);
        assert_eq!(
            safe_export_filename(&unsafe_entry),
            ("bad_name".into(), true)
        );
        let empty = Ps2SaveFile {
            entry: ps2_entry("empty.dat", Ps2DirectoryEntryKind::RegularFile, 0),
            declared_size_bytes: 0,
            chain_health: Ps2ClusterChainHealth {
                clusters: Vec::new(),
                complete: true,
                warnings: Vec::new(),
            },
        };
        assert!(!export_blocked(&empty));
    }

    #[test]
    fn valid_save_directory_is_eligible_for_psu_export_and_filename_is_deterministic() {
        let mut card = sample_ps2_card();
        let directory = &mut card.ps2_inventory.as_mut().unwrap().save_directories[0];
        directory.entry.kind = Ps2DirectoryEntryKind::Directory;
        directory.entry.created = Some(archivefs_core::memory_card_inventory::Ps2Timestamp {
            raw: [0, 1, 2, 3, 4, 5, 0xea, 0x07],
            year: 2026,
            month: 5,
            day: 4,
            hour: 3,
            minute: 2,
            second: 1,
            timezone: "JST (UTC+09:00)",
        });
        directory.entry.modified = directory.entry.created.clone();
        directory.files[0].entry.created = directory.entry.created.clone();
        directory.files[0].entry.modified = directory.entry.modified.clone();
        assert!(!psu_export_blocked(directory));
        assert_eq!(
            safe_psu_filename(&directory.entry),
            ("BASLUS-00000SAVE.psu".into(), false)
        );
    }

    #[test]
    fn psu_dialog_uses_immutable_source_wording_and_shows_result_facts() {
        let result = PsuExportDialogState::Success(Ps2PsuExportResult {
            destination: PathBuf::from("/tmp/save.psu"),
            output_bytes: 2048,
            sha256: "psuhash".into(),
            file_count: 2,
            source_card_path: PathBuf::from("/tmp/card.ps2"),
            source_card_sha256: "cardhash".into(),
            provenance: "synthetic".into(),
        });
        let ctx = egui::Context::default();
        ctx.data_mut(|data| data.insert_temp(psu_export_dialog_id(), result));
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show_psu_export_dialog(ui, false));
        });
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show_psu_export_dialog(ui, false));
        });
        assert!(rendered_text_contains(&output, "exported as PSU"));
        assert!(rendered_text_contains(&output, "Size: 2048 bytes"));
        assert!(rendered_text_contains(&output, "SHA-256: psuhash"));
        assert!(rendered_text_contains(
            &output,
            "source PS2 memory card and original save were unchanged"
        ));
    }

    #[test]
    fn psu_error_messages_are_plain_and_do_not_offer_other_formats() {
        let message = psu_export_error_message(&Ps2PsuExportError::SourceChanged);
        assert!(message.contains("changed since it was inspected"));
        assert!(!message.contains("MAX"));
        assert!(!message.contains("Ps2PsuExportError"));
    }

    #[test]
    fn refusal_dialog_shows_existing_destination_and_source_read_only_wording() {
        let ctx = egui::Context::default();
        ctx.data_mut(|data| {
            data.insert_temp(
                export_dialog_id(),
                ExportDialogState::Refused(
                    "The destination already exists, so EmuWiz did not overwrite it:\n/tmp/existing".into(),
                ),
            )
        });
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, show_export_dialog);
        });
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, show_export_dialog);
        });
        assert!(rendered_text_contains(&output, "Export refused"));
        assert!(rendered_text_contains(&output, "did not overwrite it"));
        assert!(rendered_text_contains(
            &output,
            "No memory-card data was changed"
        ));
        assert!(!rendered_text_contains(&output, "Ps2FileExportError"));
    }

    #[test]
    fn typed_source_changed_and_symlink_refusals_are_novice_facing() {
        let source_changed = export_error_message(&Ps2FileExportError::SourceChanged);
        assert!(source_changed.contains("changed since it was inspected"));
        let symlink = export_error_message(&Ps2FileExportError::UnsafeDestination(PathBuf::from(
            "/tmp/link",
        )));
        assert!(symlink.contains("including a symlink"));
        assert!(!symlink.contains("Ps2FileExportError"));
    }

    #[test]
    fn success_dialog_shows_result_hash_size_and_immutable_source() {
        let ctx = egui::Context::default();
        ctx.data_mut(|data| {
            data.insert_temp(
                export_dialog_id(),
                ExportDialogState::Success(Ps2FileExportResult {
                    destination: PathBuf::from("/tmp/icon.sys"),
                    bytes_written: 0,
                    sha256: "abc123".into(),
                    source_card_path: PathBuf::from("/tmp/card.ps2"),
                    source_card_sha256: "cardhash".into(),
                    provenance: "synthetic".into(),
                }),
            )
        });
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, show_export_dialog);
        });
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, show_export_dialog);
        });
        assert!(rendered_text_contains(&output, "File exported"));
        assert!(rendered_text_contains(&output, "Size: 0 bytes"));
        assert!(rendered_text_contains(&output, "SHA-256: abc123"));
        assert!(rendered_text_contains(
            &output,
            "source PS2 memory card was unchanged"
        ));
    }

    #[test]
    fn export_surface_has_no_whole_save_actions_and_keeps_advanced_evidence_separate() {
        let ctx = egui::Context::default();
        let card = sample_ps2_card();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_memory_card_contents(ui, true, std::slice::from_ref(&card), None);
            });
        });
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_memory_card_contents(ui, true, std::slice::from_ref(&card), None);
            });
        });
        assert!(rendered_text_contains(&output, "Memory Card Contents"));
        for action in [
            "Export Save",
            "Export PSU",
            "Export MAX",
            "Export CBS",
            "Export SPS",
            "Export XPS",
        ] {
            assert!(!rendered_text_contains(&output, action));
        }
        assert!(rendered_text_contains(
            &output,
            "explicitly restore complete PS2 saves as PSU files"
        ));
    }
}

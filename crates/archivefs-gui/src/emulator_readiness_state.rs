use std::path::PathBuf;

use crate::{
    DolphinLocalProfilesState, DolphinProfilesState, EmulatorSetupFocus, FlycastProfilesState,
    Pcsx2FirmwareEvidenceState, Pcsx2LaunchProfilesState, Pcsx2ProfilesState,
    RememberedEmulatorProfile, RetroArchProfilesState, XeniaProfilesState, bios_projection_page,
    emulator_inventory_page, emulator_setup_overrides, emulator_setup_page, pcsx2_page,
    ready_to_play_page, rpcs3_page,
};

/// UI/session state for emulator setup, readiness, and environment projections.
///
/// Readiness and launch decisions remain owned by the existing core and page
/// adapters. This bundle only consolidates the GUI state, profile probes, and
/// setup overrides that cross those surfaces.
pub(crate) struct EmulatorReadinessState {
    pub(crate) mesen: std::sync::Arc<std::sync::Mutex<crate::emulator_setup::mesen::Controller>>,
    pub(crate) flatpak_save_grants:
        std::sync::Arc<std::sync::Mutex<crate::emulator_setup::flatpak_save_grants::Controller>>,
    pub(crate) hatari: std::sync::Arc<std::sync::Mutex<crate::emulator_setup::hatari::Controller>>,
    pub(crate) beebjit:
        std::sync::Arc<std::sync::Mutex<crate::emulator_setup::beebjit::Controller>>,
    pub(crate) pocket: std::sync::Arc<std::sync::Mutex<crate::emulator_setup::pocket::Controller>>,
    pub(crate) ryujinx:
        std::sync::Arc<std::sync::Mutex<crate::emulator_setup::ryujinx::Controller>>,
    pub(crate) flycast_gdi: crate::emulator_setup::flycast_gdi::Controller,
    pub(crate) vice: crate::launch_readiness_page::vice::Controller,
    pub(crate) ps3_package: crate::launch_readiness_page::ps3_package::Controller,
    pub(crate) xroar_cassette: crate::emulator_setup::xroar_cassette::Controller,
    pub(crate) azahar_homebrew: crate::emulator_setup::azahar_homebrew::Controller,
    pub(crate) vita3k_library: crate::emulator_setup::vita3k_library::Controller,
    pub(crate) cemu: crate::emulator_setup::cemu::Controller,
    #[cfg(target_os = "linux")]
    pub(crate) shadps4:
        std::sync::Arc<std::sync::Mutex<crate::emulator_setup::shadps4::Controller>>,
    pub(crate) retroarch_installation_picker:
        crate::retroarch_installation_setup::InstallationPicker,
    pub(crate) retroarch_profiles: RetroArchProfilesState,
    /// What the current RetroArch scan was based on; a later difference
    /// triggers a rescan (see `revalidate_retroarch_installation`).
    pub(crate) retroarch_installation_fingerprint:
        Option<crate::retroarch_installation_setup::InstallationFingerprint>,
    pub(crate) retroarch_revalidated_at: Option<std::time::Instant>,
    pub(crate) retroarch_core_directory_override: Option<PathBuf>,
    pub(crate) retroarch_core_folder_rejected_pick: Option<PathBuf>,
    /// A chosen folder waits for an explicit review before any setting is written.
    pub(crate) retroarch_core_folder_preview: Option<PathBuf>,
    pub(crate) retroarch_core_folder_reset_preview: bool,
    pub(crate) retroarch_core_folder_save_error: Option<String>,
    pub(crate) emulator_setup_focus: Option<EmulatorSetupFocus>,
    pub(crate) emulator_setup_page: emulator_setup_page::EmulatorSetupPageState,
    pub(crate) emulator_inventory_page: emulator_inventory_page::EmulatorInventoryPageState,
    pub(crate) bios_projection_page: bios_projection_page::BiosProjectionPageState,
    pub(crate) ready_to_play_page: ready_to_play_page::ReadyToPlayPageState,
    pub(crate) emulator_setup_overrides: emulator_setup_overrides::EmulatorPathOverrides,
    /// Which xemu Play uses and where its saves are, in words.
    pub(crate) xemu_drive: crate::emulator_setup::xemu_drive::XemuDriveNote,
    pub(crate) pcsx2_profiles: Pcsx2ProfilesState,
    pub(crate) dolphin_profiles: DolphinProfilesState,
    pub(crate) dolphin_local_profiles: DolphinLocalProfilesState,
    pub(crate) pcsx2_launch_profiles: Pcsx2LaunchProfilesState,
    pub(crate) flycast_profiles: FlycastProfilesState,
    /// Read-only resolver view for DuckStation; see `emulator_setup::profile_resolution`.
    pub(crate) duckstation_resolution:
        crate::emulator_setup::profile_resolution::DuckStationResolutionState,
    pub(crate) duckstation_resolution_generation: u64,
    /// Read-only resolver view for PPSSPP; see `emulator_setup::profile_resolution::ppsspp`.
    pub(crate) ppsspp_resolution:
        crate::emulator_setup::profile_resolution::ppsspp::PpssppResolutionState,
    pub(crate) ppsspp_resolution_generation: u64,
    pub(crate) pcsx2_firmware_evidence: Pcsx2FirmwareEvidenceState,
    pub(crate) xenia_profiles: XeniaProfilesState,
    pub(crate) remembered_emulator_profiles: Vec<RememberedEmulatorProfile>,
    /// The user's explicit emulator choices for launch (shared facility).
    pub(crate) launch_choices: crate::launch_readiness_page::launch_choice::LaunchChoiceState,
    /// "Play once" with another xemu: used for one start of one game, never
    /// saved (owner 2026-12-22). Dropped when that start has begun or ended.
    pub(crate) xemu_once: Option<archivefs_core::patch_manager::XemuOnce>,
    pub(crate) rpcs3_status: rpcs3_page::Rpcs3State,
    pub(crate) rpcs3_status_generation: u64,
    pub(crate) pcsx2_status: pcsx2_page::Pcsx2StatusState,
    pub(crate) pcsx2_save_vault: pcsx2_page::Pcsx2SaveVaultState,
    pub(crate) pcsx2_status_generation: u64,
    pub(crate) pcsx2_status_archive_path: Option<PathBuf>,
    /// Each PCSX2 / Flycast profile's BIOS answer for the launch planner,
    /// reused while its files are unchanged and verified again off the
    /// interface thread; see `firmware_answers::FirmwareAnswerCache`.
    pub(crate) pcsx2_bios_cache: crate::emulator_setup::firmware_answers::FirmwareAnswerCache<
        archivefs_core::patch_manager::Pcsx2BiosAnswer,
    >,
    pub(crate) flycast_bios_cache: crate::emulator_setup::firmware_answers::FirmwareAnswerCache<
        archivefs_core::patch_manager::FlycastSystemFileState,
    >,
}

impl Default for EmulatorReadinessState {
    fn default() -> Self {
        Self {
            xemu_drive: Default::default(),
            mesen: Default::default(),
            flatpak_save_grants: Default::default(),
            cemu: Default::default(),
            hatari: Default::default(),
            beebjit: Default::default(),
            pocket: Default::default(),
            ryujinx: Default::default(),
            flycast_gdi: Default::default(),
            xroar_cassette: Default::default(),
            ps3_package: Default::default(),
            azahar_homebrew: Default::default(),
            vita3k_library: Default::default(),
            vice: Default::default(),
            #[cfg(target_os = "linux")]
            shadps4: Default::default(),
            retroarch_installation_picker: Default::default(),
            retroarch_profiles: RetroArchProfilesState::NotScanned,
            retroarch_installation_fingerprint: None,
            retroarch_revalidated_at: None,
            pcsx2_bios_cache: Default::default(),
            flycast_bios_cache: Default::default(),
            retroarch_core_directory_override: None,
            retroarch_core_folder_rejected_pick: None,
            retroarch_core_folder_preview: None,
            retroarch_core_folder_reset_preview: false,
            retroarch_core_folder_save_error: None,
            emulator_setup_focus: None,
            emulator_setup_page: emulator_setup_page::EmulatorSetupPageState::default(),
            emulator_inventory_page: emulator_inventory_page::EmulatorInventoryPageState::default(),
            bios_projection_page: bios_projection_page::BiosProjectionPageState::default(),
            ready_to_play_page: ready_to_play_page::ReadyToPlayPageState::default(),
            emulator_setup_overrides: emulator_setup_overrides::EmulatorPathOverrides::default(),
            pcsx2_profiles: Pcsx2ProfilesState::NotScanned,
            dolphin_profiles: DolphinProfilesState::NotScanned,
            dolphin_local_profiles: DolphinLocalProfilesState::NotScanned,
            pcsx2_launch_profiles: Pcsx2LaunchProfilesState::NotScanned,
            flycast_profiles: FlycastProfilesState::NotScanned,
            duckstation_resolution:
                crate::emulator_setup::profile_resolution::DuckStationResolutionState::NotScanned,
            duckstation_resolution_generation: 0,
            ppsspp_resolution:
                crate::emulator_setup::profile_resolution::ppsspp::PpssppResolutionState::NotScanned,
            ppsspp_resolution_generation: 0,
            pcsx2_firmware_evidence: Pcsx2FirmwareEvidenceState::NotLoaded,
            xenia_profiles: XeniaProfilesState::NotScanned,
            remembered_emulator_profiles: Vec::new(),
            launch_choices: Default::default(),
            xemu_once: None,
            rpcs3_status: rpcs3_page::Rpcs3State::Idle,
            rpcs3_status_generation: 0,
            pcsx2_status: pcsx2_page::Pcsx2StatusState::Idle,
            pcsx2_save_vault: pcsx2_page::Pcsx2SaveVaultState {
                manual_path: pcsx2_page::load_saved_ps2_card_path(),
                ..Default::default()
            },
            pcsx2_status_generation: 0,
            pcsx2_status_archive_path: None,
        }
    }
}

/// Dolphin's cheat and texture folders, found for the copy Play started
/// before `emulator_id`'s choice changed, are looked for again.
fn forget_folders_found_for_old_choice(
    dolphin_profiles: &mut DolphinProfilesState,
    emulator_id: &str,
) {
    if emulator_id.eq_ignore_ascii_case("dolphin") {
        *dolphin_profiles = DolphinProfilesState::NotScanned;
    }
}

impl EmulatorReadinessState {
    /// An installation choice was saved or forgotten (Use this installation,
    /// Use … instead, Browse, Clear, Forget this choice, Start fresh). Every
    /// cached discovery the choice narrows is scanned again, so Play, Cheats
    /// & Mods and the emulator pages never keep the copies that were offered
    /// under the earlier choice: Play's PCSX2 profiles were kept from the
    /// first scan, so a copy chosen afterwards was "not eligible" while
    /// Emulator Setup, which asks afresh, said it was ready. Dolphin's cheat
    /// folders were found for the copy Play started before, so they are
    /// looked for again: nothing is written into the old copy's folder. A
    /// result still in flight is dropped with its receiver (or by its
    /// generation).
    pub(crate) fn installation_choice_changed(&mut self, emulator_id: &str) {
        forget_folders_found_for_old_choice(&mut self.dolphin_profiles, emulator_id);
        self.pcsx2_launch_profiles = Pcsx2LaunchProfilesState::NotScanned;
        self.pcsx2_profiles = Pcsx2ProfilesState::NotScanned;
        self.flycast_profiles = FlycastProfilesState::NotScanned;
        self.dolphin_profiles = DolphinProfilesState::NotScanned;
        self.dolphin_local_profiles = DolphinLocalProfilesState::NotScanned;
        self.duckstation_resolution_generation += 1;
        self.duckstation_resolution =
            crate::emulator_setup::profile_resolution::DuckStationResolutionState::NotScanned;
        self.ppsspp_resolution_generation += 1;
        self.ppsspp_resolution =
            crate::emulator_setup::profile_resolution::ppsspp::PpssppResolutionState::NotScanned;
        self.pcsx2_status_generation += 1;
        self.pcsx2_status = pcsx2_page::Pcsx2StatusState::Idle;
        self.rpcs3_status_generation += 1;
        self.rpcs3_status = rpcs3_page::Rpcs3State::Idle;
        if emulator_id.eq_ignore_ascii_case("xemu") {
            self.forget_xemu_drive_reads();
        }
    }

    pub(crate) fn new() -> Self {
        Self {
            retroarch_core_directory_override: crate::load_retroarch_core_directory_override(),
            emulator_setup_overrides: crate::emulator_setup_overrides::EmulatorPathOverrides::load(
            ),
            remembered_emulator_profiles: crate::load_remembered_emulator_profiles_default()
                .unwrap_or_default(),
            launch_choices:
                crate::launch_readiness_page::launch_choice::LaunchChoiceState::load_default(),
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// After the Dolphin choice changes (Use this installation, Forget,
    /// Browse, Clear, Start fresh) the cheat and texture folders are looked
    /// for again, so nothing keeps the old copy's folder; another
    /// emulator's choice leaves them alone.
    #[test]
    fn a_dolphin_choice_change_makes_the_cheat_folders_be_looked_for_again() {
        let ready = || {
            DolphinProfilesState::Ready(archivefs_core::patch_manager::DolphinProfileDiscovery {
                profiles: Vec::new(),
                warnings: Vec::new(),
                complete: true,
            })
        };
        let mut profiles = ready();
        forget_folders_found_for_old_choice(&mut profiles, "PCSX2");
        assert!(matches!(profiles, DolphinProfilesState::Ready(_)));
        for id in ["Dolphin", "dolphin"] {
            let mut profiles = ready();
            forget_folders_found_for_old_choice(&mut profiles, id);
            assert!(matches!(profiles, DolphinProfilesState::NotScanned));
        }
    }
}

#[cfg(all(test, unix))]
mod installation_choice_tests {
    use super::*;
    use crate::Pcsx2LaunchProfilesReady;
    use archivefs_core::emulator_install_choice::{Choice, set_in_memory_for_test};
    use archivefs_core::patch_manager::{
        Pcsx2ProfileDiscoveryRoots, discover_pcsx2_profiles, resolve_pcsx2_native_launch_binding,
    };
    use std::fs;
    use std::path::Path;

    fn program(path: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        path.to_path_buf()
    }

    /// Play's PCSX2 scan as `start_pcsx2_launch_profile_scan` runs it, on
    /// roots built under `root` (never the real HOME or PATH).
    fn scan_if_needed(state: &mut EmulatorReadinessState, root: &Path) {
        if !matches!(
            state.pcsx2_launch_profiles,
            Pcsx2LaunchProfilesState::NotScanned
        ) {
            return;
        }
        let home = root.join("home");
        let roots = Pcsx2ProfileDiscoveryRoots {
            xdg_config_home: home.join(".config"),
            xdg_data_home: home.join(".local/share"),
            documents_home: home.join("Documents"),
            home,
            flatpak_system_root: root.join("system-flatpak"),
            appimage_directory: None,
            portable_configuration_roots: Vec::new(),
            explicit_executables: archivefs_core::emulator_install_choice::chosen_programs("PCSX2"),
            path_override: Some(vec![root.join("bin")]),
        };
        let discovery = discover_pcsx2_profiles(&roots).unwrap();
        state.pcsx2_launch_profiles =
            Pcsx2LaunchProfilesState::Ready(Pcsx2LaunchProfilesReady { discovery, roots });
    }

    /// The program Play's eligibility check binds, as `readiness_input`
    /// computes it from the cached scan.
    fn play_binds(state: &EmulatorReadinessState) -> Vec<PathBuf> {
        let Pcsx2LaunchProfilesState::Ready(ready) = &state.pcsx2_launch_profiles else {
            return Vec::new();
        };
        ready
            .discovery
            .profiles
            .iter()
            .filter_map(|profile| resolve_pcsx2_native_launch_binding(profile, &ready.roots).ok())
            .map(|binding| binding.executable)
            .collect()
    }

    /// Choosing copy B after Play scanned with copy A chosen: Play's cached
    /// PCSX2 profiles are scanned again and bind B, not A.
    #[test]
    fn a_new_choice_rescans_plays_pcsx2_profiles() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("home/.config/PCSX2/inis")).unwrap();
        let a = program(&root.join("bin/pcsx2-qt"));
        let b = program(&root.join("home/Applications/pcsx2-v2.2.0-x64-Qt.AppImage"));
        let mut state = EmulatorReadinessState::default();

        set_in_memory_for_test("PCSX2", Some(Choice::Path { path: a.clone() }));
        scan_if_needed(&mut state, root);
        assert_eq!(play_binds(&state), vec![a.clone()]);

        // Without the reset the earlier scan is kept and Play binds A.
        set_in_memory_for_test("PCSX2", Some(Choice::Path { path: b.clone() }));
        scan_if_needed(&mut state, root);
        let stale = play_binds(&state);

        state.installation_choice_changed("PCSX2");
        scan_if_needed(&mut state, root);
        let fresh = play_binds(&state);

        // Forgetting the choice leaves both copies: Play asks again.
        set_in_memory_for_test("PCSX2", None);
        state.installation_choice_changed("PCSX2");
        scan_if_needed(&mut state, root);
        let forgotten = play_binds(&state);

        assert_eq!(stale, vec![a]);
        assert_eq!(fresh, vec![b]);
        assert!(forgotten.is_empty(), "{forgotten:?}");
    }
}

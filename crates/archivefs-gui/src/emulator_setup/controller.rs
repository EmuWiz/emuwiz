use super::media_checks::Checked;
use crate::*;

use super::profile_resolution::ppsspp::{
    PpssppResolutionInputs, PpssppResolutionState, spawn_ppsspp_resolution,
};
use super::profile_resolution::{
    DuckStationResolutionInputs, DuckStationResolutionState, DuckStationResolutionView,
    ResolutionView, ResolverSubject, present_resolution, present_resolution_for,
    show_profile_resolution, spawn_duckstation_resolution,
};

impl ArchiveFsApp {
    /// The persisted catalogue row for `path` when the scan's detector catalogued
    /// it as a ScummVM game folder. The scan, not the filesystem scanner that
    /// feeds the live record list, is what discovers these.
    /// The runnable content for `path` when the page's persisted catalogue
    /// row is never-mounted content that is still a regular file (see
    /// `catalogued_loose_content`), by core's own per-kind rule; else `None`.
    pub(crate) fn catalogued_loose_content_ref(
        &self,
        path: &Path,
    ) -> Checked<Option<archivefs_core::launch::LaunchContentRef>> {
        use super::media_checks;
        match self.catalogued_loose_content.as_ref() {
            // Not "no content" while the file's kind is still being read.
            // A file that cannot be read has no runnable content, as before.
            Some((row_path, kind)) if row_path == path => match media_checks::facts(path) {
                Checked::Checking => Checked::Checking,
                Checked::Failed(_) => Checked::Known(None),
                // Gone, or not a file: nothing to run.
                Checked::Known(None) => Checked::Known(None),
                Checked::Known(Some(_)) if super::catalogued_content_shape_ok(*kind, path) => {
                    media_checks::loose_content(*kind, path)
                }
                Checked::Known(Some(_)) => Checked::Known(None),
            },
            _ => Checked::Known(None),
        }
    }

    /// Whether `path` is a catalogued `arcade_set_directory`. The page's own
    /// catalogue row (handed over by Blue) is checked first: the saved-library
    /// snapshot is not loaded on the v2 Library/Game Details routes, so it
    /// cannot be the only source or the MAME probe would never be asked.
    pub(crate) fn is_catalogued_arcade_set_directory(&self, path: &Path) -> bool {
        self.catalogued_loose_content
            .as_ref()
            .is_some_and(|(row_path, kind)| {
                row_path == path && *kind == archivefs_core::ArchiveKind::ArcadeSetDirectory
            })
            || self.database_state.snapshot().is_some_and(|snapshot| {
                snapshot
                    .archives
                    .iter()
                    .any(|a| a.archive_kind == "arcade_set_directory" && a.absolute_path == path)
            })
    }

    pub(crate) fn persisted_scummvm_folder(
        &self,
        path: &Path,
    ) -> Option<&archivefs_core::PersistedArchive> {
        let matches = |archive: &&archivefs_core::PersistedArchive| {
            archive.archive_kind == "scummvm_directory" && archive.absolute_path == path
        };
        self.catalogued_scummvm_folder
            .as_ref()
            .filter(matches)
            .or_else(|| {
                self.database_state
                    .snapshot()?
                    .archives
                    .iter()
                    .find(matches)
            })
    }

    /// Whether the saved evidence for `path` is current: the persisted row
    /// (what the Library shows) and the live record (when loaded) must both
    /// say the last inspection completed.
    pub(crate) fn evidence_freshness_for(
        &self,
        path: &Path,
        live: Option<&LoadedData>,
    ) -> archivefs_core::launch::EvidenceFreshness {
        use archivefs_core::launch::EvidenceFreshness;
        // The page's own row is the freshest word (Blue hands it over with
        // the row and may never load the library snapshot on this route).
        if let Some((row_path, health)) = self.catalogued_row_health.as_ref()
            && row_path == path
        {
            return EvidenceFreshness::from_stored_health(health);
        }
        let persisted = self
            .database_state
            .snapshot()
            .and_then(|snapshot| {
                snapshot
                    .archives
                    .iter()
                    .find(|archive| archive.absolute_path == path)
            })
            .map(|archive| EvidenceFreshness::from_stored_health(&archive.last_known_health));
        let record = live
            .and_then(|data| {
                data.records
                    .iter()
                    .find(|record| record.mount_plan.archive.path == path)
            })
            .map(|record| EvidenceFreshness::from_health(record.health));
        if persisted.is_some_and(EvidenceFreshness::is_incomplete)
            || record.is_some_and(EvidenceFreshness::is_incomplete)
        {
            EvidenceFreshness::InspectionIncomplete
        } else {
            EvidenceFreshness::Current
        }
    }

    /// Emulator Adapter Batch B: starts the one real, background RPCS3
    /// environment check. Explicit only (a button press); never called
    /// automatically. `verified_title_id` must already be authoritative -
    /// this method never derives one; see `rpcs3_page`'s own module doc.
    pub(crate) fn start_rpcs3_status_load(
        &mut self,
        context: egui::Context,
        verified_title_id: Option<String>,
    ) {
        self.emulator_readiness.rpcs3_status_generation += 1;
        let generation = self.emulator_readiness.rpcs3_status_generation;
        let (sender, receiver) = mpsc::channel();
        self.emulator_readiness.rpcs3_status = rpcs3_page::Rpcs3State::Loading {
            generation,
            receiver,
        };
        thread::spawn(move || {
            let outcome = rpcs3_page::gather_rpcs3_status(verified_title_id);
            let _ = sender.send((generation, outcome));
            context.request_repaint();
        });
    }

    /// Emulator Adapter Batch B: applies the pure
    /// [`rpcs3_page::Rpcs3Action`] the panel returned this frame - the
    /// only thing it can ever ask for, and read-only.
    pub(crate) fn handle_rpcs3_action(
        &mut self,
        context: &egui::Context,
        action: Option<rpcs3_page::Rpcs3Action>,
    ) {
        if let Some(rpcs3_page::Rpcs3Action::OpenEmulatorSetup) = action {
            self.navigate_to_main_view(crate::navigation::MainView::EmulatorSetup);
        } else if let Some(rpcs3_page::Rpcs3Action::Load) = action {
            // No selected-ROM identity pipeline reaches this branch of the
            // GUI yet (see `rpcs3_page`'s own module doc) - always `None`
            // for now, so this panel only ever shows RPCS3's own
            // environment health, never a game mapping. Once a verified
            // PS3 title ID becomes available here, thread it through
            // unchanged rather than deriving one in this method.
            self.start_rpcs3_status_load(context.clone(), None);
        }
    }

    /// Emulator Adapter Batch B: drains a completed RPCS3 status check,
    /// discarding anything whose generation is no longer current - the
    /// same stale-result guard every other background loader in this app
    /// uses.
    pub(crate) fn poll_rpcs3_status(&mut self) {
        if let rpcs3_page::Rpcs3State::Loading {
            generation,
            receiver,
        } = &self.emulator_readiness.rpcs3_status
            && let Ok((message_generation, outcome)) = receiver.try_recv()
            && message_generation == *generation
        {
            self.emulator_readiness.rpcs3_status = rpcs3_page::Rpcs3State::Ready {
                generation: message_generation,
                outcome,
            };
        }
    }

    pub(crate) fn start_pcsx2_status_load(
        &mut self,
        context: egui::Context,
        archive_path: Option<PathBuf>,
        verified_ps2_serial: Option<String>,
        verified_executable_crc: Option<String>,
    ) {
        self.emulator_readiness.pcsx2_status_generation += 1;
        let generation = self.emulator_readiness.pcsx2_status_generation;
        self.emulator_readiness.pcsx2_status_archive_path = archive_path;
        let (sender, receiver) = mpsc::channel();
        self.emulator_readiness.pcsx2_status = pcsx2_page::Pcsx2StatusState::Loading {
            generation,
            receiver,
        };
        thread::spawn(move || {
            let outcome =
                pcsx2_page::gather_pcsx2_status(verified_ps2_serial, verified_executable_crc);
            let _ = sender.send((generation, outcome));
            context.request_repaint();
        });
    }

    /// PCSX2 GUI Integration Batch H2: resets the PCSX2 status panel to
    /// `Idle` whenever the focused selected-ROM archive has changed since
    /// the current (or in-flight) result was loaded for, so a stale
    /// per-title mapping for the previous selection is never shown against
    /// the new one. Cheap no-op when the selection has not changed. Called
    /// once per frame right before rendering the panel.
    pub(crate) fn invalidate_pcsx2_status_if_selection_changed(
        &mut self,
        focused_archive: Option<&Path>,
    ) {
        if self.emulator_readiness.pcsx2_status_archive_path.as_deref() != focused_archive {
            self.emulator_readiness.pcsx2_status = pcsx2_page::Pcsx2StatusState::Idle;
            self.emulator_readiness.pcsx2_status_archive_path =
                focused_archive.map(Path::to_path_buf);
        }
    }

    /// PCSX2 GUI Integration Batch H2: applies the pure
    /// [`pcsx2_page::Pcsx2StatusAction`] the panel returned this frame -
    /// the only thing it can ever ask for, and read-only. The verified PS2
    /// serial/CRC come exclusively from `pcsx2_identity_for_workflow`,
    /// which itself only ever surfaces a value core already marked
    /// `IdentityStatus::Verified` (see that helper and
    /// `Pcsx2GameIdentity::from_report`) - an unresolved, ambiguous, or
    /// conflicting selection, or one for which no cheat workflow has been
    /// opened yet, yields `None` here, exactly like RPCS3's still-pending
    /// wiring above.
    pub(crate) fn handle_pcsx2_action(
        &mut self,
        context: &egui::Context,
        action: Option<pcsx2_page::Pcsx2StatusAction>,
    ) {
        if let Some(pcsx2_page::Pcsx2StatusAction::ChooseMemoryCard(path)) = action {
            pcsx2_page::save_saved_ps2_card_path(&path);
            self.start_pcsx2_manual_card_load(context.clone(), path);
        } else if let Some(pcsx2_page::Pcsx2StatusAction::UsePcsx2MemoryCard) = action {
            self.emulator_readiness.pcsx2_save_vault.source =
                pcsx2_page::Pcsx2SaveCardSource::Pcsx2;
            self.emulator_readiness.pcsx2_save_vault.manual_inventory = None;
            self.emulator_readiness.pcsx2_save_vault.manual_loading = None;
        } else if let Some(pcsx2_page::Pcsx2StatusAction::OpenEmulatorSetup) = action {
            self.navigate_to_main_view(crate::navigation::MainView::EmulatorSetup);
        } else if let Some(pcsx2_page::Pcsx2StatusAction::Load) = action {
            let identity = self
                .cheat_workflow
                .as_ref()
                .and_then(pcsx2_identity_for_workflow);
            let verified_ps2_serial = identity.as_ref().and_then(|id| id.serial.clone());
            let verified_executable_crc = identity
                .as_ref()
                .and_then(|id| id.verified_crc())
                .map(str::to_string);
            let archive_path = self.archive_context.focused.clone();
            self.start_pcsx2_status_load(
                context.clone(),
                archive_path,
                verified_ps2_serial,
                verified_executable_crc,
            );
        }
    }

    pub(crate) fn start_pcsx2_manual_card_load(&mut self, context: egui::Context, path: PathBuf) {
        let (sender, receiver) = mpsc::channel();
        let inspection_path = path.clone();
        self.emulator_readiness.pcsx2_save_vault.source = pcsx2_page::Pcsx2SaveCardSource::Manual;
        self.emulator_readiness.pcsx2_save_vault.manual_path = Some(path);
        self.emulator_readiness.pcsx2_save_vault.manual_inventory = None;
        self.emulator_readiness.pcsx2_save_vault.manual_loading = Some(receiver);
        thread::spawn(move || {
            let result =
                archivefs_core::memory_card_inventory::inspect_memory_card(&inspection_path)
                    .map_err(|error| error.to_string());
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    pub(crate) fn poll_pcsx2_manual_card(&mut self) {
        let Some(receiver) = self
            .emulator_readiness
            .pcsx2_save_vault
            .manual_loading
            .as_ref()
        else {
            return;
        };
        if let Ok(result) = receiver.try_recv() {
            self.emulator_readiness.pcsx2_save_vault.manual_loading = None;
            self.emulator_readiness.pcsx2_save_vault.manual_inventory = Some(result);
        }
    }

    /// PCSX2 GUI Integration Batch H2: drains a completed PCSX2 status
    /// check, discarding anything whose generation is no longer current -
    /// the same stale-result guard every other background loader in this
    /// app uses.
    pub(crate) fn poll_pcsx2_status(&mut self) {
        if let pcsx2_page::Pcsx2StatusState::Loading {
            generation,
            receiver,
        } = &self.emulator_readiness.pcsx2_status
            && let Ok((message_generation, outcome)) = receiver.try_recv()
            && message_generation == *generation
        {
            self.emulator_readiness.pcsx2_status = pcsx2_page::Pcsx2StatusState::Ready {
                generation: message_generation,
                outcome,
            };
        }
    }

    /// Applies the pure [`emulator_setup_page::EmulatorSetupAction`] the page
    /// returned this frame - the only thing it can ever ask for. An override
    /// change is persisted through `emulator_setup_overrides` and always
    /// followed by the same read-only Doctor rescan a manual "Check
    /// emulators" click starts, so remediation and manual checks share one
    /// code path and one notion of "up to date".
    pub(crate) fn handle_emulator_setup_action(
        &mut self,
        action: Option<emulator_setup_page::EmulatorSetupAction>,
        context: &egui::Context,
    ) {
        match action {
            Some(emulator_setup_page::EmulatorSetupAction::CheckEmulators) => {
                self.start_doctor_scan(context.clone());
            }
            Some(emulator_setup_page::EmulatorSetupAction::SetExecutableOverride(
                emulator,
                path,
            )) => {
                // Browse chooses that program, as "Use this installation"
                // does: the shared choice every page and Play read, and the
                // program setting.
                if let Some(choice_id) = program_choice_id(emulator) {
                    self.emulator_readiness
                        .note_xemu_drive_before_choice(choice_id);
                    crate::emulator_install_choice::set(
                        choice_id,
                        Some(crate::emulator_install_choice::Choice::Path { path: path.clone() }),
                    );
                    self.emulator_readiness
                        .installation_choice_changed(choice_id);
                }
                self.emulator_readiness.choose_program(emulator, Some(path));
                #[cfg(target_os = "linux")]
                if emulator == crate::emulator_setup_overrides::OverridableEmulator::ShadPs4 {
                    self.emulator_readiness.shadps4.lock().unwrap().invalidate();
                    context.request_repaint();
                    return;
                }
                self.start_doctor_scan(context.clone());
            }
            Some(emulator_setup_page::EmulatorSetupAction::SetConfigurationFolderOverride(
                emulator,
                path,
            )) => {
                self.emulator_readiness
                    .emulator_setup_overrides
                    .set_configuration_folder(emulator, Some(path));
                self.start_doctor_scan(context.clone());
            }
            Some(emulator_setup_page::EmulatorSetupAction::ResetExecutableOverride(emulator)) => {
                // Clear also forgets the saved choice (only the choices file;
                // nothing is uninstalled). A choices file that can't be read
                // is left alone: Emulator Setup already says so.
                if let Some(choice_id) = program_choice_id(emulator) {
                    self.emulator_readiness
                        .note_xemu_drive_before_choice(choice_id);
                    let _ = crate::emulator_install_choice::forget(choice_id);
                    self.emulator_readiness
                        .installation_choice_changed(choice_id);
                }
                self.emulator_readiness.choose_program(emulator, None);
                #[cfg(target_os = "linux")]
                if emulator == crate::emulator_setup_overrides::OverridableEmulator::ShadPs4 {
                    self.emulator_readiness.shadps4.lock().unwrap().invalidate();
                    context.request_repaint();
                    return;
                }
                self.start_doctor_scan(context.clone());
            }
            Some(emulator_setup_page::EmulatorSetupAction::ResetConfigurationFolderOverride(
                emulator,
            )) => {
                self.emulator_readiness
                    .emulator_setup_overrides
                    .set_configuration_folder(emulator, None);
                self.start_doctor_scan(context.clone());
            }
            Some(emulator_setup_page::EmulatorSetupAction::StartXeniaOnce(executable)) => {
                let started = archivefs_core::patch_manager::xenia_data_home_from_environment()
                    .ok_or_else(|| "the home folder is unknown".to_string())
                    .and_then(|data_home| {
                        archivefs_core::launch::xenia_first_start::start_xenia_for_first_setup(
                            &executable,
                            &data_home,
                        )
                    });
                if let Err(reason) = started {
                    self.emulator_readiness.emulator_setup_page.reject(
                        crate::emulator_setup_overrides::OverridableEmulator::Xenia,
                        format!("Xenia was not started: {reason}."),
                    );
                }
            }
            None => {}
        }
    }

    /// The dedicated "Emulator Setup" destination: the same read-only Doctor
    /// readiness check the Diagnostics tab runs, presented as its own
    /// clearly-named page so emulator setup is discoverable without entering
    /// "Problems & Repair". Per-emulator rows appear in the scan's
    /// "Emulators" / "Emulator profiles" categories once the check has run.
    /// `emulator_setup_page::show` also renders a small "Frontends" section
    /// (currently just ES-DE) below the emulator candidates - frontends are
    /// not emulators, so they are kept out of the `LAUNCH_COMPATIBILITY`
    /// candidate grid and shown separately instead. See "ES-DE INTEGRATION
    /// VISIBILITY + SETUP FIX V1".
    pub(crate) fn show_emulator_setup_page(&mut self, ui: &mut egui::Ui, context: &egui::Context) {
        self.emulator_readiness
            .emulator_setup_overrides
            .refresh_shadps4_from_disk();
        // One-shot navigation hint: `take()` here means the first frame
        // after a repair-action navigation may scroll the relevant card
        // into view, and every later frame (and any manual scroll) is left
        // alone. Sidebar/Home navigation never sets this, so it is `None`.
        let (focus_retroarch, focus_emulator) =
            match self.emulator_readiness.emulator_setup_focus.take() {
                Some(EmulatorSetupFocus::RetroArch) => (true, None),
                Some(EmulatorSetupFocus::Emulator(name)) => (false, Some(name)),
                None => (false, None),
            };
        // RetroArch has a dedicated, cached discovery lane because its
        // profile/environment scan is also used by Cheats & Mods. Starting
        // it here makes Emulator Setup truthful on first use without moving
        // filesystem work into the pure Doctor runner.
        if matches!(
            self.emulator_readiness.retroarch_profiles,
            RetroArchProfilesState::NotScanned
        ) {
            self.start_retroarch_profile_scan(context.clone());
        }
        self.revalidate_retroarch_installation(context);
        // One emulator's own page (opened from its tile or a game) leaves out
        // what belongs to the others.
        use crate::gui_v2::setup_target::{hides, is_alone};
        if is_alone(context) {
            ui.heading("Setup");
        } else {
            widgets::workflow_header(
                ui,
                "Emulators",
                "Check which emulators are installed and ready.",
            );
        }
        let setup_action = emulator_setup_page::show(
            ui,
            &mut self.emulator_readiness.emulator_setup_page,
            self.doctor_repair
                .doctor_scan
                .displayed()
                .map(|outcome| outcome.scan.findings.as_slice()),
            self.doctor_repair.doctor_scan.is_running(),
            match &self.emulator_readiness.retroarch_profiles {
                RetroArchProfilesState::NotScanned => {
                    emulator_setup_page::RetroArchSetupStatus::NotChecked
                }
                RetroArchProfilesState::Scanning { .. } => {
                    emulator_setup_page::RetroArchSetupStatus::Checking
                }
                RetroArchProfilesState::Error(_) => {
                    emulator_setup_page::RetroArchSetupStatus::Blocked
                }
                RetroArchProfilesState::Ready(discovery) => {
                    if discovery.profiles.iter().any(|profile| profile.eligible) {
                        emulator_setup_page::RetroArchSetupStatus::Ready
                    } else {
                        emulator_setup_page::RetroArchSetupStatus::NeedsSetup
                    }
                }
            },
            focus_emulator.as_deref(),
            &self.emulator_readiness.emulator_setup_overrides,
        );
        // Any setup action may have changed what the resolver would see
        // (an override, a re-check); the read-only view re-resolves.
        let setup_changed = setup_action.is_some();
        self.handle_emulator_setup_action(setup_action, context);
        if setup_changed {
            self.invalidate_duckstation_resolution();
            self.invalidate_ppsspp_resolution();
        }
        // Below the main controls on purpose, and shut: these two read-outs are
        // technical detail; the card above is what Play really does.
        if !(hides(context, "duckstation") && hides(context, "ppsspp")) {
            egui::CollapsingHeader::new("Advanced details")
                .id_salt("emulator-setup-advanced-details")
                // Tests read the panels inside, so they start open there.
                .default_open(cfg!(test))
                .show(ui, |ui| {
                    ui.label(
                        "How EmuWiz looked at DuckStation and PPSSPP. For your information only: \
                     the cards above show what happens when you press Play.",
                    );
                    if !hides(context, "duckstation") {
                        self.show_duckstation_profile_resolution(ui, context);
                    }
                    if !hides(context, "ppsspp") {
                        self.show_ppsspp_profile_resolution(ui, context);
                    }
                });
        }
        ui.add_space(theme::SECTION_GAP);
        // The managed-emulator download catalogue is always shown: a beginner
        // must be able to see whether an emulator is installed, available to
        // download automatically, or manual-install-only without first running
        // Full diagnostics. The section runs its own bounded, read-only on-disk
        // discovery (`EmulatorDownloadPageState::poll` -> `refresh`); it never
        // depends on `doctor_scan`, and the readiness checks above (and Doctor)
        // remain authoritative for whether Play is available.
        // When RetroArch needs fixing, its card comes first so the repair is
        // visible without scrolling past a catalogue that keeps growing.
        let retroarch_needs_attention = matches!(
            self.emulator_readiness.retroarch_profiles,
            RetroArchProfilesState::Error(_)
        ) || self
            .emulator_readiness
            .retroarch_core_folder_rejected_pick
            .is_some();
        let retroarch_here = !hides(context, "retroarch");
        if retroarch_needs_attention && retroarch_here {
            self.show_retroarch_core_folder_card(ui, context, focus_retroarch);
            ui.add_space(theme::SECTION_GAP);
        }
        if let Some(action) = self.emulator_download_page.show_bootstrap(ui) {
            self.emulator_download_page.handle(action, context.clone());
        }
        ui.add_space(theme::SECTION_GAP);
        if !retroarch_needs_attention && retroarch_here {
            self.show_retroarch_core_folder_card(ui, context, focus_retroarch);
            ui.add_space(theme::SECTION_GAP);
        }
        #[cfg(any())]
        fn show_emulator_setup_summary(
            ui: &mut egui::Ui,
            outcome: Option<&DoctorScanOutcome>,
            checking: bool,
            retroarch_profiles: &RetroArchProfilesState,
            focused_emulator: Option<&str>,
        ) -> bool {
            let mut check_emulators = false;
            widgets::card(ui, |ui| {
                ui.heading("Emulator readiness");
                let Some(outcome) = outcome else {
                    if checking {
                        widgets::empty_state(
                            ui,
                            "Checking emulators…",
                            "EmuWiz is checking the supported emulators on this computer.",
                            None,
                        );
                    } else if widgets::empty_state(
                        ui,
                        "Emulators have not been checked",
                        "Check the supported emulators on this computer before trying to play.",
                        Some("Check emulators"),
                    ) {
                        check_emulators = true;
                    }
                    return;
                };
                let emulators = [
                    "Dolphin",
                    "PCSX2",
                    "PPSSPP",
                    "RPCS3",
                    "xemu",
                    "Xenia",
                    "DuckStation",
                    "RetroArch",
                    "ScummVM",
                    "shadPS4",
                ];
                let mut not_found = Vec::new();
                for name in emulators {
                    let matching = outcome.scan.findings.iter().find(|finding| {
                        matches!(
                            finding.category,
                            DoctorCategory::Emulators | DoctorCategory::EmulatorProfiles
                        ) && (finding.title.contains(name)
                            || finding.explanation.contains(name)
                            || finding.evidence.iter().any(|line| line.contains(name)))
                    });
                    let installation = outcome.scan.findings.iter().find(|finding| {
                        finding.category == DoctorCategory::EmulatorProfiles
                            && finding.title == format!("{name} installation found")
                    });
                    if matching.is_none() && name != "RetroArch" {
                        not_found.push(name);
                        continue;
                    }
                    let focused = focused_emulator == Some(name);
                    if focused {
                        ui.scroll_to_cursor(Some(egui::Align::Center));
                    }
                    ui.group(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(egui::RichText::new(name).strong());
                            match matching {
                                // Integration (Merge Rule 3): a discovered shadPS4
                                // is explicitly "Needs setup" - PS4 launch support
                                // is not claimed, so it never reads "Ready" or the
                                // generic "Setup incomplete".
                                Some(finding)
                                    if name == "shadPS4"
                                        && finding.title.contains("installation found") =>
                                {
                                    widgets::status_badge(
                                        ui,
                                        "Needs setup",
                                        widgets::StatusTone::Pending,
                                    );
                                }
                                Some(finding)
                                    if finding.title.contains("ready to launch")
                                        && finding.severity == DoctorSeverity::Info =>
                                {
                                    widgets::status_badge(
                                        ui,
                                        "Ready",
                                        widgets::StatusTone::Success,
                                    );
                                }
                                Some(_) => {
                                    widgets::status_badge(
                                        ui,
                                        "Setup incomplete",
                                        widgets::StatusTone::Warning,
                                    );
                                }
                                None => {
                                    let (label, tone) =
                                        retroarch_integration_presentation(retroarch_profiles);
                                    widgets::status_badge(ui, label, tone);
                                }
                            }
                        });
                        match matching {
                            Some(finding)
                                if name == "shadPS4"
                                    && finding.title.contains("installation found") =>
                            {
                                // Plain explanation inline; the raw discovery
                                // path stays under Technical details below.
                                ui.label(
                                    "shadPS4 is installed, but PS4 game identity and launch \
                                     support are not enabled yet.",
                                );
                            }
                            Some(finding)
                                if finding.title.contains("ready to launch")
                                    && finding.severity == DoctorSeverity::Info =>
                            {
                                ui.label("Ready to launch games.");
                            }
                            Some(finding) => {
                                let next_step = if finding.severity == DoctorSeverity::Info {
                                    "EmuWiz found this emulator, but setup is not complete."
                                } else {
                                    "Open Full diagnostics for the recommended next step."
                                };
                                // Integration: 1c825e7's flattened body wins here.
                                // The PS4 branch's discovered-but-unconfigured
                                // shadPS4 state is preserved by the dedicated
                                // `Some(finding) if name == "shadPS4"` arm above
                                // (rewoven into this structure); a shadPS4 that is
                                // *not* discovered falls to the beginner-consistent
                                // "Other supported emulators" list like every other
                                // undetected emulator (Merge Rule 3).
                                ui.label(next_step);
                            }
                            None => match retroarch_profiles {
                                RetroArchProfilesState::Scanning { .. } => {
                                    ui.label("Checking RetroArch setup…");
                                }
                                RetroArchProfilesState::Ready(_) => {
                                    ui.label("See the RetroArch card below for current setup.");
                                }
                                _ => {
                                    ui.label("Try the RetroArch check below.");
                                }
                            },
                        }
                        if let Some(finding) = matching {
                            widgets::technical_details(ui, ("emulator-finding", name), |ui| {
                                ui.label(&finding.explanation);
                                if let Some(evidence) = installation {
                                    ui.label(egui::RichText::new("Installation evidence").strong());
                                    for line in &evidence.evidence {
                                        ui.label(line);
                                    }
                                }
                            });
                        } else if let Some(evidence) = installation {
                            widgets::technical_details(ui, ("emulator-installation", name), |ui| {
                                for line in &evidence.evidence {
                                    ui.label(line);
                                }
                            });
                        }
                    });
                }
                let focus_is_not_found =
                    focused_emulator.is_some_and(|focused| not_found.contains(&focused));
                if !not_found.is_empty() {
                    egui::CollapsingHeader::new("Other supported emulators")
                        .id_salt("emulator-setup-not-found")
                        .default_open(focus_is_not_found)
                        .show(ui, |ui| {
                            for name in not_found {
                                if focused_emulator == Some(name) {
                                    ui.scroll_to_cursor(Some(egui::Align::Center));
                                }
                                ui.horizontal(|ui| {
                                    ui.label(name);
                                    widgets::status_badge(
                                        ui,
                                        "Not found",
                                        widgets::StatusTone::Pending,
                                    );
                                });
                            }
                        });
                }
            });
            check_emulators
        }
        egui::CollapsingHeader::new("Full diagnostics")
            .id_salt("emulator-setup-full-diagnostics")
            .default_open(false)
            .show(ui, |ui| self.show_doctor_page_body(ui, context));
    }

    /// The normal-user RetroArch layer for Emulator Setup: one badge, one
    /// sentence, the three repair actions, and a Technical details
    /// expander. Every readiness word comes from
    /// [`retroarch_core_setup::core_folder_readiness`], a pure projection
    /// of the shared discovery state - this method never re-derives core
    /// availability or launch readiness. "Check again" and the post-pick
    /// / post-reset refresh all go through the one existing
    /// [`Self::start_retroarch_profile_scan`] lane.
    ///
    /// `focus_retroarch` is the one-shot navigation hint from
    /// `show_emulator_setup_page`: when `true` (a repair-action arrival)
    /// this card is scrolled into view once, aligned to the top. It never
    /// expands Technical details and never re-scrolls on later frames.
    pub(crate) fn show_retroarch_core_folder_card(
        &mut self,
        ui: &mut egui::Ui,
        context: &egui::Context,
        focus_retroarch: bool,
    ) {
        use retroarch_core_setup::{
            CoreFolderMode, CoreFolderReadinessKind, CoreFolderScan, core_folder_readiness,
        };

        let mode = CoreFolderMode::from_override(
            self.emulator_readiness
                .retroarch_core_directory_override
                .as_deref(),
        );
        let scanning = matches!(
            self.emulator_readiness.retroarch_profiles,
            RetroArchProfilesState::Scanning { .. }
        );
        let readiness = {
            let scan = match &self.emulator_readiness.retroarch_profiles {
                RetroArchProfilesState::NotScanned => CoreFolderScan::NotScanned,
                RetroArchProfilesState::Scanning { .. } => CoreFolderScan::Scanning,
                RetroArchProfilesState::Error(message) => CoreFolderScan::Failed(message.as_str()),
                RetroArchProfilesState::Ready(discovery) => CoreFolderScan::Ready(discovery),
            };
            let mut readiness = core_folder_readiness(scan, &mode);
            // An unusable saved installation choice is the reason, not the
            // game-support folder: name it (from the same checks discovery
            // applies) instead of the generic scan failure, and never keep a
            // green badge for a choice Play would refuse.
            let selection_issue = match &self.emulator_readiness.retroarch_profiles {
                RetroArchProfilesState::Error(message) => {
                    crate::retroarch_installation_setup::selection_issue_after_refused_discovery(
                        message,
                    )
                }
                RetroArchProfilesState::Ready(_) => {
                    crate::retroarch_installation_setup::current_selection_issue()
                }
                _ => None,
            };
            if let Some(issue) = selection_issue {
                readiness.kind = CoreFolderReadinessKind::Error;
                readiness.badge_label = "Needs attention";
                readiness.badge_tone = crate::ui::components::StatusTone::Blocked;
                readiness.headline = Some("The chosen RetroArch installation can't be used");
                readiness.sentence = issue.message();
            }
            readiness
        };
        let rejected_pick = self
            .emulator_readiness
            .retroarch_core_folder_rejected_pick
            .clone();

        enum CoreFolderAction {
            Rescan,
            ChooseFolder(PathBuf),
            ApplyPreview,
            CancelPreview,
            PreviewReset,
            Reset,
        }
        let mut pending: Option<CoreFolderAction> = None;

        // Record the card's vertical span so a one-shot focus arrival can
        // scroll exactly this card into view without wrapping (and
        // re-indenting) the card body.
        let card_top = ui.cursor().top();
        widgets::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.heading("RetroArch");
                widgets::status_badge(ui, readiness.badge_label, readiness.badge_tone);
            });
            if let Some(headline) = readiness.headline {
                ui.label(egui::RichText::new(headline).strong());
            }
            ui.label(readiness.sentence.as_str());
            if scanning {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking RetroArch support files…");
                });
            }
            ui.add_space(theme::SECTION_GAP);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        !scanning,
                        egui::Button::new(if readiness.kind == CoreFolderReadinessKind::Error {
                            "Try again"
                        } else {
                            "Check again"
                        }),
                    )
                    .clicked()
                {
                    pending = Some(CoreFolderAction::Rescan);
                }
                if ui
                    .add_enabled(
                        !scanning,
                        egui::Button::new(if readiness.kind == CoreFolderReadinessKind::Error {
                            "Choose folder"
                        } else {
                            "Choose game-support folder"
                        }),
                    )
                    .clicked()
                {
                    crate::ui::picker::request(
                        ui.ctx(),
                        egui::Id::new("core_folder_pick"),
                        crate::ui::picker::PickRequest::folder("Choose game-support folder"),
                    );
                }
                if let Some(folder) =
                    crate::ui::picker::take(ui.ctx(), egui::Id::new("core_folder_pick"))
                {
                    pending = Some(CoreFolderAction::ChooseFolder(folder));
                }
                if mode.is_custom()
                    && ui
                        .add_enabled(!scanning, egui::Button::new("Reset to automatic"))
                        .clicked()
                {
                    pending = Some(CoreFolderAction::PreviewReset);
                }
            });
            if rejected_pick.is_some() {
                widgets::banner(
                    ui,
                    "Folder not usable",
                    "This folder could not be used for RetroArch game support. Choose another \
                     folder or reset to automatic detection.",
                    widgets::StatusTone::Blocked,
                );
            }
            if let Some(folder) = &self.emulator_readiness.retroarch_core_folder_preview {
                ui.separator();
                ui.strong("Review RetroArch setup change");
                ui.label(format!("Selected core folder: {}", folder.display()));
                ui.label("EmuWiz will record this choice only in its own core-folder file. RetroArch settings, cores, and earlier choices are left intact. A fresh scan will check installed cores after approval; a matching game's launch readiness is checked separately.");
                if mode.is_custom() {
                    ui.colored_label(ui.visuals().warn_fg_color, "An EmuWiz core-folder choice already exists. Reset it explicitly before choosing a replacement.");
                } else {
                    ui.horizontal(|ui| {
                        if ui.button("Apply this setup change").clicked() {
                            pending = Some(CoreFolderAction::ApplyPreview);
                        }
                        if ui.button("Cancel").clicked() {
                            pending = Some(CoreFolderAction::CancelPreview);
                        }
                    });
                }
            }
            if self.emulator_readiness.retroarch_core_folder_reset_preview {
                ui.separator();
                ui.strong("Review reset to automatic detection");
                ui.label("EmuWiz will append an automatic-detection choice to its own core-folder file and scan RetroArch's configured core folder again. Previous choices, RetroArch settings and cores will be preserved.");
                ui.horizontal(|ui| {
                    if ui.button("Confirm reset").clicked() {
                        pending = Some(CoreFolderAction::Reset);
                    }
                    if ui.button("Cancel reset").clicked() {
                        pending = Some(CoreFolderAction::CancelPreview);
                    }
                });
            }
            if let Some(error) = &self.emulator_readiness.retroarch_core_folder_save_error {
                widgets::banner(
                    ui,
                    "Setup could not be confirmed",
                    error,
                    widgets::StatusTone::Blocked,
                );
            }
            // After the card's own recovery actions and their results, so
            // the installation choice and its explanation never push "Try
            // again", "Choose folder" or a refused folder out of sight.
            ui.add_space(theme::SECTION_GAP);
            self.emulator_readiness
                .retroarch_installation_picker
                .show(ui, context);
            ui.add_space(theme::SECTION_GAP);
            egui::CollapsingHeader::new("Technical details")
                .id_salt("retroarch-core-folder-technical")
                .default_open(false)
                .show(ui, |ui| {
                    show_retroarch_core_folder_technical(
                        ui,
                        &self.emulator_readiness.retroarch_profiles,
                        &mode,
                        rejected_pick.as_deref(),
                    );
                });
        });

        // First frame after a repair-action arrival: bring the card into
        // view, aligned near the top. `focus_retroarch` came from a
        // one-shot `take()`, so this fires once and never fights a manual
        // scroll afterward. Technical details is untouched - it stays
        // collapsed.
        if focus_retroarch {
            let card_rect = egui::Rect::from_min_max(
                egui::pos2(ui.min_rect().left(), card_top),
                egui::pos2(ui.min_rect().right(), ui.cursor().top()),
            );
            ui.scroll_to_rect(card_rect, Some(egui::Align::TOP));
        }

        match pending {
            Some(CoreFolderAction::Rescan) => {
                self.emulator_readiness.retroarch_core_folder_rejected_pick = None;
                self.emulator_readiness.retroarch_core_folder_preview = None;
                if !scanning {
                    self.start_retroarch_profile_scan(context.clone());
                }
            }
            Some(CoreFolderAction::ChooseFolder(folder)) => {
                self.apply_picked_retroarch_core_folder(folder, context.clone());
            }
            Some(CoreFolderAction::ApplyPreview) => {
                if let Some(folder) = self.emulator_readiness.retroarch_core_folder_preview.take() {
                    match self.set_retroarch_core_directory_override(folder.clone()) {
                        Ok(()) => {
                            self.emulator_readiness.retroarch_core_folder_save_error = None;
                            self.start_retroarch_profile_scan(context.clone());
                        }
                        Err(error) => {
                            self.emulator_readiness.retroarch_core_folder_preview = Some(folder);
                            self.emulator_readiness.retroarch_core_folder_save_error = Some(error);
                        }
                    }
                }
            }
            Some(CoreFolderAction::CancelPreview) => {
                self.emulator_readiness.retroarch_core_folder_preview = None;
                self.emulator_readiness.retroarch_core_folder_reset_preview = false;
            }
            Some(CoreFolderAction::PreviewReset) => {
                self.emulator_readiness.retroarch_core_folder_preview = None;
                self.emulator_readiness.retroarch_core_folder_reset_preview = true;
            }
            Some(CoreFolderAction::Reset) => {
                self.emulator_readiness.retroarch_core_folder_rejected_pick = None;
                self.emulator_readiness.retroarch_core_folder_preview = None;
                self.emulator_readiness.retroarch_core_folder_reset_preview = false;
                match self.clear_retroarch_core_directory_override() {
                    Ok(()) => {
                        self.emulator_readiness.retroarch_core_folder_save_error = None;
                        self.start_retroarch_profile_scan(context.clone())
                    }
                    Err(error) => {
                        self.emulator_readiness.retroarch_core_folder_save_error = Some(error)
                    }
                }
            }
            None => {}
        }
    }

    /// Gathers exactly what [`launch_readiness_page::show_launch_readiness_panel`]
    /// needs from state this app already has - never adds any new
    /// app-level state. RetroArch discovery is optional here: a standalone
    /// adapter can make a complete plan while the independent RetroArch lane
    /// is still pending.
    ///
    /// The `GameIdentityReport` comes from the selected evidence worker and
    /// is only trusted when its exact path matches the focused archive. This
    /// keeps launch planning on the core identity bridge while making it
    /// available without opening Cheats & Mods first.
    #[cfg(test)]
    pub(crate) fn build_launch_readiness_input(
        &self,
        live: Option<&LoadedData>,
    ) -> launch_readiness_page::LaunchReadinessInput {
        self.build_launch_readiness_input_for(live, super::firmware_answers::FirmwareUse::Fresh)
    }

    /// The same input, for the drawn readiness card and nothing else: its
    /// PCSX2 and Flycast BIOS answers may be ones already held while they are
    /// verified again off the interface thread (see `firmware_answers`).
    /// Play itself is not decided here: Classic's Play uses this input too
    /// (app_pages.rs), and the launch verifies the firmware again.
    pub(crate) fn build_shown_launch_readiness_input(
        &self,
        live: Option<&LoadedData>,
    ) -> launch_readiness_page::LaunchReadinessInput {
        self.build_launch_readiness_input_for(live, super::firmware_answers::FirmwareUse::Shown)
    }

    /// The input Play decides on, and whether the BIOS answers it depends on
    /// may decide a launch yet. They are verified since `asked` (when Play was
    /// pressed), off the interface thread; a game whose routes use none of
    /// them never waits.
    pub(crate) fn build_play_readiness_input(
        &self,
        live: Option<&LoadedData>,
        asked: std::time::Instant,
    ) -> (
        launch_readiness_page::LaunchReadinessInput,
        super::firmware_answers::LaunchAnswer,
    ) {
        use super::firmware_answers::{FirmwareUse, LaunchAnswer};
        let pcsx2 = &self.emulator_readiness.pcsx2_bios_cache;
        let flycast = &self.emulator_readiness.flycast_bios_cache;
        pcsx2.begin_launch();
        flycast.begin_launch();
        let input = self.build_launch_readiness_input_for(live, FirmwareUse::Launch { asked });
        let mut answer = LaunchAnswer::Current;
        if let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = &input {
            for (adapter, cache) in [
                ("pcsx2", pcsx2.launch_answer()),
                ("flycast", flycast.launch_answer()),
            ] {
                if cache != LaunchAnswer::Current
                    && launch_readiness_page::play_may_use(plan, adapter)
                {
                    answer = cache;
                }
            }
        }
        (input, answer)
    }

    /// The system a current verified match gives `path`. `Checking` while
    /// that is still being found out: never the same as "not verified".
    pub(crate) fn verified_system_now(&self, path: &Path) -> Checked<Option<&'static str>> {
        let Some((path, system)) = self
            .catalogued_verified_system
            .as_ref()
            .filter(|(hinted, _)| hinted == path)
        else {
            return Checked::Known(None);
        };
        if self.catalogued_proof_pending {
            return crate::storage_gate::not_yet(crate::storage_gate::MATCH, path);
        }
        crate::storage_gate::settled(crate::storage_gate::MATCH, path);
        // Compares the file's stamp: looked at here only on this computer's
        // own disks, otherwise off this thread.
        let system = system.clone();
        crate::storage_gate::looked_checked(
            "verified-system",
            path,
            crate::storage_gate::also(&system),
            move |path| system.current_for(path),
        )
        .map(|found| Checked::Known(found.and_then(|found| *found)))
    }

    fn build_launch_readiness_input_for(
        &self,
        live: Option<&LoadedData>,
        firmware_use: super::firmware_answers::FirmwareUse,
    ) -> launch_readiness_page::LaunchReadinessInput {
        // Every page that offers Play builds its input here, on the
        // interface thread. The game's storage is asked first (off this
        // thread, once, the answer held by the shared storage watch): until
        // it has answered that it is delivering the file, nothing of the
        // game is read and no plan, so no Play, exists.
        if let Some(focused) = self.archive_context.focused.as_deref()
            && crate::storage_gate::source(focused) != crate::storage_gate::Source::Open
        {
            return launch_readiness_page::LaunchReadinessInput::EvidenceNotLoaded;
        }
        let freshness_for =
            |path: &Path, live: Option<&LoadedData>| self.evidence_freshness_for(path, live);
        let member_path = |record: &ArchiveRecord| self.resolved_archive_member_path(record);
        let is_scummvm_folder = |path: &Path| self.persisted_scummvm_folder(path).is_some();
        let loose_ref = |path: &Path| self.catalogued_loose_content_ref(path);
        let is_arcade_set_directory = |path: &Path| self.is_catalogued_arcade_set_directory(path);
        let platform_hint = |path: &Path| {
            self.catalogued_platform_hint
                .as_ref()
                .filter(|(hinted, _)| hinted == path)
                .map(|(_, platform)| platform.clone())
        };
        let platform_source = |path: &Path| {
            self.catalogued_platform_source
                .as_ref()
                .filter(|(hinted, _)| hinted == path)
                .map(|(_, source)| source.clone())
        };
        let verified_system = |path: &Path| self.verified_system_now(path);
        let verified_then_changed = |path: &Path| {
            let Some((path, system)) = self
                .catalogued_verified_system
                .as_ref()
                .filter(|(hinted, _)| hinted == path)
            else {
                return Checked::Known(None);
            };
            // Compares the file's stamp, as in `verified_system_now`.
            let system = system.clone();
            crate::storage_gate::looked_checked(
                "verified-then-changed",
                path,
                crate::storage_gate::also(&system),
                move |path| system.changed_since_verified(path),
            )
            .map(|found| Checked::Known(found.and_then(|found| *found)))
        };
        let system_unknown = |path: &Path| {
            self.catalogued_row_health
                .as_ref()
                .is_some_and(|(row, _)| row == path)
                && self
                    .catalogued_platform_hint
                    .as_ref()
                    .is_none_or(|(hinted, _)| hinted != path)
        };
        // Applies only while the file is unchanged: its stamp is looked at
        // here only on this computer's own disks, otherwise off this thread.
        let remembered_system = |path: &Path| {
            *crate::storage_gate::looked("remembered-launch-system", path, 0, |path| {
                archivefs_core::launch::remembered_launch_system::remembered_launch_system(path)
            })?
        };
        let system_trial = |path: &Path| {
            self.launch_system_trial
                .as_ref()
                .filter(|(tried, _)| tried == path)
                .map(|(_, system)| *system)
        };
        super::readiness_input::ReadinessSources {
            readiness: &self.emulator_readiness,
            evidence: &self.selected_evidence_ui.selected_evidence,
            focused: self.archive_context.focused.as_deref(),
            cheat_workflow: &self.cheat_workflow,
            database_snapshot: self.database_state.snapshot(),
            database_generation: self.database_generation.0,
            freshness_for: &freshness_for,
            member_path: &member_path,
            is_scummvm_folder: &is_scummvm_folder,
            loose_ref: &loose_ref,
            is_arcade_set_directory: &is_arcade_set_directory,
            platform_hint: &platform_hint,
            platform_source: &platform_source,
            verified_system: &verified_system,
            verified_then_changed: &verified_then_changed,
            system_trial: &system_trial,
            remembered_system: &remembered_system,
            system_unknown: &system_unknown,
            firmware_use,
        }
        .build(live)
    }

    /// Starts the one-time ScummVM readiness probe - see
    /// [`identity_sources_page::ScummVmReadinessState`]'s own doc comment.
    /// The same "NotScanned, run once, never repeat automatically"
    /// convention as `start_dolphin_local_profile_scan`. Read-only: a
    /// filesystem stat plus (only if that succeeds) one bounded `--version`
    /// subprocess call, both already implemented in
    /// `archivefs_core::scummvm_detection`.
    pub(crate) fn start_scummvm_readiness_check(&mut self, context: egui::Context) {
        let (sender, receiver) = mpsc::channel();
        self.selected_evidence_ui.scummvm_readiness =
            identity_sources_page::ScummVmReadinessState::Checking { receiver };
        thread::spawn(move || {
            let readiness = identity_sources_page::gather_scummvm_readiness();
            let _ = sender.send(readiness);
            context.request_repaint();
        });
    }

    pub(crate) fn poll_scummvm_readiness(&mut self) {
        if let identity_sources_page::ScummVmReadinessState::Checking { receiver } =
            &self.selected_evidence_ui.scummvm_readiness
            && let Ok(readiness) = receiver.try_recv()
        {
            self.selected_evidence_ui.scummvm_readiness =
                identity_sources_page::ScummVmReadinessState::Ready(readiness);
        }
    }

    /// GUI ScummVM Detection: starts a read-only detector check against
    /// every already-configured ScummVM folder in the loaded library. Never
    /// writes a file, renames anything, computes a hash, reads a DAT, or
    /// makes a network call - it only invokes
    /// `archivefs_core::scummvm_detection::detect_scummvm_directory_with_executable`,
    /// unchanged, once per folder.
    pub(crate) fn start_scummvm_check(&mut self, context: egui::Context, executable: PathBuf) {
        let Some(data) = (match &self.state {
            LoadState::Ready(data) => Some(data.as_ref()),
            _ => None,
        }) else {
            return;
        };
        let candidates = identity_sources_page::scummvm_candidates_from_rows(&data.rows);
        self.selected_evidence_ui.scummvm_check_generation += 1;
        let generation = self.selected_evidence_ui.scummvm_check_generation;
        let (sender, receiver) = mpsc::channel();
        self.selected_evidence_ui.scummvm_check =
            identity_sources_page::ScummVmCheckState::Checking {
                generation,
                receiver,
                checked: 0,
                total: candidates.len(),
                current: None,
            };
        thread::spawn(move || {
            let summary = identity_sources_page::check_scummvm_candidates(
                &executable,
                &candidates,
                |checked, total, current| {
                    let _ = sender.send((
                        generation,
                        identity_sources_page::ScummVmCheckMessage::Progress {
                            checked,
                            total,
                            current: current.to_string(),
                        },
                    ));
                },
            );
            let _ = sender.send((
                generation,
                identity_sources_page::ScummVmCheckMessage::Done(summary),
            ));
            context.request_repaint();
        });
    }

    /// Applies the pure [`identity_sources_page::ScummVmAction`] the panel
    /// returned this frame - the only thing it can ever ask for, and
    /// read-only.
    pub(crate) fn handle_scummvm_action(
        &mut self,
        context: &egui::Context,
        action: Option<identity_sources_page::ScummVmAction>,
    ) {
        if let Some(identity_sources_page::ScummVmAction::Check { executable }) = action {
            self.start_scummvm_check(context.clone(), executable);
        }
    }

    /// Drains progress/completion messages from an in-flight ScummVM check,
    /// discarding anything whose generation is no longer current - the same
    /// stale-result guard `poll_identity_sources` uses.
    pub(crate) fn poll_scummvm_check(&mut self) {
        if let identity_sources_page::ScummVmCheckState::Checking {
            generation,
            receiver,
            checked,
            total,
            current,
        } = &mut self.selected_evidence_ui.scummvm_check
        {
            let generation = *generation;
            while let Ok((message_generation, message)) = receiver.try_recv() {
                if message_generation != generation {
                    continue;
                }
                match message {
                    identity_sources_page::ScummVmCheckMessage::Progress {
                        checked: new_checked,
                        total: new_total,
                        current: new_current,
                    } => {
                        *checked = new_checked;
                        *total = new_total;
                        *current = Some(new_current);
                    }
                    identity_sources_page::ScummVmCheckMessage::Done(summary) => {
                        self.selected_evidence_ui.scummvm_check =
                            identity_sources_page::ScummVmCheckState::Ready {
                                generation,
                                summary,
                            };
                        return;
                    }
                }
            }
        }
    }

    pub(crate) fn start_pcsx2_profile_scan(&mut self, context: egui::Context) {
        let (sender, receiver) = mpsc::channel();
        self.history.record(HistoryEntry::new(
            ActivityAction::Pcsx2ProfileScan,
            None,
            ActivityOutcome::Started,
            "PCSX2 profile discovery started.",
        ));
        self.emulator_readiness.pcsx2_profiles = Pcsx2ProfilesState::Scanning { receiver };
        thread::spawn(move || {
            let result = Pcsx2ProfileDiscoveryRoots::from_environment()
                .and_then(|roots| discover_pcsx2_profiles(&roots))
                .map_err(|error| error.to_string());
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    pub(crate) fn poll_pcsx2_profiles(&mut self) {
        if let Pcsx2ProfilesState::Scanning { receiver } = &self.emulator_readiness.pcsx2_profiles {
            match receiver.try_recv() {
                Ok(Ok(discovery)) => {
                    let eligible = eligible_pcsx2_profile_ids(&discovery);
                    self.history.record(HistoryEntry::new(
                        ActivityAction::Pcsx2ProfileScan,
                        None,
                        ActivityOutcome::Completed,
                        format!(
                            "PCSX2 profile discovery found {} profiles ({} eligible).",
                            discovery.profiles.len(),
                            eligible.len()
                        ),
                    ));
                    if let Some(workflow) = self.cheat_workflow.as_mut()
                        && workflow.adapter == CheatEmulatorAdapter::Pcsx2
                        && workflow
                            .selected_pcsx2_profile_id
                            .as_ref()
                            .is_none_or(|selected| !eligible.contains(&selected.as_str()))
                    {
                        workflow.selected_pcsx2_profile_id =
                            (eligible.len() == 1).then(|| eligible[0].to_string());
                        workflow.pcsx2_inventory_profile_id = None;
                        workflow.pcsx2_inventory = CheatStepResource::NotLoaded;
                    }
                    self.emulator_readiness.pcsx2_profiles = Pcsx2ProfilesState::Ready(discovery);
                }
                Ok(Err(message)) => {
                    self.history.record(HistoryEntry::new(
                        ActivityAction::Pcsx2ProfileScan,
                        None,
                        ActivityOutcome::Failed,
                        format!("PCSX2 profile discovery failed: {message}"),
                    ));
                    self.emulator_readiness.pcsx2_profiles = Pcsx2ProfilesState::Error(message);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.emulator_readiness.pcsx2_profiles = Pcsx2ProfilesState::Error(
                        "PCSX2 profile discovery stopped unexpectedly.".to_string(),
                    );
                }
            }
        }
    }

    pub(crate) fn start_dolphin_profile_scan(&mut self, context: egui::Context) {
        let (sender, receiver) = mpsc::channel();
        self.history.record(HistoryEntry::new(
            ActivityAction::DolphinProfileScan,
            None,
            ActivityOutcome::Started,
            "Dolphin profile discovery started.",
        ));
        self.emulator_readiness.dolphin_profiles = DolphinProfilesState::Scanning { receiver };
        let explicit_root = self
            .cheat_workflow
            .as_ref()
            .map(|workflow| workflow.dolphin_explicit_root.trim().to_string())
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        // Cheats go only into the Dolphin Play starts: its folder (an
        // AppImage's `User/` folder too) is added, every other folder is
        // marked as not Play's copy. Asked here (tests set it per thread).
        let find_play_copy = crate::cheats_mods::dolphin::dolphin_cheat_play_copy_finder();
        thread::spawn(move || {
            let play = find_play_copy.map(|find| find());
            let result = DolphinProfileDiscoveryRoots::from_environment().map(|mut roots| {
                if let Some(explicit_root) = explicit_root {
                    roots.explicit_configuration_roots.push(explicit_root);
                }
                roots.play_copy = play
                    .as_ref()
                    .and_then(crate::cheats_mods::dolphin::play_copy_folders);
                roots
            });
            let result = result
                .and_then(|roots| discover_dolphin_profiles(&roots))
                .map(|mut discovery| {
                    if let Some(play) = &play {
                        crate::cheats_mods::dolphin::keep_only_play_copy(&mut discovery, play);
                    }
                    discovery
                })
                .map_err(|error| error.to_string());
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    pub(crate) fn poll_dolphin_profiles(&mut self) {
        if let DolphinProfilesState::Scanning { receiver } =
            &self.emulator_readiness.dolphin_profiles
        {
            match receiver.try_recv() {
                Ok(Ok(discovery)) => {
                    let eligible = eligible_dolphin_profile_ids(&discovery);
                    self.history.record(HistoryEntry::new(
                        ActivityAction::DolphinProfileScan,
                        None,
                        ActivityOutcome::Completed,
                        format!(
                            "Dolphin profile discovery found {} profiles ({} eligible).",
                            discovery.profiles.len(),
                            eligible.len()
                        ),
                    ));
                    if let Some(workflow) = self.cheat_workflow.as_mut()
                        && workflow.adapter == CheatEmulatorAdapter::Dolphin
                    {
                        let session_explicit = workflow.dolphin_profile_choice.clone();
                        let selection =
                            select_dolphin_profile(&discovery, session_explicit.as_deref());
                        // Rule: never silently switch the profile bound to
                        // an install already reviewed/applied this session.
                        let install_in_progress =
                            !matches!(workflow.transaction, CheatTransactionState::Idle);
                        if let EmulatorProfileSelection::Auto { profile_id, .. } = &selection
                            && !install_in_progress
                            && workflow.selected_dolphin_profile_id.as_deref()
                                != Some(profile_id.as_str())
                        {
                            workflow.selected_dolphin_profile_id = Some(profile_id.clone());
                            workflow.dolphin_inventory_profile_id = None;
                            workflow.dolphin_inventory = CheatStepResource::NotLoaded;
                            workflow.dolphin_activation = CheatActivationReadiness::Unknown;
                            workflow.dolphin_activation_receiver = None;
                        } else if !matches!(selection, EmulatorProfileSelection::Auto { .. })
                            && !install_in_progress
                            && workflow
                                .selected_dolphin_profile_id
                                .as_ref()
                                .is_none_or(|selected| !eligible.contains(&selected.as_str()))
                        {
                            workflow.selected_dolphin_profile_id = None;
                            workflow.dolphin_inventory_profile_id = None;
                            workflow.dolphin_inventory = CheatStepResource::NotLoaded;
                            workflow.dolphin_activation = CheatActivationReadiness::Unknown;
                            workflow.dolphin_activation_receiver = None;
                        }
                        workflow.dolphin_profile_selection = Some(selection);
                    }
                    self.emulator_readiness.dolphin_profiles =
                        DolphinProfilesState::Ready(discovery);
                    if let (Some(workflow), DolphinProfilesState::Ready(discovery)) = (
                        self.cheat_workflow.as_mut(),
                        &self.emulator_readiness.dolphin_profiles,
                    ) && workflow.adapter == CheatEmulatorAdapter::Dolphin
                        && matches!(workflow.transaction, CheatTransactionState::Idle)
                    {
                        reconcile_dolphin_provider_selection(workflow, discovery);
                    }
                }
                Ok(Err(message)) => {
                    self.history.record(HistoryEntry::new(
                        ActivityAction::DolphinProfileScan,
                        None,
                        ActivityOutcome::Failed,
                        format!("Dolphin profile discovery failed: {message}"),
                    ));
                    self.emulator_readiness.dolphin_profiles = DolphinProfilesState::Error(message);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.emulator_readiness.dolphin_profiles = DolphinProfilesState::Error(
                        "Dolphin profile discovery stopped unexpectedly.".to_string(),
                    );
                }
            }
        }
    }

    /// Starts the modern-model Dolphin profile discovery Launch Readiness
    /// needs to build a native launch binding - see
    /// [`DolphinLocalProfilesState`]'s own doc comment. Read-only: probes
    /// only known XDG/Flatpak paths and any explicit roots already
    /// remembered, never writes anything.
    pub(crate) fn start_dolphin_local_profile_scan(&mut self, context: egui::Context) {
        let (sender, receiver) = mpsc::channel();
        self.emulator_readiness.dolphin_local_profiles =
            DolphinLocalProfilesState::Scanning { receiver };
        thread::spawn(move || {
            let result =
                archivefs_core::patch_manager::DolphinLocalDiscoveryRoots::from_environment()
                    .map_err(|error| error.to_string())
                    .map(|mut roots| {
                        // GUI tests never read the saved choices.
                        roots.follow_choice = !cfg!(test);
                        let discovery =
                            archivefs_core::patch_manager::discover_dolphin_local_profiles(&roots);
                        DolphinLocalProfilesReady { discovery, roots }
                    });
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    pub(crate) fn poll_dolphin_local_profiles(&mut self) {
        if let DolphinLocalProfilesState::Scanning { receiver } =
            &self.emulator_readiness.dolphin_local_profiles
        {
            match receiver.try_recv() {
                Ok(Ok(ready)) => {
                    self.emulator_readiness.dolphin_local_profiles =
                        DolphinLocalProfilesState::Ready(ready);
                }
                Ok(Err(message)) => {
                    self.history.record(HistoryEntry::new(
                        ActivityAction::DolphinProfileScan,
                        None,
                        ActivityOutcome::Failed,
                        format!("Dolphin launch-profile discovery failed: {message}"),
                    ));
                    self.emulator_readiness.dolphin_local_profiles =
                        DolphinLocalProfilesState::Error(message);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    let message = "Dolphin profile discovery stopped unexpectedly.".to_string();
                    self.history.record(HistoryEntry::new(
                        ActivityAction::DolphinProfileScan,
                        None,
                        ActivityOutcome::Failed,
                        format!("Dolphin launch-profile discovery failed: {message}"),
                    ));
                    self.emulator_readiness.dolphin_local_profiles =
                        DolphinLocalProfilesState::Error(message);
                }
            }
        }
    }

    /// Starts the PCSX2 profile discovery Launch Readiness needs to build a
    /// native launch binding - see [`Pcsx2LaunchProfilesState`]'s own doc
    /// comment. Read-only, same shape as
    /// [`Self::start_dolphin_local_profile_scan`].
    pub(crate) fn start_pcsx2_launch_profile_scan(&mut self, context: egui::Context) {
        let (sender, receiver) = mpsc::channel();
        self.emulator_readiness.pcsx2_launch_profiles =
            Pcsx2LaunchProfilesState::Scanning { receiver };
        thread::spawn(move || {
            // Play's PCSX2 roots, shared with every page that asks which
            // PCSX2 Play uses: an already-validated EmuWiz-managed AppImage
            // (bounded, read-only, re-read here) is a caller-confirmed
            // explicit executable.
            let result =
                super::play_copy::pcsx2_play_roots(&super::play_copy::managed_appimages("PCSX2"))
                    .and_then(|roots| {
                        discover_pcsx2_profiles(&roots)
                            .map_err(|error| error.to_string())
                            .map(|discovery| Pcsx2LaunchProfilesReady { discovery, roots })
                    });
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    pub(crate) fn poll_pcsx2_launch_profiles(&mut self) {
        if let Pcsx2LaunchProfilesState::Scanning { receiver } =
            &self.emulator_readiness.pcsx2_launch_profiles
        {
            match receiver.try_recv() {
                Ok(Ok(ready)) => {
                    self.emulator_readiness.pcsx2_launch_profiles =
                        Pcsx2LaunchProfilesState::Ready(ready);
                }
                Ok(Err(message)) => {
                    self.emulator_readiness.pcsx2_launch_profiles =
                        Pcsx2LaunchProfilesState::Error(message);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.emulator_readiness.pcsx2_launch_profiles = Pcsx2LaunchProfilesState::Error(
                        "PCSX2 launch-profile discovery stopped unexpectedly.".to_string(),
                    );
                }
            }
        }
    }

    /// Forgets the DuckStation resolver answer and bumps the generation so a
    /// result still in flight for the earlier request is discarded.
    pub(crate) fn invalidate_duckstation_resolution(&mut self) {
        self.emulator_readiness.duckstation_resolution_generation += 1;
        self.emulator_readiness.duckstation_resolution = DuckStationResolutionState::NotScanned;
    }

    /// Starts the read-only DuckStation resolution off the GUI thread.
    pub(crate) fn start_duckstation_resolution(&mut self, context: Option<egui::Context>) {
        let managed = managed_appimage_explicit_executables(
            &discover_managed_appimage_installations(),
            "DuckStation",
        );
        let inputs = DuckStationResolutionInputs::from_environment(
            &self.emulator_readiness.emulator_setup_overrides,
            &managed,
        );
        self.start_duckstation_resolution_with(inputs, context);
    }

    pub(crate) fn start_duckstation_resolution_with(
        &mut self,
        inputs: Result<DuckStationResolutionInputs, String>,
        context: Option<egui::Context>,
    ) {
        self.emulator_readiness.duckstation_resolution_generation += 1;
        let generation = self.emulator_readiness.duckstation_resolution_generation;
        self.emulator_readiness.duckstation_resolution = match inputs {
            Ok(inputs) => DuckStationResolutionState::Scanning {
                receiver: spawn_duckstation_resolution(generation, inputs, context),
            },
            Err(message) => DuckStationResolutionState::Error(message),
        };
    }

    /// Accepts a finished resolution only if it answers the current request.
    pub(crate) fn accept_duckstation_resolution(
        &mut self,
        generation: u64,
        view: DuckStationResolutionView,
    ) -> bool {
        if generation != self.emulator_readiness.duckstation_resolution_generation {
            return false;
        }
        self.emulator_readiness.duckstation_resolution = DuckStationResolutionState::Ready {
            generation,
            view: Box::new(view),
        };
        true
    }

    pub(crate) fn poll_duckstation_resolution(&mut self) {
        let DuckStationResolutionState::Scanning { receiver } =
            &self.emulator_readiness.duckstation_resolution
        else {
            return;
        };
        match receiver.try_recv() {
            Ok((generation, view)) => {
                self.accept_duckstation_resolution(generation, view);
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.emulator_readiness.duckstation_resolution = DuckStationResolutionState::Error(
                    "DuckStation profile resolution stopped unexpectedly.".to_string(),
                );
            }
        }
    }

    fn show_duckstation_profile_resolution(&mut self, ui: &mut egui::Ui, context: &egui::Context) {
        if matches!(
            self.emulator_readiness.duckstation_resolution,
            DuckStationResolutionState::NotScanned
        ) {
            self.start_duckstation_resolution(Some(context.clone()));
        }
        ui.add_space(theme::SECTION_GAP);
        let mut recheck = false;
        widgets::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong("DuckStation: copies EmuWiz looked at");
                recheck = ui.button("Re-check").clicked();
            });
            ui.label(
                egui::RichText::new(
                    "What EmuWiz found for DuckStation. Use the card above to change which copy starts.",
                )
                .small()
                .color(theme::muted(ui)),
            );
            match &self.emulator_readiness.duckstation_resolution {
                DuckStationResolutionState::NotScanned
                | DuckStationResolutionState::Scanning { .. } => {
                    ui.label("Checking DuckStation installations…");
                }
                DuckStationResolutionState::Error(message) => {
                    ui.colored_label(ui.visuals().error_fg_color, message);
                }
                DuckStationResolutionState::Ready { view, .. } => {
                    show_profile_resolution(ui, &present_resolution(view));
                }
            }
        });
        if recheck {
            self.invalidate_duckstation_resolution();
        }
    }

    /// Forgets the PPSSPP resolver answer and bumps the generation so a result
    /// still in flight for the earlier request is discarded.
    pub(crate) fn invalidate_ppsspp_resolution(&mut self) {
        self.emulator_readiness.ppsspp_resolution_generation += 1;
        self.emulator_readiness.ppsspp_resolution = PpssppResolutionState::NotScanned;
    }

    /// Starts the read-only PPSSPP resolution off the GUI thread.
    pub(crate) fn start_ppsspp_resolution(&mut self, context: Option<egui::Context>) {
        let inputs = PpssppResolutionInputs::from_environment(
            &self.emulator_readiness.emulator_setup_overrides,
        );
        self.start_ppsspp_resolution_with(inputs, context);
    }

    pub(crate) fn start_ppsspp_resolution_with(
        &mut self,
        inputs: Result<PpssppResolutionInputs, String>,
        context: Option<egui::Context>,
    ) {
        self.emulator_readiness.ppsspp_resolution_generation += 1;
        let generation = self.emulator_readiness.ppsspp_resolution_generation;
        self.emulator_readiness.ppsspp_resolution = match inputs {
            Ok(inputs) => PpssppResolutionState::Scanning {
                receiver: spawn_ppsspp_resolution(generation, inputs, context),
            },
            Err(message) => PpssppResolutionState::Error(message),
        };
    }

    /// Accepts a finished resolution only if it answers the current request.
    pub(crate) fn accept_ppsspp_resolution(
        &mut self,
        generation: u64,
        view: ResolutionView,
    ) -> bool {
        if generation != self.emulator_readiness.ppsspp_resolution_generation {
            return false;
        }
        self.emulator_readiness.ppsspp_resolution = PpssppResolutionState::Ready {
            generation,
            view: Box::new(view),
        };
        true
    }

    pub(crate) fn poll_ppsspp_resolution(&mut self) {
        let PpssppResolutionState::Scanning { receiver } =
            &self.emulator_readiness.ppsspp_resolution
        else {
            return;
        };
        match receiver.try_recv() {
            Ok((generation, view)) => {
                self.accept_ppsspp_resolution(generation, view);
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.emulator_readiness.ppsspp_resolution = PpssppResolutionState::Error(
                    "PPSSPP profile resolution stopped unexpectedly.".to_string(),
                );
            }
        }
    }

    fn show_ppsspp_profile_resolution(&mut self, ui: &mut egui::Ui, context: &egui::Context) {
        if matches!(
            self.emulator_readiness.ppsspp_resolution,
            PpssppResolutionState::NotScanned
        ) {
            self.start_ppsspp_resolution(Some(context.clone()));
        }
        ui.add_space(theme::SECTION_GAP);
        let mut recheck = false;
        widgets::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong("PPSSPP: copies EmuWiz looked at");
                recheck = ui.button("Re-check PPSSPP").clicked();
            });
            ui.label(
                egui::RichText::new(
                    "What EmuWiz found for PPSSPP. Use the card above to change which copy starts.",
                )
                .small()
                .color(theme::muted(ui)),
            );
            match &self.emulator_readiness.ppsspp_resolution {
                PpssppResolutionState::NotScanned | PpssppResolutionState::Scanning { .. } => {
                    ui.label("Checking PPSSPP installations…");
                }
                PpssppResolutionState::Error(message) => {
                    ui.colored_label(ui.visuals().error_fg_color, message);
                }
                PpssppResolutionState::Ready { view, .. } => {
                    show_profile_resolution(
                        ui,
                        &present_resolution_for(view, ResolverSubject::Ppsspp),
                    );
                }
            }
        });
        if recheck {
            self.invalidate_ppsspp_resolution();
        }
    }

    /// Starts read-only Flycast profile discovery for Launch Readiness. No
    /// configuration or emulator state is written by this scan.
    pub(crate) fn start_flycast_profile_scan(&mut self, context: egui::Context) {
        let (sender, receiver) = mpsc::channel();
        self.emulator_readiness.flycast_profiles = FlycastProfilesState::Scanning { receiver };
        thread::spawn(move || {
            let result = FlycastProfileDiscoveryRoots::from_environment()
                .map_err(|error| error.to_string())
                .map(|roots| {
                    let discovery =
                        archivefs_core::patch_manager::discover_flycast_profiles(&roots);
                    FlycastProfilesReady { discovery }
                });
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    pub(crate) fn poll_flycast_profiles(&mut self) {
        if let FlycastProfilesState::Scanning { receiver } =
            &self.emulator_readiness.flycast_profiles
        {
            match receiver.try_recv() {
                Ok(Ok(ready)) => {
                    self.emulator_readiness.flycast_profiles = FlycastProfilesState::Ready(ready)
                }
                Ok(Err(message)) => {
                    self.emulator_readiness.flycast_profiles = FlycastProfilesState::Error(message);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.emulator_readiness.flycast_profiles = FlycastProfilesState::Error(
                        "Flycast profile discovery stopped unexpectedly.".to_string(),
                    );
                }
            }
        }
    }

    /// Starts the shared background load of PS1/PS2 firmware evidence from the
    /// user's registered DAT sources - see
    /// [`load_pcsx2_firmware_evidence_from_registry`]. Read-only: parses
    /// DAT files already on disk, never downloads or writes anything.
    pub(crate) fn start_pcsx2_firmware_evidence_load(&mut self, context: egui::Context) {
        let (sender, receiver) = mpsc::channel();
        self.emulator_readiness.pcsx2_firmware_evidence =
            Pcsx2FirmwareEvidenceState::Loading { receiver };
        thread::spawn(move || {
            let result = load_pcsx2_firmware_evidence_from_registry();
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    pub(crate) fn poll_pcsx2_firmware_evidence(&mut self) {
        if let Pcsx2FirmwareEvidenceState::Loading { receiver } =
            &self.emulator_readiness.pcsx2_firmware_evidence
        {
            match receiver.try_recv() {
                Ok(Ok(evidence)) => {
                    self.emulator_readiness.pcsx2_firmware_evidence =
                        Pcsx2FirmwareEvidenceState::Ready(evidence);
                }
                Ok(Err(message)) => {
                    self.emulator_readiness.pcsx2_firmware_evidence =
                        Pcsx2FirmwareEvidenceState::Error(message);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.emulator_readiness.pcsx2_firmware_evidence =
                        Pcsx2FirmwareEvidenceState::Error(
                            "PS2 firmware evidence load stopped unexpectedly.".to_string(),
                        );
                }
            }
        }
    }

    /// Starts a background RetroArch profile discovery scan - blocking
    /// filesystem probing, so it never runs on the UI thread, exactly
    /// like every other workflow. The result replaces the previous
    /// discovery wholesale.
    pub(crate) fn start_retroarch_profile_scan(&mut self, context: egui::Context) {
        let (sender, receiver) = mpsc::channel();
        self.history.record(HistoryEntry::new(
            ActivityAction::RetroArchProfileScan,
            None,
            ActivityOutcome::Started,
            "RetroArch profile discovery started.",
        ));
        self.emulator_readiness.retroarch_profiles = RetroArchProfilesState::Scanning { receiver };
        crate::retroarch_installation_setup::forget_selection_issue();
        self.emulator_readiness.retroarch_installation_fingerprint =
            Some(crate::retroarch_installation_setup::InstallationFingerprint::at_scan_start());
        let core_directory_override = self
            .emulator_readiness
            .retroarch_core_directory_override
            .clone();
        thread::spawn(move || {
            let filesystem = HostReadOnlyFilesystem;
            let environment = DiscoveryEnvironment::from_process_environment();
            let result = discover_retroarch_cheat_setup_profiles_with_core_directory_override(
                &filesystem,
                &environment,
                None,
                core_directory_override.as_deref(),
            )
            .map_err(|error| error.to_string());
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    /// Create an explicit EmuWiz override for the RetroArch core directory
    /// and keep the in-memory copy in sync after the write succeeds. This does not itself trigger a
    /// rescan (matching the `save_gui_mode` convention); callers that need
    /// fresh core state run `start_retroarch_profile_scan` next - the
    /// Emulator Setup repair flow does exactly that.
    pub(crate) fn set_retroarch_core_directory_override(
        &mut self,
        path: PathBuf,
    ) -> Result<(), String> {
        save_retroarch_core_directory_override(Some(&path))?;
        self.emulator_readiness.retroarch_core_directory_override = Some(path);
        Ok(())
    }

    /// Drop any persisted RetroArch core-directory override, returning
    /// discovery to fully automatic `retroarch.cfg` resolution. Does not
    /// rescan on its own; the "Reset to automatic" control rescans after.
    pub(crate) fn clear_retroarch_core_directory_override(&mut self) -> Result<(), String> {
        let path = retroarch_core_directory_override_path()
            .ok_or("Could not resolve the EmuWiz configuration directory")?;
        let expected = self
            .emulator_readiness
            .retroarch_core_directory_override
            .as_ref()
            .ok_or("No saved EmuWiz core-folder choice is active")?;
        reset_retroarch_core_directory_override_at(&path, expected)?;
        self.emulator_readiness.retroarch_core_directory_override = None;
        Ok(())
    }

    /// Emulator Setup "Choose core folder" outcome. A picked directory is
    /// validated (exists + is a directory) before it is offered for review.
    /// Approval in the card persists it and starts the normal scan lane.
    pub(crate) fn apply_picked_retroarch_core_folder(
        &mut self,
        folder: PathBuf,
        _context: egui::Context,
    ) {
        match retroarch_core_setup::classify_picked_core_folder(&folder) {
            retroarch_core_setup::PickedCoreFolder::Directory => {
                self.emulator_readiness.retroarch_core_folder_rejected_pick = None;
                self.emulator_readiness.retroarch_core_folder_save_error = None;
                self.emulator_readiness.retroarch_core_folder_preview = Some(folder);
            }
            retroarch_core_setup::PickedCoreFolder::Unusable => {
                self.emulator_readiness.retroarch_core_folder_rejected_pick = Some(folder);
                self.emulator_readiness.retroarch_core_folder_preview = None;
            }
        }
    }

    pub(crate) fn poll_retroarch_profiles(&mut self, context: &egui::Context) {
        if self
            .emulator_readiness
            .retroarch_installation_picker
            .poll(context)
        {
            // Drop the previous result/receiver before any page builds Play,
            // cheat, save or bezel scope. An older scan cannot restore it.
            self.start_retroarch_profile_scan(context.clone());
            return;
        }
        if let RetroArchProfilesState::Scanning { receiver } =
            &self.emulator_readiness.retroarch_profiles
        {
            match receiver.try_recv() {
                Ok(Ok(discovery)) => {
                    let eligible = discovery
                        .profiles
                        .iter()
                        .filter(|profile| profile.eligible)
                        .count();
                    self.history.record(HistoryEntry::new(
                        ActivityAction::RetroArchProfileScan,
                        None,
                        ActivityOutcome::Completed,
                        format!(
                            "RetroArch profile discovery found {} profiles ({} eligible).",
                            discovery.profiles.len(),
                            eligible
                        ),
                    ));
                    let automatic_profile = {
                        let eligible = eligible_profile_ids(&discovery);
                        (eligible.len() == 1).then(|| eligible[0].to_string())
                    };
                    self.emulator_readiness.retroarch_installation_fingerprint = self
                        .emulator_readiness
                        .retroarch_installation_fingerprint
                        .take()
                        .map(|fingerprint| fingerprint.with_programs(&discovery.environment));
                    self.emulator_readiness.retroarch_profiles =
                        RetroArchProfilesState::Ready(discovery);
                    if let Some(workflow) = self.cheat_workflow.as_mut()
                        && workflow.selected_profile_id.is_none()
                    {
                        workflow.selected_profile_id = automatic_profile;
                        workflow.existing_library_profile_id = None;
                        workflow.existing_library = CheatStepResource::NotLoaded;
                    }
                }
                Ok(Err(message)) => {
                    self.history.record(HistoryEntry::new(
                        ActivityAction::RetroArchProfileScan,
                        None,
                        ActivityOutcome::Failed,
                        format!("RetroArch profile discovery failed: {message}"),
                    ));
                    self.emulator_readiness.retroarch_profiles =
                        RetroArchProfilesState::Error(message);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.emulator_readiness.retroarch_profiles = RetroArchProfilesState::Error(
                        "RetroArch profile discovery stopped unexpectedly.".to_string(),
                    );
                }
            }
        }
    }

    /// Rescans RetroArch when the saved installation choice or a program the
    /// last scan found has changed since, so a cached Ready (or a cached
    /// refusal) can't outlive the installation it described. Checked at most
    /// every two seconds while a page that shows RetroArch readiness is drawn;
    /// a scan already running is left alone. It never decides readiness
    /// itself.
    pub(crate) fn revalidate_retroarch_installation(&mut self, context: &egui::Context) {
        const INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
        if !matches!(
            self.emulator_readiness.retroarch_profiles,
            RetroArchProfilesState::Ready(_) | RetroArchProfilesState::Error(_)
        ) {
            return;
        }
        context.request_repaint_after(INTERVAL);
        let now = std::time::Instant::now();
        if self
            .emulator_readiness
            .retroarch_revalidated_at
            .is_some_and(|at| now.duration_since(at) < INTERVAL)
        {
            return;
        }
        self.emulator_readiness.retroarch_revalidated_at = Some(now);
        crate::retroarch_installation_setup::forget_selection_issue();
        if self
            .emulator_readiness
            .retroarch_installation_fingerprint
            .as_ref()
            .is_some_and(crate::retroarch_installation_setup::InstallationFingerprint::changed)
        {
            self.start_retroarch_profile_scan(context.clone());
        }
    }

    /// Looks up the remembered profile id for an adapter key (`"dolphin"`
    /// or `"xenia"`), if any.
    pub(crate) fn remembered_profile_id(&self, adapter: &str) -> Option<String> {
        remembered_profile_for(
            &self.emulator_readiness.remembered_emulator_profiles,
            adapter,
        )
        .filter(|profile| adapter != "dolphin" || !is_dolphin_standard_fallback_root(&profile.root))
        .map(|profile| profile.profile_id.clone())
    }

    /// Looks up the remembered profile's root directory for an adapter
    /// key - used to seed the explicit-root text field so a remembered
    /// portable/explicit profile is rediscovered without the user typing
    /// it again every session.
    pub(crate) fn remembered_profile_root(&self, adapter: &str) -> Option<PathBuf> {
        remembered_profile_for(
            &self.emulator_readiness.remembered_emulator_profiles,
            adapter,
        )
        .filter(|profile| adapter != "dolphin" || !is_dolphin_standard_fallback_root(&profile.root))
        .map(|profile| profile.root.clone())
    }

    /// Persists `profile_id`/`root` as the remembered profile for
    /// `adapter`, updating the in-memory cache immediately so the rest of
    /// the session sees it without a reload. The write is a small local
    /// file (atomic rename) - failures are non-fatal and only recorded in
    /// the Activity Log, never surfaced as a blocking error, since the
    /// session-level selection already succeeded regardless of whether it
    /// could be remembered for next time.
    pub(crate) fn persist_remembered_profile(
        &mut self,
        adapter: &str,
        profile_id: &str,
        root: &Path,
    ) {
        let already_current = remembered_profile_for(
            &self.emulator_readiness.remembered_emulator_profiles,
            adapter,
        )
        .is_some_and(|profile| profile.profile_id == profile_id && profile.root == root);
        if already_current {
            return;
        }
        // The real on-disk write is skipped under `cargo test`: it would
        // otherwise write to the developer's actual
        // `~/.config/archivefs/emulator_profiles.toml` every time a test
        // drives profile discovery to a resolved selection, exactly the
        // kind of real-filesystem side effect the rest of this test suite
        // never has (config-mutating core functions are only ever called
        // from the real app entry point, never from GUI unit tests). The
        // in-memory cache is still updated unconditionally, so selection
        // and chooser behavior remain fully testable.
        #[cfg(not(test))]
        let write_result = archivefs_core::patch_manager::remember_emulator_profile_default(
            adapter, profile_id, root,
        );
        #[cfg(test)]
        let write_result: Result<(), ArchiveFsError> = Ok(());
        match write_result {
            Ok(()) => {
                self.emulator_readiness
                    .remembered_emulator_profiles
                    .retain(|profile| profile.adapter != adapter);
                self.emulator_readiness.remembered_emulator_profiles.push(
                    RememberedEmulatorProfile {
                        adapter: adapter.to_string(),
                        profile_id: profile_id.to_string(),
                        root: root.to_path_buf(),
                    },
                );
            }
            Err(error) => {
                let action = if adapter == "xenia" {
                    ActivityAction::XeniaProfileScan
                } else {
                    ActivityAction::DolphinProfileScan
                };
                self.history.record(HistoryEntry::new(
                    action,
                    None,
                    ActivityOutcome::Failed,
                    format!("Could not remember the chosen {adapter} profile: {error}"),
                ));
            }
        }
    }
}

/// The bridge from the persisted DAT source registry
/// (`archivefs_core::dat::sources::DatSourceRegistry` - the same one
/// [`gather_selected_evidence_with_registry`] reads) into
/// [`archivefs_core::dat::firmware_evidence::FirmwareIdentityRecord`]
/// values PCSX2 Launch Readiness needs to genuinely verify a BIOS - see
/// `launch_readiness_page`'s Launch PCSX2 doc comment.
///
/// Never downloads anything and never invents a record: every registered,
/// enabled source's file(s) are parsed with the exact same
/// [`archivefs_core::dat::parsers::parse_dat_file`] the DAT Sources page
/// itself uses, then handed to
/// [`archivefs_core::dat::firmware_evidence::ps2_bios_evidence_from_dat`],
/// which only ever yields records for a DAT it can itself prove is the
/// Redump PS2 BIOS dataset (ecosystem plus dataset-identifying header text) -
/// an unrelated ROM-set DAT, or one that fails to parse, silently
/// contributes nothing rather than erroring the whole scan. A source's own
/// `platform` label is never trusted as extraction authority here, for the
/// same "never treat an arbitrary DAT as authoritative" reason
/// `ps2_bios_evidence_from_dat` itself documents - every enabled source is
/// tried, and only what genuinely re-parses as the right dataset survives.
///
/// Runs entirely off the UI thread (see
/// [`App::start_pcsx2_firmware_evidence_load`]) - registered DAT files can
/// be large, so this is never called from `build_launch_readiness_input`,
/// which runs every frame the Selected page is shown.
pub(crate) fn pcsx2_firmware_evidence_from_registry(
    registry: &archivefs_core::dat::sources::DatSourceRegistry,
) -> Vec<archivefs_core::dat::firmware_evidence::FirmwareIdentityRecord> {
    use archivefs_core::dat::firmware_evidence::{FirmwareSystem, redump_bios_evidence_from_dat};
    use archivefs_core::dat::limits::DatLimits;
    use archivefs_core::dat::parsers::parse_dat_file;
    use archivefs_core::dat::sources::{DatSourceKind, discover_dat_files};

    let mut evidence = Vec::new();
    for entry in registry.sorted_enabled() {
        let files: Vec<PathBuf> = match entry.kind {
            DatSourceKind::File => vec![entry.path.clone()],
            DatSourceKind::Folder => discover_dat_files(&entry.path)
                .map(|scan| scan.files)
                .unwrap_or_default(),
        };
        for file in files {
            if let Ok(outcome) = parse_dat_file(&file, DatLimits::default()) {
                // Keep one asynchronous registry cache. The shared matcher
                // checks each record's system, so PS1 never verifies PS2.
                for system in [FirmwareSystem::PlayStation, FirmwareSystem::PlayStation2] {
                    if let Ok(records) = redump_bios_evidence_from_dat(&outcome.dat, system) {
                        evidence.extend(records);
                    }
                }
            }
        }
    }
    evidence
}

/// [`pcsx2_firmware_evidence_from_registry`] with the registry loaded fresh
/// from `default_dat_sources_config_path()` - the same on-disk file the DAT
/// Sources page reads and writes, never a second persistent registry. An
/// absent config file (nothing registered yet) or an unresolvable path
/// (e.g. `HOME` unset) both honestly resolve to zero evidence records,
/// mirroring `gather_selected_evidence_with_registry`'s own fallback -
/// never an error banner for the ordinary "nothing configured yet" case.
/// Only a genuine read/parse failure of the registry file itself is
/// reported as `Err`.
pub(crate) fn load_pcsx2_firmware_evidence_from_registry()
-> Result<Vec<archivefs_core::dat::firmware_evidence::FirmwareIdentityRecord>, String> {
    let Ok(config_path) = archivefs_core::dat::sources::default_dat_sources_config_path() else {
        return Ok(Vec::new());
    };
    let config = archivefs_core::dat::sources::load_dat_sources_config_from(&config_path)
        .map_err(|error| error.to_string())?;
    let (registry, _warnings) =
        archivefs_core::dat::sources::DatSourceRegistry::from_config(&config);
    let mut evidence = pcsx2_firmware_evidence_from_registry(&registry);
    evidence.extend(managed_redump_bios_evidence_default());
    Ok(evidence)
}

/// Firmware records from the installed EmuWiz-managed Redump BIOS DATs
/// (DAT Sources > Redump BIOS). Without these, a user who installed the
/// managed PS1 BIOS DAT but registered no separate BIOS DAT file could never
/// get a verified PS1/PS2 BIOS, so standalone DuckStation was never offered.
/// Only the current installed snapshot is read; nothing is downloaded or
/// written, and an absent or unreadable managed configuration adds nothing.
fn managed_redump_bios_evidence_default()
-> Vec<archivefs_core::dat::firmware_evidence::FirmwareIdentityRecord> {
    use archivefs_core::dat::managed_sources::{
        load_managed_dat_sources_default, resolve_redump_bios_sources_default,
    };
    let Ok(sources) = load_managed_dat_sources_default() else {
        return Vec::new();
    };
    let Ok(resolved) = resolve_redump_bios_sources_default(&sources) else {
        return Vec::new();
    };
    managed_redump_bios_evidence(&resolved)
}

pub(crate) fn managed_redump_bios_evidence(
    resolved: &[archivefs_core::dat::managed_sources::ResolvedRedumpBiosSource],
) -> Vec<archivefs_core::dat::firmware_evidence::FirmwareIdentityRecord> {
    use archivefs_core::dat::firmware_evidence::redump_bios_evidence_from_dat;
    use archivefs_core::dat::limits::DatLimits;
    use archivefs_core::dat::parsers::parse_dat_file;

    let mut evidence = Vec::new();
    for source in resolved {
        let Some(current) = &source.current else {
            continue;
        };
        let Ok(outcome) = parse_dat_file(current.path(), DatLimits::default()) else {
            continue;
        };
        // The dataset header must name this source's own system; the parser
        // refuses anything else, so a mislabelled file contributes nothing.
        if let Ok(records) =
            redump_bios_evidence_from_dat(&outcome.dat, source.config.system.firmware_system())
        {
            evidence.extend(records);
        }
    }
    evidence
}

/// The caller-confirmed local executable paths to add to a standalone
/// adapter's `explicit_executables` for `emulator` (a
/// [`LinuxEmulatorInstallationEvidence::emulator`] display name, e.g.
/// `"PPSSPP"` / `"PCSX2"`), taken **only** from an `install.json`-backed
/// EmuWiz-managed AppImage already present in `installations` - see
/// [`managed_appimage_executable_for`] for the exact trust rule (managed
/// form only; never a plain `~/Applications` AppImage, a Flatpak,
/// `$APPIMAGE`, `PATH`, config-only evidence, a lossy path, or an ambiguous
/// multi-match).
///
/// Returns an empty vec whenever no such validated install exists, so
/// feeding it into `ProfileDiscoveryRoots` is a no-op on any machine that
/// does not have one - launch readiness there is byte-for-byte unchanged.
/// The id the shared installation choice is saved under for an emulator
/// whose program setting Browse and Clear change (the saved file keys it in
/// lower case, as its adapter id). xemu too: Play follows its saved choice,
/// so Browse must choose the program it names there as well.
fn program_choice_id(
    emulator: crate::emulator_setup_overrides::OverridableEmulator,
) -> Option<&'static str> {
    emulator
        .supports_executable_override()
        .then_some(emulator.adapter_id())
}

pub(crate) fn managed_appimage_explicit_executables(
    installations: &[LinuxEmulatorInstallationEvidence],
    emulator: &str,
) -> Vec<PathBuf> {
    managed_appimage_executable_for(installations, emulator)
        .into_iter()
        .collect()
}

/// Creates EmuWiz's sidecar without replacing a pre-existing entry. After an
/// explicit reset, appends a new choice to the same managed file. Old choices
/// remain intact; a symlink or changed entry is refused.
pub(crate) fn save_retroarch_core_directory_override_at(
    path: &Path,
    value: Option<&Path>,
) -> Result<(), String> {
    let parent = path.parent().ok_or("No EmuWiz configuration directory")?;
    match value {
        Some(dir) => {
            if !dir.is_absolute() || !std::fs::metadata(dir).is_ok_and(|meta| meta.is_dir()) {
                return Err(
                    "The chosen core folder is no longer available. Choose it again.".into(),
                );
            }
            let choice = dir.to_str().ok_or(
                "The core folder path cannot be saved as UTF-8. Choose a folder with a UTF-8 path.",
            )?;
            if choice.contains('\n') || choice.contains('\r') || choice == "@emuwiz-automatic" {
                return Err(
                    "The core folder path cannot be stored safely in the EmuWiz choice file."
                        .into(),
                );
            }
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            if !std::fs::symlink_metadata(parent)
                .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
            {
                return Err(
                    "The EmuWiz configuration directory is not a regular directory.".into(),
                );
            }
            if std::fs::symlink_metadata(path).is_ok() {
                append_retroarch_core_choice_at(path, b"@emuwiz-automatic", choice)?;
            } else {
                use std::io::Write;
                let mut file =
                    tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
                file.write_all(choice.as_bytes())
                    .and_then(|_| file.as_file().sync_all())
                    .map_err(|e| format!("Could not save the core-folder choice: {e}"))?;
                file.persist_noclobber(path).map_err(|e| {
                    format!(
                        "The EmuWiz core-folder choice already exists or cannot be created: {}",
                        e.error
                    )
                })?;
                std::fs::File::open(parent)
                    .and_then(|directory| directory.sync_all())
                    .map_err(|e| {
                        format!("The new core-folder choice could not be confirmed on disk: {e}")
                    })?;
            }
        }
        None => return Err("Reset requires the currently loaded core-folder choice.".into()),
    }
    Ok(())
}

/// Append to an already opened regular file, so a concurrent path swap can
/// never redirect a reset into an unrelated file or unlink one. The expected
/// last record binds the action to the choice the user reviewed.
fn append_retroarch_core_choice_at(path: &Path, expected: &[u8], next: &str) -> Result<(), String> {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    struct ChoiceLock(std::os::fd::RawFd);
    impl Drop for ChoiceLock {
        fn drop(&mut self) {
            // SAFETY: the descriptor stays open until after this guard drops.
            unsafe { libc::flock(self.0, libc::LOCK_UN) };
        }
    }
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("The saved core-folder choice cannot be opened safely: {e}"))?;
    // SAFETY: file.as_raw_fd() is a live descriptor. LOCK_NB keeps the UI
    // responsive when another EmuWiz process is updating this sidecar.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!(
            "The EmuWiz core-folder choice is busy; try again: {}",
            std::io::Error::last_os_error()
        ));
    }
    let _lock = ChoiceLock(file.as_raw_fd());
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.len() > 64 * 1024 {
        return Err("The saved core-folder choice is not a small regular file.".into());
    }
    let mut contents = Vec::new();
    (&file)
        .take(64 * 1024 + 1)
        .read_to_end(&mut contents)
        .map_err(|e| e.to_string())?;
    if contents.len() > 64 * 1024 {
        return Err("The saved core-folder choice is not a small regular file.".into());
    }
    let contents = String::from_utf8(contents)
        .map_err(|_| "The saved core-folder choice is not UTF-8; it was left untouched.")?;
    if crate::retroarch_core_setup::active_retroarch_core_choice(&contents).as_bytes() != expected {
        return Err(
            "The saved core-folder choice changed after preview. Check again before changing it."
                .into(),
        );
    }
    let current = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if current.dev() != metadata.dev() || current.ino() != metadata.ino() {
        return Err(
            "The saved core-folder choice changed after preview. Check again before changing it."
                .into(),
        );
    }
    let checksum = crate::retroarch_core_setup::retroarch_choice_checksum(next);
    let record = format!("\n@emuwiz-core-choice-v1:{checksum}:{next}\n");
    file.write_all(record.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())?;
    let current = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if current.dev() != metadata.dev() || current.ino() != metadata.ino() {
        return Err(
            "The saved core-folder choice changed during the operation. Check again.".into(),
        );
    }
    Ok(())
}

pub(crate) fn reset_retroarch_core_directory_override_at(
    path: &Path,
    expected: &Path,
) -> Result<(), String> {
    append_retroarch_core_choice_at(
        path,
        expected.as_os_str().as_encoded_bytes(),
        "@emuwiz-automatic",
    )
}

pub(crate) fn save_retroarch_core_directory_override(value: Option<&Path>) -> Result<(), String> {
    let path = retroarch_core_directory_override_path()
        .ok_or("Could not resolve the EmuWiz configuration directory")?;
    save_retroarch_core_directory_override_at(&path, value)
}

/// The selected-evidence worker's diagnostic for a CUE disc whose files could
/// not be resolved, without the folder path (the file name is what matters).
pub(super) fn disc_files_diagnostic(
    report: &archivefs_core::game_identity::GameIdentityReport,
    focused: Option<&Path>,
) -> Option<String> {
    const PREFIX: &str = "CUE data track could not be resolved: ";
    let diagnostic = report
        .evidence
        .iter()
        .find_map(|evidence| evidence.diagnostic.strip_prefix(PREFIX))?;
    let folder = focused
        .and_then(Path::parent)
        .map(|parent| format!("{}/", parent.display()));
    let text = match folder {
        Some(folder) => diagnostic.replace(&folder, ""),
        None => diagnostic.to_string(),
    };
    Some(format!("This disc cannot be launched: {text}"))
}

#[cfg(test)]
#[path = "controller_arcade_gate_tests.rs"]
mod arcade_gate_tests;

#[cfg(test)]
mod managed_redump_bios_evidence_tests {
    use archivefs_core::dat::firmware_evidence::FirmwareSystem;
    use archivefs_core::dat::managed_sources::{ManagedDatSources, resolve_redump_bios_sources};
    use archivefs_core::dat::updates::{
        ManagedDatSnapshot, ManagedDatSourceDescriptor, ManagedDatState, ManagedDatUpdatePolicy,
        RedumpBiosSystem, save_managed_dat_state,
    };

    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn an_installed_managed_ps1_bios_dat_becomes_launch_firmware_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("managed-dats");
        let descriptor = ManagedDatSourceDescriptor::redump_bios(RedumpBiosSystem::PlayStation)
            .unwrap()
            .with_update_policy(ManagedDatUpdatePolicy::Manual);
        let state =
            ManagedDatState::new(&descriptor, ManagedDatSnapshot::new(SHA).unwrap()).unwrap();
        let object = root
            .join(state.source_id.storage_relative_path())
            .join("objects")
            .join(SHA);
        std::fs::create_dir_all(object.parent().unwrap()).unwrap();
        std::fs::write(
            &object,
            r#"<?xml version="1.0"?><datafile><header><name>Sony - PlayStation - BIOS Images</name><description>Sony - PlayStation - BIOS Images</description><author>redump</author></header><machine name="ps-41a"><description>SCPH-7001</description><rom name="ps-41a.bin" size="524288" crc="0badc0de" md5="00112233445566778899aabbccddeeff" sha1="0011223344556677889900112233445566778899"/></machine></datafile>"#,
        )
        .unwrap();
        save_managed_dat_state(&root, &state).unwrap();
        let mut sources = ManagedDatSources::new();
        sources
            .add_redump_bios(
                RedumpBiosSystem::PlayStation,
                ManagedDatUpdatePolicy::Manual,
            )
            .unwrap();
        let resolved = resolve_redump_bios_sources(&sources, &root).unwrap();

        let evidence = super::managed_redump_bios_evidence(&resolved);

        assert_eq!(evidence.len(), 1);
        assert_eq!(evidence[0].system, FirmwareSystem::PlayStation);
        assert_eq!(evidence[0].name, "ps-41a");
    }

    #[test]
    fn a_configured_but_not_installed_managed_bios_dat_adds_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let mut sources = ManagedDatSources::new();
        sources
            .add_redump_bios(
                RedumpBiosSystem::PlayStation,
                ManagedDatUpdatePolicy::Manual,
            )
            .unwrap();
        let resolved = resolve_redump_bios_sources(&sources, temp.path()).unwrap();
        assert!(super::managed_redump_bios_evidence(&resolved).is_empty());
    }
}

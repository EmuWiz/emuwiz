//! Feature-owned, read-only firmware guidance. Selection remains Launch's.
use super::*;
use archivefs_core::dat::firmware_evidence::FirmwareIdentityRecord;
use archivefs_core::identity_source::hashing::FileFingerprint;
use archivefs_core::{
    game_firmware_adapters::AdapterFirmwareContext,
    game_firmware_readiness::*,
    launch::{LaunchCandidate, LaunchTarget},
    patch_manager::*,
};
use std::time::{Duration, Instant};
#[path = "game_firmware_inspection.rs"]
mod inspection;
#[derive(Clone, Debug)]
pub(super) enum Source {
    Pcsx2(Pcsx2Profile, Vec<FirmwareIdentityRecord>),
    DuckStation(
        DuckStationProfile,
        Vec<FirmwareIdentityRecord>,
        Option<String>,
    ),
    Flycast(FlycastProfile),
    RetroArch(
        archivefs_core::emulator_environment::retroarch::CoreInfoFinding,
        Option<PathBuf>,
    ),
    Unavailable(String),
}
#[derive(Clone, Debug)]
pub(super) struct Request {
    context: AdapterFirmwareContext,
    candidate: LaunchCandidate,
    game_path: PathBuf,
    game_fingerprint: Option<FileFingerprint>,
    source: Source,
}
struct Observed {
    readiness: GameFirmwareReadiness,
    checked_at: Instant,
    /// Whether the copy Play starts is the saved choice, from the same
    /// worker as the check (never per frame).
    shown: Option<crate::gui_v2::game_detail_facts::ShownCopy>,
}
struct Job {
    key: String,
    receiver: Receiver<std::result::Result<Observed, String>>,
}
#[derive(Default)]
pub(super) struct State {
    key: String,
    job: Option<Job>,
    result: Option<GameFirmwareReadiness>,
    completed: Option<Instant>,
    error: Option<String>,
    /// The drawing pass in which this panel was last drawn. A gap of more
    /// than one pass means it was off screen (another page): coming back
    /// refreshes the answer, keeping the old one meanwhile. Passes, not clock
    /// time: EmuWiz only redraws when something happens, so a pause is not
    /// a gap.
    last_pass: Option<u64>,
    pub(super) shown: Option<crate::gui_v2::game_detail_facts::ShownCopy>,
    /// The game `shown` was drawn for.
    shown_game: Option<i64>,
}
impl State {
    fn select(&mut self, key: String) {
        if self.key != key {
            self.key = key;
            self.result = None;
            self.completed = None;
            self.error = None;
            self.shown = None;
        }
    }
    fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let result=match job.receiver.try_recv(){Ok(r)=>r,Err(TryRecvError::Empty)=>return,Err(TryRecvError::Disconnected)=>Err("Firmware inspection stopped without a result. No readiness conclusion is available; recheck.".into())};
        let same = job.key == self.key;
        self.job = None;
        if !same {
            return;
        }
        match result {
            Ok(r) => {
                self.completed = Some(r.checked_at);
                self.shown = r.shown;
                self.result = Some(r.readiness);
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }
    /// Starts a check. `keep` leaves the shown answer on screen until the
    /// new one arrives (a refresh); otherwise the old answer is dropped.
    fn start(&mut self, ctx: egui::Context, request: Request, keep: bool) {
        if self.job.is_some() {
            return;
        }
        if !keep {
            self.result = None;
            self.completed = None;
        }
        self.error = None;
        let (tx, rx) = mpsc::channel();
        self.job = Some(Job {
            key: self.key.clone(),
            receiver: rx,
        });
        crate::gui_v2::backend::spawn_worker(move || {
            let candidate = request.candidate.clone();
            let result = inspection::inspect(request).map(|readiness| Observed {
                readiness,
                checked_at: Instant::now(),
                shown: shown_copy(&candidate),
            });
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }
    /// The answer exactly as the worker found it. Its age is shown beside it,
    /// never by rewriting it: the sentence above and the Details must agree.
    fn displayed_state(&self) -> Option<GameFirmwareState> {
        self.result.as_ref().map(|r| r.state.clone())
    }
    fn show(
        &mut self,
        ui: &mut egui::Ui,
        request: Option<Request>,
        reason: &str,
        inventory: Option<&archivefs_core::bios_projection::BiosMasterInventory>,
    ) {
        let key = request
            .as_ref()
            .map(|r| format!("{r:?}"))
            .unwrap_or_else(|| reason.to_string());
        self.select(key);
        self.poll();
        let unavailable = match request.as_ref().map(|r| &r.source) {
            Some(Source::Unavailable(reason)) => Some(reason.clone()),
            _ => None,
        };
        // Start the check by itself, on the worker: when the game is first
        // shown and again whenever its emulator profile or files change
        // (`select` drops the old answer when the request changes).
        if let Some(request) = &request
            && unavailable.is_none()
            && self.result.is_none()
            && self.job.is_none()
            && self.error.is_none()
        {
            self.start(ui.ctx().clone(), request.clone(), false);
        }
        // Back on the page after another page (a BIOS may have been added meanwhile):
        // refresh the answer in the background and keep the old one shown.
        let pass = ui.ctx().cumulative_pass_nr();
        let returned = self
            .last_pass
            .is_some_and(|last| pass.saturating_sub(last) > 1);
        self.last_pass = Some(pass);
        if let Some(request) = &request
            && returned
            && unavailable.is_none()
            && self.result.is_some()
            && self.job.is_none()
        {
            self.start(ui.ctx().clone(), request.clone(), true);
        }
        // No panel while the first answer is on its way, nor for a game
        // that needs no BIOS (or whose emulator looks after its own).
        if self.job.is_some() && self.result.is_none() && self.error.is_none() {
            return;
        }
        if self.result.as_ref().is_some_and(|r| {
            matches!(
                r.state,
                GameFirmwareState::NotRequired | GameFirmwareState::EmulatorManaged
            )
        }) {
            return;
        }
        ui.label(egui::RichText::new("BIOS / firmware").strong());
        let Some(request) = request else {
            ui.label("EmuWiz can't tell which emulator will start this game yet. Choose one under Can I play it?");
            ui.collapsing("Details", |ui| {
                ui.label(format!("Unknown: {reason}"));
            });
            return;
        };
        // The last answer stays on screen; its age is a detail.
        ui.label(
            if let Some(sentence) = self.result.as_ref().and_then(emulator_chooses_sentence) {
                sentence.to_owned()
            } else {
                summary_sentence(
                    self.result
                        .as_ref()
                        .map(|r| (r.requirement.label.as_str(), r.state.clone())),
                    self.error.is_some(),
                    unavailable.is_some(),
                )
            },
        );
        let label = if self.result.is_some() {
            "Check again"
        } else {
            "Check the BIOS"
        };
        if unavailable.is_none()
            && ui
                .add_enabled(self.job.is_none(), egui::Button::new(label))
                .clicked()
        {
            self.start(ui.ctx().clone(), request.clone(), self.result.is_some());
        }
        let expired = self
            .completed
            .is_none_or(|at| at.elapsed() > Duration::from_secs(30));
        ui.collapsing("Details", |ui| {
            ui.small("Read-only: this never downloads anything, changes settings or starts the emulator. It does not prove the game will run.");
            ui.small(inventory_note(inventory));
            ui.label(format!("Checked for: {}", target_words(&request.candidate.target)));
            if let Some(reason) = &unavailable {
                ui.label(format!("Unknown: {reason}"));
                return;
            }
            if let Some(e) = &self.error {
                ui.label(format!("Unknown: {e}"));
            }
            if let Some(r) = &self.result {
                ui.label(format!("Required firmware: {}", r.requirement.label));
                ui.strong(format!(
                    "Firmware: {}",
                    state_words(self.displayed_state().unwrap_or(GameFirmwareState::Unknown))
                ));
                if let Some(at) = self.completed {
                    ui.small(format!("Checked {} seconds ago.", at.elapsed().as_secs()));
                }
                if expired {
                    ui.small("This is an older snapshot. Press Check again to refresh it.");
                }
                ui.small("Observed snapshot only; Launch performs its own checks.");
                if !expired {
                    ui.label(freshness_words(r.freshness.state));
                }
                for item in r.evidence.iter().take(12) {
                    if let Some(path) = &item.path {
                        ui.label(path.display().to_string());
                    }
                    ui.label(item.provenance.chars().take(1800).collect::<String>());
                    if item.region.is_some() || item.version.is_some() {
                        ui.label(format!("Observed ROM region: {}; version: {} (not a game requirement)", item.region.as_deref().unwrap_or("unknown"), item.version.as_deref().unwrap_or("unknown")));
                    }
                    if let Some(sha) = &item.sha256 {
                        ui.small(format!("Observed SHA-256: {sha}"));
                    }
                }
            }
        });
    }
}
/// When the emulator is set to a BIOS file that is not there and will pick one
/// itself, the headline says exactly that, in the Play card's own words, never
/// "found, but not verified".
fn emulator_chooses_sentence(r: &GameFirmwareReadiness) -> Option<&'static str> {
    (r.state != GameFirmwareState::Ready
        && r.evidence.iter().any(|e| {
            e.provenance
                .contains(archivefs_core::patch_manager::PCSX2_CHOOSES_WORDS)
        }))
    .then_some(
        "PCSX2 will choose a BIOS itself, so EmuWiz can't say which one it uses. See Details.",
    )
}
/// One plain sentence for what the check shows: what's the matter, and (the
/// button beside it) what to press.
fn summary_sentence(
    result: Option<(&str, GameFirmwareState)>,
    failed: bool,
    unavailable: bool,
) -> String {
    if unavailable {
        return "EmuWiz can't check the BIOS for this game here.".into();
    }
    let Some((what, state)) = result else {
        return if failed {
            "The BIOS check didn't finish. Press Check the BIOS to try again.".into()
        } else {
            "EmuWiz hasn't checked this game's BIOS yet. Press Check the BIOS.".into()
        };
    };
    match state {
        GameFirmwareState::Ready => format!("The {what} is found and verified."),
        GameFirmwareState::NotRequired => "This game needs no BIOS.".into(),
        GameFirmwareState::EmulatorManaged => "The emulator looks after its own BIOS.".into(),
        GameFirmwareState::Missing => format!(
            "EmuWiz can't find the {what}. Add it in the emulator's setup, then check again."
        ),
        GameFirmwareState::Stale | GameFirmwareState::Unknown => {
            "EmuWiz can't tell yet whether the BIOS is there. Press Check again.".into()
        }
        other => format!("The {what} is {}. See Details.", state_words(other)),
    }
}
impl NativeWorkflows {
    pub(super) fn show_game_firmware_guidance(
        &mut self,
        ui: &mut egui::Ui,
        game_id: i64,
        path: &Path,
        input: &launch_readiness_page::LaunchReadinessInput,
    ) {
        self.firmware_guidance.shown_game = Some(game_id);
        self.show_game_firmware_guidance_inner(ui, game_id, path, input);
    }
    /// Whether the copy Play starts for `game_id` is the player's saved
    /// choice, from the BIOS panel's worker (the Emulator row's words).
    pub(in crate::gui_v2) fn shown_copy_for(
        &self,
        game_id: i64,
    ) -> Option<crate::gui_v2::game_detail_facts::ShownCopy> {
        self.firmware_guidance
            .shown
            .filter(|_| self.firmware_guidance.shown_game == Some(game_id))
    }
    fn show_game_firmware_guidance_inner(
        &mut self,
        ui: &mut egui::Ui,
        game_id: i64,
        path: &Path,
        input: &launch_readiness_page::LaunchReadinessInput,
    ) {
        let launch_readiness_page::LaunchReadinessInput::Plan {
            plan,
            pcsx2,
            duckstation,
            ..
        } = input
        else {
            return;
        };
        let Some(platform) = plan.platform_id.as_deref().filter(|p| supports_platform(p)) else {
            return;
        };
        let Some(candidate) = launch_readiness_summary::selected_candidate(plan) else {
            self.firmware_guidance.show(ui,None,"No unambiguous emulator/profile is selected. Use the existing emulator selection controls; a global BIOS inventory is not selected-profile evidence.",self.app.emulator_readiness.bios_projection_page.inventory());
            return;
        };
        let context = AdapterFirmwareContext {
            game_id: Some(game_id.to_string()),
            platform: platform.into(),
            release_identity: plan.game_key.clone(),
            ..Default::default()
        };
        let game_fingerprint = match &self.app.selected_evidence_ui.selected_evidence {
            selected_evidence_page::SelectedEvidenceState::Ready { report, .. }
                if report.path == path =>
            {
                report.hashes.as_ref().map(|h| h.fingerprint.clone())
            }
            _ => None,
        };
        let source = match &candidate.target {
            LaunchTarget::Standalone {
                adapter_id,
                profile_id,
                profile_path,
            } => {
                match *adapter_id {
                    "pcsx2"=>pcsx2.as_ref().and_then(|c|unique_profile(&c.discovery.profiles,|p|&p.profile_id==profile_id && profile_path.as_ref()==Some(&p.configuration_path))).map(|p|Source::Pcsx2(p.clone(),pcsx2.as_ref().unwrap().firmware_evidence.clone())),
                    "duckstation"=>duckstation.as_ref().and_then(|c|unique_profile(&c.discovery.profiles,|p|&p.profile_id==profile_id && profile_path.as_ref()==Some(&p.configuration_path))).map(|p|Source::DuckStation(p.clone(),duckstation.as_ref().unwrap().firmware_evidence.clone(),duckstation.as_ref().unwrap().verified_ps1_serial.clone())),
                    "flycast"=>match &self.app.emulator_readiness.flycast_profiles{FlycastProfilesState::Ready(r)=>unique_profile(&r.discovery.profiles,|p|&p.profile_id==profile_id && profile_path.as_ref()==Some(&p.configuration_path)).map(|p|Source::Flycast(p.clone())),_=>None},
                    // Hatari's Play route (local media or a catalogue-verified
                    // disk) re-checks TOS itself at click time; this panel has
                    // no bound Hatari evidence. Never discover/select another
                    // profile to fill that gap or turn this guidance into a
                    // selection policy.
                    _=>None,
                }.unwrap_or_else(||Source::Unavailable(format!("No current firmware evidence is bound to this selected {adapter_id} profile. {}",required_label(platform))))
            }
            LaunchTarget::RetroArchCore { profile, core_stem, .. } => {
                match &self.app.emulator_readiness.retroarch_profiles {
                    RetroArchProfilesState::Ready(discovery) => {
                        unique_profile(&discovery.environment.profiles, |p| p.profile_kind==profile.profile_kind && p.scope==profile.scope)
                        .and_then(|p| unique_profile(&p.cores, |core| &core.core_stem==core_stem).map(|core| {
                            use archivefs_core::emulator_environment::retroarch::{PathPurpose,ResolutionState};
                            let system=unique_profile(&p.paths, |v|v.purpose==PathPurpose::System && v.resolution==ResolutionState::ConfiguredResolved)
                                .and_then(|v|v.resolved_path.as_ref()).filter(|v|!v.lossy).map(|v|PathBuf::from(&v.display));
                            Source::RetroArch(core.info.clone(),system)
                        }))
                        .unwrap_or_else(||Source::Unavailable("No unique selected core/profile metadata is available. Firmware policy is unknown.".into()))
                    },
                    _=>Source::Unavailable("Selected core/profile discovery has not completed. Firmware policy is unknown.".into())
                }
            }
        };
        self.firmware_guidance.show(
            ui,
            Some(Request {
                context,
                candidate: candidate.clone(),
                game_path: path.into(),
                game_fingerprint,
                source,
            }),
            "",
            self.app.emulator_readiness.bios_projection_page.inventory(),
        );
    }
}
/// Whether the copy Play starts for `candidate` is the player's saved choice
/// for that emulator. Blocking file work: worker only.
fn shown_copy(candidate: &LaunchCandidate) -> Option<crate::gui_v2::game_detail_facts::ShownCopy> {
    let LaunchTarget::Standalone { profile_id, .. } = &candidate.target else {
        return None;
    };
    let id = crate::emulator_setup::chosen_copy::choice_id_for("", profile_id)?;
    let saved = archivefs_core::emulator_install_choice::get(id)?;
    let play = archivefs_core::launch::play_installation::installation_for_play(candidate);
    crate::gui_v2::game_detail_facts::compare_with_saved(&saved, &play)
}
fn inventory_note(
    inventory: Option<&archivefs_core::bios_projection::BiosMasterInventory>,
) -> String {
    match inventory{Some(i)=>format!("Existing global BIOS inventory: {} files, {} warnings. Pool presence is not proof that this profile is configured to use any of them.",i.entries.len(),i.warnings.len()),None=>"Global BIOS inventory has not been inspected. This guidance uses only the selected adapter’s existing verifier evidence.".into()}
}
fn unique_profile<T>(profiles: &[T], accept: impl Fn(&T) -> bool) -> Option<&T> {
    let mut it = profiles.iter().filter(|p| accept(p));
    let one = it.next()?;
    it.next().is_none().then_some(one)
}
fn supports_platform(platform: &str) -> bool {
    matches!(
        platform,
        "PS2" | "PSX" | "Dreamcast" | "PC Engine CD" | "AtariST"
    )
}
fn required_label(platform: &str) -> &'static str {
    match platform {
        "PS2" => "PCSX2 requires a PS2 BIOS.",
        "PSX" => "DuckStation requires a PS1 BIOS for the resolved slot.",
        "Dreamcast" => "Dreamcast firmware requires both BIOS and flash.",
        "AtariST" => {
            "Hatari requires a TOS ROM. A TOS image counts as verified only when it exactly matches a registered TOSEC Atari ST firmware DAT; per-game machine/version compatibility is unknown."
        }
        "PC Engine CD" => {
            "The System Card requirement depends on the selected emulator and title. Current policy is unknown; a BIOS filename or global inventory does not prove that this profile uses suitable firmware."
        }
        _ => "Firmware requirement is unknown.",
    }
}
/// What the evidence was checked for, in plain words.
fn target_words(target: &LaunchTarget) -> String {
    match target {
        LaunchTarget::Standalone { adapter_id, .. } => (*adapter_id).to_string(),
        LaunchTarget::RetroArchCore { core_stem, .. } => {
            format!("RetroArch with the {core_stem} core")
        }
    }
}

fn state_words(state: GameFirmwareState) -> &'static str {
    match state {
        GameFirmwareState::NotRequired => "not needed for this game",
        GameFirmwareState::Ready => "found and verified",
        GameFirmwareState::PresentUnverified => "found, but not verified",
        GameFirmwareState::Missing => "missing",
        GameFirmwareState::WrongRegion => "found, but for a different region",
        GameFirmwareState::WrongVersion => "found, but a different version",
        GameFirmwareState::HashMismatch => "found, but the file does not match a known good copy",
        GameFirmwareState::MultipleValidOptions => "more than one suitable file found",
        GameFirmwareState::Unknown => "not known",
        GameFirmwareState::EmulatorManaged => "handled by the emulator itself",
        GameFirmwareState::Stale => "out of date: check again",
    }
}

fn freshness_words(state: FirmwareFreshnessState) -> &'static str {
    match state {
        FirmwareFreshnessState::Current => "This check is current.",
        FirmwareFreshnessState::Stale => "This check is out of date. Check again.",
        FirmwareFreshnessState::Unknown => "It is not known whether this check is current.",
    }
}

#[cfg(test)]
#[path = "game_firmware_guidance/tests.rs"]
mod tests;

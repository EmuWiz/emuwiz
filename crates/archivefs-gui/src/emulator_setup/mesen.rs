//! Read-only NES/FDS readiness for native Mesen 2.
//!
//! A Mesen profile is eligible only when everything the launch contract
//! needs is established: one safe executable bound to the profile Mesen
//! itself would use, a recorded explicit version check of that exact file
//! saying Mesen 2 (`archivefs_core::launch::mesen_version`; Mesen is never
//! run to learn it), a settings.json that passes the typed settings contract
//! (single instance off, no firmware-folder override), supported direct
//! media and, for FDS, a verified BIOS. Each missing piece is a visible,
//! specific blocker. Nothing here runs Mesen or writes anything.
use archivefs_core::{
    launch::{self, version_probe::VersionEvidence},
    patch_manager::{self, MesenProfileDiscoveryRoots},
};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};
/// Appended to every Mesen blocker: what did and did not happen.
pub(crate) const NOTHING_CHANGED: &str =
    "No emulator was launched. No settings or media were changed.";
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    pub path: PathBuf,
    pub identity: launch::CanonicalIdentityStatus,
    /// The library holds a current verified catalogue match for this file.
    /// Readiness only: Play reads the library again for a zipped game.
    pub verified: bool,
}

/// Whether Play would hand Mesen a zipped NES cartridge's extracted member:
/// a resolved NES identity, content on the zipped-cartridge route, and a ZIP
/// holding exactly one member NES staging accepts. Every other standalone
/// option on archived content stays RetroArch-only.
pub(crate) fn stages_zipped_nes(
    identity: &launch::CanonicalIdentityStatus,
    content: &launch::LaunchContentRef,
    focused: Option<&std::path::Path>,
) -> bool {
    matches!(identity, launch::CanonicalIdentityStatus::Resolved(resolved) if resolved.platform_id == "NES")
        && content.provenance == launch::ZIPPED_CARTRIDGE_PROVENANCE
        && content.resolved_path.as_deref() == focused
        // Asked through the shared bounded worker: never a blocking archive
        // read on the interface thread. Still checking is "not yet".
        && focused.is_some_and(|path| {
            crate::emulator_setup::media_checks::cartridge(path, "NES")
                == crate::emulator_setup::media_checks::Checked::Known(Some(true))
        })
}

/// Whether Mesen can be given `content` as Play would prepare it: a direct
/// file by its own structure, a zipped NES cartridge by the zipped route's
/// preview (Play decides again from the extracted file).
fn media_check(
    content: &std::path::Path,
    profile: &patch_manager::MesenProfile,
    verified: bool,
) -> Result<(), String> {
    if archivefs_core::zip_cartridge_stage::zip_cartridge_member_fits(content, "NES") == Some(true)
    {
        return launch::mesen_nes_zip::zipped_mesen_nes_preview(content, profile, verified);
    }
    launch::mesen_nes::validate_mesen_nes_media(content)
        .map_err(|detail| format!("Media is unsupported: {detail}"))
}
#[derive(Clone)]
struct Profile {
    input: launch::StandaloneProfileInput,
    /// Why this profile cannot launch; `None` when the contract holds.
    blocker: Option<String>,
    /// The blocker is Mesen refusing the game file as it is stored (an
    /// archive, UNIF, a header it does not recognise), not its setup.
    media_refused: bool,
}
#[derive(Clone, Default)]
pub(crate) struct Snapshot {
    profiles: Vec<Profile>,
}
impl Snapshot {
    fn unavailable(detail: &str) -> Self {
        Self {
            profiles: vec![Profile {
                input: launch::StandaloneProfileInput {
                    adapter_id: "mesen",
                    profile_id: "mesen:unavailable".into(),
                    profile_path: None,
                    eligible: false,
                    firmware: launch::FirmwareReadiness::Unknown,
                },
                blocker: Some(detail.into()),
                media_refused: false,
            }],
        }
    }
    /// Whether the library verified the file is not known: a refusal for want
    /// of that says `why` instead of "not verified".
    pub(crate) fn without_a_verification_answer(mut self, why: &str) -> Self {
        for profile in &mut self.profiles {
            if let Some(blocker) = &mut profile.blocker
                && blocker == launch::mesen_nes_zip::MESEN_NES_NO_VERIFIED_DATA
            {
                *blocker = why.into();
            }
        }
        self
    }
    pub(crate) fn inputs(&self) -> impl Iterator<Item = launch::StandaloneProfileInput> + '_ {
        self.profiles.iter().map(|p| p.input.clone())
    }
    /// Puts each ineligible profile's specific reason first on its candidate.
    /// An eligible profile is left exactly as the planner decided. On an
    /// option stopped by the player's chosen copy of Mesen (it runs after
    /// `chosen_copy::explain`), the chosen copy's sentence stays first and
    /// Mesen's own reason follows it.
    pub(crate) fn apply(&self, plan: &mut launch::LaunchPlan) {
        for candidate in &mut plan.candidates {
            let chosen_copy_first =
                crate::emulator_setup::chosen_copy::stopped_by_chosen_copy(candidate);
            let launch::LaunchTarget::Standalone {
                adapter_id: "mesen",
                profile_id,
                ..
            } = &candidate.target
            else {
                continue;
            };
            if let Some(profile) = self
                .profiles
                .iter()
                .find(|p| &p.input.profile_id == profile_id)
                && let Some(blocker) = profile.blocker.as_ref()
            {
                // Mesen refusing the file as stored is said as exactly that.
                // The file itself was found: the generic "archive launches
                // through RetroArch only" content refusal on this option
                // would read as a missing file (#753 acceptance).
                let kind = if profile.media_refused {
                    candidate.blockers.retain(|other| {
                        !(other.kind == launch::LaunchBlockerKind::ContentNotResolved
                            && other.detail
                                == crate::emulator_setup::readiness_input::ARCHIVE_NEEDS_RETROARCH)
                    });
                    launch::LaunchBlockerKind::MesenContentFormatUnsupported
                } else {
                    launch::LaunchBlockerKind::MesenBindingUnavailable
                };
                let at = if chosen_copy_first {
                    candidate.blockers.len()
                } else {
                    0
                };
                candidate.blockers.insert(
                    at,
                    launch::LaunchBlocker::new(kind, format!("{blocker} {NOTHING_CHANGED}")),
                );
                candidate.readiness = launch::LaunchReadiness::Blocked;
            }
        }
    }
}
/// The first unmet part of the launch contract for `profile`, or `None`.
pub(crate) fn contract_blocker(
    profile: &patch_manager::MesenProfile,
    roots: &MesenProfileDiscoveryRoots,
    store: &[VersionEvidence],
    failures: &std::collections::BTreeMap<std::path::PathBuf, String>,
    content: &std::path::Path,
    verified: bool,
) -> Option<String> {
    if let Err(detail) = media_check(content, profile, verified) {
        return Some(detail);
    }
    let binding = match patch_manager::resolve_mesen_native_launch_binding(profile) {
        Ok(binding) => binding,
        Err(error) => return Some(format!("Mesen setup is incomplete: {}.", error.detail)),
    };
    match launch::mesen_version::current_evidence(store, &binding.executable) {
        None => {
            if let Some(reason) = failures.get(&binding.executable) {
                return Some(format!(
                    "Check the Mesen version first: EmuWiz could not read it from {} ({reason}). Press Check Mesen version to try again.",
                    binding.executable.display()
                ));
            }
            return Some(format!(
                "Check the Mesen version first: {} has no current version check (EmuWiz reads it from the program file without running Mesen).",
                binding.executable.display()
            ));
        }
        Some(evidence) if !launch::mesen_version::is_supported(evidence) => {
            return Some(format!(
                "{} reports Mesen {}; native launch supports Mesen 2 only.",
                binding.executable.display(),
                evidence.version
            ));
        }
        Some(_) => {}
    }
    if let Err(detail) =
        launch::mesen_nes::validate_mesen_profile_binding(profile, roots, &binding.executable)
    {
        return Some(format!("Mesen settings: {detail}."));
    }
    if let Some(reason) =
        launch::mesen_execution::mesen_session_refusal(profile, &binding.executable)
    {
        return Some(reason);
    }
    let firmware = launch::mesen_nes::inspect_mesen_nes_firmware(profile, content);
    if !matches!(
        firmware.firmware,
        launch::FirmwareReadiness::Verified | launch::FirmwareReadiness::NotRequired
    ) {
        return Some(firmware.detail);
    }
    None
}
#[cfg(test)]
fn gather(
    selection: &Selection,
    roots: MesenProfileDiscoveryRoots,
    store: &[VersionEvidence],
) -> Snapshot {
    gather_recording(selection, roots, store.to_vec(), None)
}

/// Readiness for `selection`. A discovered Mesen program without current
/// version evidence (an upgrade, or an updated Mesen) has its version read
/// automatically first, without running it, and recorded at `store_path`.
fn gather_recording(
    selection: &Selection,
    mut roots: MesenProfileDiscoveryRoots,
    mut store: Vec<VersionEvidence>,
    store_path: Option<&std::path::Path>,
) -> Snapshot {
    let failures =
        launch::mesen_version::refresh_missing_evidence(&roots, &mut store, store_path, true);
    let store = store.as_slice();
    launch::mesen_version::apply_version_evidence(&mut roots, store);
    let discovery = patch_manager::discover_mesen_profiles(&roots);
    if discovery.profiles.is_empty() {
        return Snapshot::unavailable(
            "No native Mesen candidate was discovered on PATH with an existing default or portable profile.",
        );
    }
    let profiles = discovery
        .profiles
        .into_iter()
        .map(|profile| {
            let media_ok = media_check(&selection.path, &profile, selection.verified).is_ok();
            let firmware = launch::mesen_nes::inspect_mesen_nes_firmware(&profile, &selection.path);
            let blocker = contract_blocker(
                &profile,
                &roots,
                store,
                &failures,
                &selection.path,
                selection.verified,
            );
            Profile {
                input: launch::StandaloneProfileInput {
                    adapter_id: "mesen",
                    eligible: blocker.is_none(),
                    profile_id: profile.profile_id,
                    profile_path: Some(profile.configuration_path),
                    firmware: if media_ok {
                        firmware.firmware
                    } else {
                        launch::FirmwareReadiness::Unknown
                    },
                },
                blocker,
                media_refused: !media_ok,
            }
        })
        .collect();
    Snapshot { profiles }
}
/// Every recorded version check (empty when none). An unreadable record is
/// reported as the blocker instead of being treated as "never checked".
pub(crate) fn load_store() -> Result<Vec<VersionEvidence>, String> {
    launch::mesen_version::store_path_from_environment()
        .and_then(|path| launch::mesen_version::load_version_store(&path))
}
#[derive(Default)]
pub(crate) struct Controller {
    selection: Option<Selection>,
    pending: Option<(Selection, Receiver<Snapshot>)>,
    current: Snapshot,
    checked: Option<Instant>,
    repaint: Option<eframe::egui::Context>,
}
impl Controller {
    pub(crate) fn set_repaint_context(&mut self, context: &eframe::egui::Context) {
        self.repaint = Some(context.clone());
    }
    pub(crate) fn snapshot(state: &Arc<Mutex<Self>>, selection: Selection) -> Snapshot {
        let Ok(mut state) = state.lock() else {
            return Snapshot::unavailable("Mesen readiness worker is unavailable.");
        };
        if state.selection.as_ref() != Some(&selection) {
            state.selection = Some(selection.clone());
            state.current = Snapshot::default();
            state.checked = None;
        }
        if let Some((job, receiver)) = state.pending.take() {
            match receiver.try_recv() {
                Ok(snapshot) if job == selection => {
                    state.current = snapshot;
                    state.checked = Some(Instant::now());
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => state.pending = Some((job, receiver)),
                Err(TryRecvError::Disconnected) => {
                    state.current = Snapshot::unavailable("Mesen readiness inspection failed.");
                    state.checked = Some(Instant::now());
                }
            }
        }
        if state.pending.is_none()
            && state
                .checked
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
            // Counted against the storage's reader budget; not started
            // while the storage is not answering.
            && let Some(permit) = crate::storage_gate::permit(&selection.path)
        {
            let (tx, rx) = mpsc::channel();
            state.pending = Some((selection.clone(), rx));
            let repaint = state.repaint.clone();
            std::thread::spawn(move || {
                let _permit = permit;
                let snapshot = match (MesenProfileDiscoveryRoots::from_environment(), load_store())
                {
                    (Ok(roots), Ok(store)) => gather_recording(
                        &selection,
                        roots,
                        store,
                        launch::mesen_version::store_path_from_environment()
                            .ok()
                            .as_deref(),
                    ),
                    (Err(error), _) => Snapshot::unavailable(&error.to_string()),
                    (_, Err(error)) => Snapshot::unavailable(&error),
                };
                let _ = tx.send(snapshot);
                if let Some(context) = repaint {
                    crate::emulator_setup::answers::arrived(&context);
                    context.request_repaint();
                }
            });
        }
        if let Some(context) = &state.repaint {
            context.request_repaint_after(Duration::from_secs(5));
        }
        // Mark pending explicitly; absence is not success or missing firmware.
        if state.current.profiles.is_empty() {
            Snapshot::unavailable(
                "Checking native Mesen NES/FDS readiness; firmware evidence is not loaded yet.",
            )
        } else {
            state.current.clone()
        }
    }
}
#[cfg(test)]
pub(crate) mod tests;

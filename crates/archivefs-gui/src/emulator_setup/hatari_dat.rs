//! Launch-planner inputs for one DAT-verified Atari ST disk and Hatari, plus
//! the catalogue verdict that decides whether the local, unverified Hatari
//! route (`emulator_setup::hatari`) may be offered at all.
//!
//! Game identity comes only from core's TOSEC whole-file check
//! (`Database::tosec_disk_launch_identity`); a filename, folder or extension
//! never creates it, and the local media key never mints
//! `VerifiedIdentityFact::AtariStTitle`. A verified disk gets the planner
//! lane (the shared evidence bridge resolves `AtariST` + `AtariStTitle`, and
//! core's Hatari planner candidate appears). Without catalogue evidence the
//! local route stays available, labelled unverified. Any catalogue evidence
//! that is not a verified single-medium game (a numbered disk, a conflict,
//! another system's catalogue, a stale catalogue) refuses both.
//!
//! The plan-time verdict is held per unchanged files (on the interface thread
//! it is worked out off it, in place on this computer's own disks); it is
//! never launch authority: Play re-derives the identity at click time.
use archivefs_core::dat::tosec_disk_identity::{TosecDiskLaunchIdentity, TosecDiskPlatform};
use archivefs_core::launch::hatari_autostart::{self, DiskStart};
use archivefs_core::launch::hatari_emutos;
use archivefs_core::launch::input_projection::VerifiedIdentityFact;
use archivefs_core::launch::{
    CanonicalIdentityStatus, LaunchBlockerKind, LaunchCandidate, LaunchPlan, LaunchReadiness,
    LaunchTarget, LaunchWarning, LaunchWarningKind, StandaloneProfileInput,
};
use archivefs_core::patch_manager::{
    HatariIdentityState, HatariMachineModel, HatariProfileDiscoveryRoots,
    HatariSelectedGameRequest, HatariTosReference, HatariTosRom, discover_hatari_profiles,
    inspect_hatari_game,
};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

const VERDICT_REUSE: Duration = Duration::from_secs(10);
/// Enough for any floppy image.
const MAX_START_BYTES: u64 = 4 * 1024 * 1024;
const TOS_REUSE: Duration = Duration::from_secs(300);

/// What the catalogue says about one Atari ST disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CatalogueVerdict {
    /// A current TOSEC match proving a single-medium game: planner lane.
    Verified(Box<TosecDiskLaunchIdentity>),
    /// No saved catalogue evidence concerns this file: the local,
    /// labelled-unverified route may be offered.
    FallbackAllowed,
    /// The catalogue does not verify this disk (a numbered disk, a stale or
    /// missing inventory, a changed file, weak or unproven evidence, or the
    /// catalogue could not be read). Only the verified lane is refused: the
    /// local, labelled-unverified route stays exactly as before #753 (an
    /// upgrade never blocks what worked), with this reason shown.
    Caveat(String),
    /// A recorded match in ANOTHER system's catalogue: offering the local
    /// route would let a folder/extension hint override that evidence, so
    /// neither route is offered.
    Blocked(String),
}

/// The verdict for one catalogue decision (`Err` = the catalogue could not
/// be read). Only a positive verification or a foreign-catalogue match takes
/// the local route away.
pub(crate) fn verdict_for(
    decision: Result<archivefs_core::launch::TosecDiskDecision, String>,
) -> CatalogueVerdict {
    use archivefs_core::dat::tosec_disk_identity::TosecDiskIdentityRefusal as Refusal;
    match decision {
        Ok(Ok(identity)) => CatalogueVerdict::Verified(Box::new(identity)),
        Ok(Err(refusal)) if refusal.permits_unverified_fallback() => {
            CatalogueVerdict::FallbackAllowed
        }
        Ok(Err(refusal @ Refusal::ForeignCatalogue(_))) => {
            CatalogueVerdict::Blocked(refusal.reason())
        }
        Ok(Err(refusal)) => CatalogueVerdict::Caveat(refusal.reason()),
        Err(reason) => CatalogueVerdict::Caveat(reason),
    }
}

type Stamp = Vec<Option<(u64, SystemTime)>>;

fn stamp(paths: &[&Path]) -> Stamp {
    paths
        .iter()
        .map(|path| {
            std::fs::symlink_metadata(path)
                .ok()
                .and_then(|m| Some((m.len(), m.modified().ok()?)))
        })
        .collect()
}

#[cfg(test)]
thread_local! {
    /// For tests: verdicts worked out on this thread.
    pub(crate) static VERDICTS_HERE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Derives the verdict from an explicit catalogue database and DAT config.
pub(crate) fn verdict_at(database: &Path, config: &Path, path: &Path) -> CatalogueVerdict {
    #[cfg(test)]
    VERDICTS_HERE.set(VERDICTS_HERE.get() + 1);
    if !TosecDiskPlatform::AtariSt.accepts_path(path) {
        return CatalogueVerdict::FallbackAllowed;
    }
    // No library catalogue at all: nothing can be saved about this file.
    if std::fs::symlink_metadata(database).is_err() {
        return CatalogueVerdict::FallbackAllowed;
    }
    verdict_for(archivefs_core::launch::tosec_disk_launch_decision_at(
        database,
        config,
        path,
        TosecDiskPlatform::AtariSt,
    ))
}

type CachedVerdict = (PathBuf, Stamp, Instant, CatalogueVerdict);
static VERDICT: LazyLock<Mutex<Option<CachedVerdict>>> = LazyLock::new(Default::default);

/// The verdict with this process's catalogue database and DAT config,
/// reused briefly while the disk, database and config are unchanged.
pub(crate) fn verdict(path: &Path) -> CatalogueVerdict {
    let Some((database, config)) = archivefs_core::launch::default_tosec_identity_paths() else {
        return CatalogueVerdict::Caveat("The library catalogue location is unknown.".into());
    };
    let now = stamp(&[path, &database, &config]);
    let mut cache = VERDICT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((cached, at_stamp, at, verdict)) = cache.as_ref()
        && cached == path
        && *at_stamp == now
        && at.elapsed() < VERDICT_REUSE
    {
        return verdict.clone();
    }
    let verdict = verdict_at(&database, &config, path);
    *cache = Some((path.to_path_buf(), now, Instant::now(), verdict.clone()));
    verdict
}

/// [`verdict`] for the interface thread: worked out off it unless the disk
/// is on this computer's own disks, held while the disk and the catalogue
/// are unchanged. `None` while it is first being worked out, and when the
/// disk's storage is not answering.
fn drawn_verdict(path: &Path) -> Option<CatalogueVerdict> {
    let (database, config) = archivefs_core::launch::default_tosec_identity_paths()?;
    let catalogue = crate::storage_gate::also(&[
        crate::storage_gate::stamp(&database),
        crate::storage_gate::stamp(&config),
    ]);
    Some(
        (*crate::storage_gate::found_proving(
            "hatari-dat-verdict",
            path,
            catalogue,
            VERDICT_REUSE,
            move |path| verdict_at(&database, &config, path),
        )?)
        .clone(),
    )
}

/// The registered DAT files that may hold TOS images: TOSEC publishes them
/// as `<System> - Firmware`. Only those are parsed, so a TOS lookup never
/// reads every game catalogue; a match in any of them for another system
/// still refuses (see `archivefs_core::launch::hatari_tos_evidence`).
fn firmware_dat_paths() -> (Vec<PathBuf>, Option<PathBuf>) {
    let config_path = archivefs_core::dat::sources::default_dat_sources_config_path().ok();
    let Ok(config) = archivefs_core::dat::sources::load_dat_sources_config_default() else {
        return (Vec::new(), config_path);
    };
    let (registry, _) = archivefs_core::dat::sources::DatSourceRegistry::from_config(&config);
    let paths = registry
        .sorted_enabled()
        .into_iter()
        .filter(|entry| entry.kind == archivefs_core::dat::sources::DatSourceKind::File)
        .filter(|entry| {
            entry
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.to_ascii_lowercase().contains("firmware"))
        })
        .map(|entry| entry.path.clone())
        .collect();
    (paths, config_path)
}

/// Trusted TOS references for the configured TOS image, from the registered
/// TOSEC firmware DATs. Empty (TOS stays `PresentUnverified`) when none
/// matches exactly.
pub(crate) fn tos_references_from(
    tos_path: &Path,
    firmware_dats: &[PathBuf],
) -> Vec<HatariTosReference> {
    let sources: Vec<_> = firmware_dats
        .iter()
        .filter_map(|path| archivefs_core::identity_source::tosec::import_tosec_dat(path).ok())
        .collect();
    archivefs_core::launch::hatari_tos_evidence::hatari_tos_references(tos_path, &sources)
}

type CachedTos = (PathBuf, Stamp, Instant, Vec<HatariTosReference>);
static TOS: LazyLock<Mutex<Vec<CachedTos>>> = LazyLock::new(Default::default);

/// [`tos_references_from`] with this process's registered DATs, reused for
/// a few minutes while the TOS file, the DAT configuration and the firmware
/// DATs are unchanged. The inspector re-hashes the TOS image itself, so a
/// reused reference can never verify different bytes.
pub(crate) fn tos_references(tos_path: Option<&Path>) -> Vec<HatariTosReference> {
    let Some(tos_path) = tos_path else {
        return Vec::new();
    };
    let (dats, config) = firmware_dat_paths();
    let mut watched: Vec<&Path> = vec![tos_path];
    if let Some(config) = &config {
        watched.push(config);
    }
    watched.extend(dats.iter().map(PathBuf::as_path));
    let now = stamp(&watched);
    let mut cache = TOS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((_, _, _, references)) = cache.iter().find(|(path, at_stamp, at, _)| {
        path == tos_path && *at_stamp == now && at.elapsed() < TOS_REUSE
    }) {
        return references.clone();
    }
    let references = tos_references_from(tos_path, &dats);
    cache.retain(|(path, _, _, _)| path != tos_path);
    if cache.len() >= 8 {
        cache.remove(0);
    }
    cache.push((
        tos_path.to_path_buf(),
        now,
        Instant::now(),
        references.clone(),
    ));
    references
}

/// Planner inputs for a DAT-verified disk. The `AtariStTitle` fact is
/// required to build them and is re-derived at click time; the planner
/// itself needs only the identity and the profiles.
#[derive(Clone, Debug)]
pub(crate) struct HatariDatInputs {
    verified: TosecDiskLaunchIdentity,
    pub(crate) identity: CanonicalIdentityStatus,
    pub(crate) profiles: Vec<StandaloneProfileInput>,
}

/// One planner profile per discovered Hatari profile, with firmware
/// readiness from the configured TOS (Verified only via a trusted reference).
///
/// A TOS that is missing is said to be missing: EmuTOS is only brought in by
/// [`let_emutos_stand_in`], once nothing else can play the disk.
pub(crate) fn inputs_for(
    path: &Path,
    identity: &TosecDiskLaunchIdentity,
    roots: &HatariProfileDiscoveryRoots,
    tos_refs: &dyn Fn(Option<&Path>) -> Vec<HatariTosReference>,
) -> Option<HatariDatInputs> {
    inputs_with(path, identity, roots, tos_refs, false)
}

fn inputs_with(
    path: &Path,
    identity: &TosecDiskLaunchIdentity,
    roots: &HatariProfileDiscoveryRoots,
    tos_refs: &dyn Fn(Option<&Path>) -> Vec<HatariTosReference>,
    emutos: bool,
) -> Option<HatariDatInputs> {
    let (status, facts) = archivefs_core::launch::tosec_disk_canonical_identity(path, identity);
    let verified_title = facts.iter().find_map(|fact| match fact {
        VerifiedIdentityFact::AtariStTitle(value) => Some(value.clone()),
        _ => None,
    })?;
    let profiles = discover_hatari_profiles(roots)
        .profiles
        .into_iter()
        .take(8)
        .map(|profile| {
            let config = archivefs_core::patch_manager::inspect_hatari_game(
                &profile,
                &HatariSelectedGameRequest {
                    canonical_platform: Some("AtariST".into()),
                    identity_state: HatariIdentityState::Verified,
                    verified_title: Some(verified_title.clone()),
                },
                &[],
            );
            let references = tos_refs(config.health.tos.path.as_deref());
            let mut inspection = inspect_hatari_game(
                &profile,
                &HatariSelectedGameRequest {
                    canonical_platform: Some("AtariST".into()),
                    identity_state: HatariIdentityState::Verified,
                    verified_title: Some(verified_title.clone()),
                },
                &references,
            );
            if emutos && !hatari_emutos::own_tos_is_usable(&inspection.health.tos) {
                let image = hatari_emutos::find(inspection.config.machine.model, roots);
                hatari_emutos::stand_in(&mut inspection, image.as_ref());
            }
            StandaloneProfileInput {
                adapter_id: "hatari",
                profile_id: profile.profile_id.clone(),
                profile_path: Some(profile.config_path.clone()),
                eligible: profile.eligible,
                firmware: archivefs_core::launch::hatari_firmware_readiness(
                    inspection.health.tos.health,
                ),
            }
        })
        .collect();
    Some(HatariDatInputs {
        verified: identity.clone(),
        identity: status,
        profiles,
    })
}

/// What the player is told about a disk that plays with `tos`: EmuTOS
/// standing in, and what to do when the disk stops at the desktop.
pub(crate) fn notes(tos: &HatariTosRom, start: &DiskStart) -> Vec<String> {
    let emutos = tos.sha256.as_deref().is_some_and(hatari_emutos::is_emutos);
    let starts_one = tos
        .path
        .as_deref()
        .is_some_and(hatari_autostart::tos_file_can_start);
    emutos
        .then(|| hatari_emutos::NOTICE.to_owned())
        .into_iter()
        .chain(start.at_the_desktop(starts_one))
        .collect()
}

/// Puts `notes` on a Hatari candidate that can play, in the place of the
/// general "TOS is present but was not verified" line.
pub(crate) fn say(candidate: &mut LaunchCandidate, notes: &[String]) {
    if notes.is_empty() || candidate.readiness == LaunchReadiness::Blocked {
        return;
    }
    let kind = LaunchWarningKind::FirmwarePresentUnverified;
    candidate.warnings.retain(|warning| warning.kind != kind);
    // First: the game card has room for one line only.
    candidate.warnings.splice(
        0..0,
        notes
            .iter()
            .map(|note| LaunchWarning::new(kind, note.clone())),
    );
    candidate.readiness = LaunchReadiness::ReadyWithWarnings;
}

fn is_hatari(candidate: &LaunchCandidate) -> bool {
    matches!(
        candidate.target,
        LaunchTarget::Standalone {
            adapter_id: "hatari",
            ..
        }
    )
}

/// For a verified disk nothing on this machine can play because Hatari has
/// no TOS: offers it with EmuTOS when there is one, and otherwise says what
/// to get. A plan with anything in it that can play is never changed, so a
/// game that already starts some way keeps starting that way.
///
/// `rebuild` makes the same plan again with other Hatari profiles.
pub(crate) fn let_emutos_stand_in(
    path: &Path,
    inputs: &HatariDatInputs,
    plan: &mut LaunchPlan,
    rebuild: impl FnOnce(Vec<StandaloneProfileInput>) -> LaunchPlan,
) {
    if plan
        .candidates
        .iter()
        .any(|candidate| candidate.readiness != LaunchReadiness::Blocked)
    {
        return;
    }
    let Ok(roots) = hatari_emutos::launch_roots() else {
        return;
    };
    let_emutos_stand_in_at(path, inputs, plan, &roots, rebuild);
}

pub(crate) fn let_emutos_stand_in_at(
    path: &Path,
    inputs: &HatariDatInputs,
    plan: &mut LaunchPlan,
    roots: &HatariProfileDiscoveryRoots,
    rebuild: impl FnOnce(Vec<StandaloneProfileInput>) -> LaunchPlan,
) {
    let Some(with) = inputs_with(path, &inputs.verified, roots, &|_| Vec::new(), true) else {
        return;
    };
    if with.profiles.is_empty() {
        return;
    }
    let mut again = rebuild(with.profiles);
    let playable = again
        .candidates
        .iter()
        .any(|c| is_hatari(c) && c.readiness != LaunchReadiness::Blocked);
    for candidate in again.candidates.iter_mut().filter(|c| is_hatari(c)) {
        if playable {
            say(candidate, &[hatari_emutos::NOTICE.to_owned()]);
        } else if let Some(blocker) = candidate
            .blockers
            .iter_mut()
            .find(|blocker| blocker.kind == LaunchBlockerKind::RequiredFirmwareMissing)
        {
            let machine = discover_hatari_profiles(roots)
                .profiles
                .first()
                .map_or(HatariMachineModel::St, |profile| {
                    archivefs_core::launch::hatari_emutos::machine_of(profile)
                });
            blocker.detail = hatari_emutos::missing_message(machine, roots);
        }
    }
    *plan = again;
}

/// Adds what to do at the desktop to a verified disk's Hatari candidates.
/// The disk is read off the interface thread, once while it is unchanged.
pub(crate) fn say_how_it_starts(path: &Path, plan: &mut LaunchPlan) {
    if !plan.candidates.iter().any(is_hatari) {
        return;
    }
    let Some(start) = crate::storage_gate::found("hatari-start", path, 0, |path| {
        std::fs::File::open(path)
            .and_then(|file| {
                let mut bytes = Vec::new();
                std::io::Read::read_to_end(
                    &mut std::io::Read::take(file, MAX_START_BYTES),
                    &mut bytes,
                )?;
                Ok(hatari_autostart::disk_start(path, &bytes))
            })
            .unwrap_or(DiskStart::ByItself)
    }) else {
        return;
    };
    if *start == DiskStart::ByItself {
        return;
    }
    let Ok(roots) = HatariProfileDiscoveryRoots::from_environment() else {
        return;
    };
    let profiles = discover_hatari_profiles(&roots).profiles;
    for candidate in plan.candidates.iter_mut().filter(|c| is_hatari(c)) {
        // EmuTOS always starts the one program. An own TOS may be too old.
        let emutos = candidate
            .warnings
            .iter()
            .any(|warning| warning.detail.starts_with(hatari_emutos::NOTICE));
        let own = profiles
            .iter()
            .find(|profile| {
                matches!(&candidate.target, LaunchTarget::Standalone { profile_id, .. }
                    if *profile_id == profile.profile_id)
            })
            .and_then(hatari_emutos::tos_path_of);
        let starts_one =
            emutos || own.is_some_and(|tos| hatari_autostart::tos_file_can_start(&tos));
        let Some(hint) = start.at_the_desktop(starts_one) else {
            continue;
        };
        let mut lines = Vec::new();
        if emutos {
            lines.push(hatari_emutos::NOTICE.to_owned());
        }
        lines.push(hint);
        say(candidate, &lines);
    }
}

/// `.st`/`.stx`: the disks main's local Hatari lane handled.
pub(crate) fn is_native_lane_disk(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension.to_ascii_lowercase().as_str(), "st" | "stx"))
}

/// `Some` only for an Atari ST disk the catalogue verifies; the library
/// platform, when known, must not name another system.
pub(crate) fn launch_inputs(focused: &Path, platform: Option<&str>) -> Option<HatariDatInputs> {
    // Only the disks whose sole Play route before #753 was native Hatari (the
    // local lane): `.msa` keeps main's unverified-media route, so its Play
    // never changes emulator (and TOSEC publishes no MSA catalogue anyway).
    if !is_native_lane_disk(focused)
        || platform
            .is_some_and(|p| archivefs_core::canonical_platform_for_alias(p) != Some("AtariST"))
    {
        return None;
    }
    let CatalogueVerdict::Verified(identity) = drawn_verdict(focused)? else {
        return None;
    };
    let roots = HatariProfileDiscoveryRoots::from_environment().ok()?;
    inputs_for(focused, &identity, &roots, &tos_references)
}

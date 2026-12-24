//! Launch-planner inputs for one single-disk Amiga ADF and FS-UAE.
//!
//! Game identity comes only from core's DAT check
//! (`Database::amiga_adf_launch_identity`); a filename, folder or extension
//! never creates it. Without a DAT match (and without catalogue evidence
//! against), core's local-media route can still allow one plausible,
//! non-multi-disk floppy image; that proves media, not which game it is. Each discovered FS-UAE profile becomes a planner profile
//! plus, when it can run the game, a typed request that core preflights again
//! at click time. The plan-time identity is cached briefly because checking
//! it hashes every configured DAT; it is never launch authority.
use archivefs_core::dat::amiga_adf_identity::{AmigaAdfIdentityRefusal, AmigaAdfLaunchIdentity};
#[cfg(target_os = "linux")]
use archivefs_core::launch::{
    AmiberryAdfLaunchRequest, AmiberryAdfRefusal, build_amiberry_adf_request,
    build_unverified_amiberry_adf_request,
};
use archivefs_core::launch::{
    CanonicalIdentityStatus, FirmwareReadiness, FsUaeAdfLaunchError, FsUaeAdfLaunchRequest,
    LocalAdfMedia, StandaloneProfileInput, adf_canonical_identity, build_fsuae_adf_request,
    build_fsuae_local_adf_request, current_adf_launch_decision, default_adf_identity_paths,
    fsuae_adf_profile_refusal,
};
use archivefs_core::patch_manager::{
    AmigaEmulatorKind, AmigaProfileDiscoveryRoots, discover_amiga_profiles,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// How long a plan-time identity is reused for the same unchanged files.
const IDENTITY_REUSE: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub(crate) struct AdfLaunchInputs<R = FsUaeAdfLaunchRequest> {
    pub(crate) identity: CanonicalIdentityStatus,
    pub(crate) profiles: Vec<StandaloneProfileInput>,
    pub(crate) requests: Vec<(String, String, R)>,
    /// Native Amiberry offers for the same catalogue-verified disk, keyed
    /// like `requests`. Never filled by the local-media or IPF routes.
    #[cfg(target_os = "linux")]
    pub(crate) amiberry: Vec<(String, String, AmiberryAdfLaunchRequest)>,
    /// Why an Amiberry installation listed in `profiles` was refused for
    /// this disk, by profile id: shown on its card instead of a bare
    /// "not eligible".
    #[cfg(target_os = "linux")]
    pub(crate) amiberry_refusals: Vec<AmiberryRefused>,
}

/// The FS-UAE inputs for a zipped Amiga IPF disk set.
pub(crate) type IpfZipLaunchInputs =
    AdfLaunchInputs<archivefs_core::launch::fsuae_ipf_zip::FsUaeIpfZipLaunchRequest>;
type CachedIpfZip = (PathBuf, String, Stamp, Instant, Option<IpfZipLaunchInputs>);

type Stamp = Vec<Option<(u64, SystemTime)>>;
/// `None`: the catalogue could not be read, so nothing is known against it.
type Decision = Result<AmigaAdfLaunchIdentity, AmigaAdfIdentityRefusal>;
/// Amiberry's planner profiles, typed offers, and refusal reasons (by
/// profile id) for one disk.
#[cfg(target_os = "linux")]
pub(crate) type AmiberryOffers = (
    Vec<StandaloneProfileInput>,
    Vec<(String, String, AmiberryAdfLaunchRequest)>,
    Vec<AmiberryRefused>,
);

/// One Amiberry installation that will not start this disk, with its reason.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AmiberryRefused {
    pub(crate) profile_id: String,
    pub(crate) reason: String,
    /// The reason is about the game file, not the installation or profile
    /// (`AmiberryAdfRefusal::is_about_the_game_file`).
    pub(crate) about_game_file: bool,
}

thread_local! {
    static IPF_ZIP: RefCell<Option<CachedIpfZip>> = const { RefCell::new(None) };
}

fn stamp(paths: &[&Path]) -> Stamp {
    paths
        .iter()
        .map(|path| crate::storage_gate::stamp(path))
        .collect()
}

fn is_amiga_adf(path: &Path, platform: Option<&str>) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("adf"))
        // Core re-checks the stored platform; here only a known other
        // platform skips the catalogue read.
        && platform.is_none_or(|p| archivefs_core::canonical_platform_for_alias(p) == Some("Amiga"))
}

/// The catalogue's decision for the ADF. Deciding it hashes the whole
/// image, so on this computer's own disks it is decided once for an
/// unchanged ADF and unchanged catalogue (the shared storage watch holds it
/// against the file's size, times and inode). Elsewhere the storage cannot
/// show a replaced image (every ADF has the same length), so the decision
/// stands for [`IDENTITY_REUSE`] and is then decided again from the file,
/// off this thread. `None` while it is first being decided, and when its
/// storage is not answering.
fn cached_decision(path: &Path) -> Option<Decision> {
    let (database, config) = default_adf_identity_paths()?;
    let catalogue = crate::storage_gate::also(&stamp(&[database.as_path(), config.as_path()]));
    (*crate::storage_gate::found_proving(
        "amiga-adf-decision",
        path,
        catalogue,
        IDENTITY_REUSE,
        |path| current_adf_launch_decision(path).ok(),
    )?)
    .clone()
}

/// The ADF's own media facts (its checksum among them): read once for an
/// unchanged ADF, as [`cached_decision`].
fn cached_media(path: &Path) -> Option<LocalAdfMedia> {
    // Read by the child reader, not this process, unless the ADF is on
    // this computer's own disks.
    let answer = crate::storage_gate::job_proving("adf-media", &[], path, IDENTITY_REUSE)?;
    LocalAdfMedia::from_answer(path, answer.as_ref().as_ref().ok()?)
}

/// `None` unless `focused` is an Amiga ADF that either has a verified
/// single-disk DAT identity, or - with no catalogue evidence against it - is
/// one plausible, non-multi-disk floppy image (local media route; no game
/// identity is claimed). The catalogue is always asked first.
pub(crate) fn launch_inputs(focused: &Path, platform: Option<&str>) -> Option<AdfLaunchInputs> {
    if !is_amiga_adf(focused, platform) {
        return None;
    }
    #[cfg(test)]
    if let Some((roots, database, known)) = TEST_COMPUTER.with_borrow(Clone::clone) {
        let config = database.with_extension("toml");
        if let Some(identity) = known {
            return Some(inputs_for(&identity, focused, &roots, database, config));
        }
        let media = archivefs_core::launch::local_adf_media(focused).ok()?;
        return Some(local_inputs_for(
            &media, platform?, &roots, database, config,
        ));
    }
    let roots = AmigaProfileDiscoveryRoots::from_environment()?;
    let (database, config) = default_adf_identity_paths()?;
    match cached_decision(focused)? {
        Ok(identity) => Some(inputs_for(&identity, focused, &roots, database, config)),
        Err(refusal) if !refusal.permits_local_media() => None,
        Err(_) => {
            // The local route needs a library platform that says Amiga.
            let platform = platform?;
            let media = cached_media(focused)?;
            Some(local_inputs_for(&media, platform, &roots, database, config))
        }
    }
}

#[cfg(test)]
pub(crate) type TestComputer = (
    AmigaProfileDiscoveryRoots,
    PathBuf,
    Option<AmigaAdfLaunchIdentity>,
);

#[cfg(test)]
thread_local! {
    /// A test's own made-up computer, for the thread of that test: its
    /// emulators, its library file and what its catalogues say of every disk
    /// (`None`: they know no disk).
    pub(crate) static TEST_COMPUTER: RefCell<Option<TestComputer>> = const { RefCell::new(None) };
}

/// Whether this identity is only the disk's own bytes: no catalogue game.
pub(crate) fn is_local_media(identity: &CanonicalIdentityStatus) -> bool {
    matches!(
        identity,
        CanonicalIdentityStatus::Resolved(resolved)
            if resolved.game_key.starts_with(archivefs_core::launch::LOCAL_ADF_KEY_PREFIX)
    )
}

/// The local-media route: the same profile checks as the verified route, a
/// request marked as local media, and a planner identity that is only the
/// file's own bytes - never a catalogue game.
pub(crate) fn local_inputs_for(
    media: &LocalAdfMedia,
    platform: &str,
    roots: &AmigaProfileDiscoveryRoots,
    database: PathBuf,
    config: PathBuf,
) -> AdfLaunchInputs {
    let key = format!(
        "{}{}",
        archivefs_core::launch::LOCAL_ADF_KEY_PREFIX,
        media.sha256
    );
    #[allow(unused_mut)]
    let mut inputs = collect(
        CanonicalIdentityStatus::Resolved(archivefs_core::launch::ResolvedIdentity {
            platform_id: "Amiga".into(),
            game_key: key,
        }),
        roots,
        |profile| {
            build_fsuae_local_adf_request(
                media,
                platform,
                profile,
                roots,
                database.clone(),
                config.clone(),
            )
        },
    );
    // Amiberry for the same unidentified disk (owner #753: "Try anyway"
    // through Amiberry for unidentified ADFs): the same offer as a try,
    // bound to the disk's own `unverified:` key, re-derived at the click,
    // warned as not identified (`warn_unidentified_tries`), never recorded.
    // Working it out reads the whole disk once per installation, so it is
    // done off this thread (in place on this computer's own disks), keyed on
    // the media answer the caller already has; nothing is offered until then.
    #[cfg(target_os = "linux")]
    if let Some((profiles, requests, refusals)) = local_try_offers(media, roots) {
        inputs.profiles.extend(profiles);
        inputs.amiberry.extend(requests);
        inputs.amiberry_refusals.extend(refusals);
    }
    inputs
}

/// The local route's Amiberry try offer for `media`: see [`local_inputs_for`].
#[cfg(target_os = "linux")]
fn local_try_offers(
    media: &LocalAdfMedia,
    roots: &AmigaProfileDiscoveryRoots,
) -> Option<AmiberryOffers> {
    let also = crate::storage_gate::also(&(media.sha256.as_str(), format!("{roots:?}")));
    let roots = roots.clone();
    (*crate::storage_gate::looked_for(
        "amiberry-local-try",
        &media.path,
        also,
        IDENTITY_REUSE,
        move |adf| {
            let lane = archivefs_core::launch::unverified_media::platform_media_identity_fresh(
                adf, "Amiga",
            )?;
            unverified_amiberry_offers(adf, &lane.game_key, &roots)
        },
    )?)
    .clone()
}

/// The "game not identified" warning on an Amiberry offer for a disk with
/// no catalogue identity, where no unverified-lane warning step ran (the
/// library-platform local route). Never removes a blocker or touches a
/// blocked candidate.
#[cfg(target_os = "linux")]
pub(crate) const UNIDENTIFIED_AMIBERRY_WARNING: &str = "Game not identified: no catalogue (DAT) entry matches this disk. EmuWiz checked that it is one Amiga floppy image and not part of a multi-disk set, and starts a private copy in Amiberry. Nothing is recorded as the game's identity, and it stops applying if the file changes.";

/// Adds [`UNIDENTIFIED_AMIBERRY_WARNING`] to every usable Amiberry candidate
/// whose offer is a "Try anyway" one, and shows each refused installation's
/// own reason instead of the planner's generic "not eligible".
#[cfg(target_os = "linux")]
pub(crate) fn warn_unidentified_tries(
    plan: &mut archivefs_core::launch::LaunchPlan,
    offers: &[(String, String, AmiberryAdfLaunchRequest)],
    refusals: &[AmiberryRefused],
) {
    use archivefs_core::launch::{
        LaunchBlockerKind, LaunchReadiness, LaunchTarget, LaunchWarning, LaunchWarningKind,
    };
    for candidate in &mut plan.candidates {
        let LaunchTarget::Standalone {
            adapter_id: "amiberry",
            profile_id,
            ..
        } = &candidate.target
        else {
            continue;
        };
        // After `chosen_copy::explain`: the player's chosen copy's sentence
        // (and its fix) stays on an option it stops.
        if let Some(refused) = refusals.iter().find(|r| &r.profile_id == profile_id) {
            let stopped = crate::emulator_setup::chosen_copy::stopped_by_chosen_copy(candidate);
            for blocker in &mut candidate.blockers {
                if stopped {
                    crate::emulator_setup::chosen_copy::say_why_not_used(
                        &mut blocker.detail,
                        &refused.reason,
                    );
                } else if blocker.kind == LaunchBlockerKind::ProfileIneligible {
                    blocker.detail = refused.reason.clone();
                    // A refused game file is not an emulator that needs
                    // setting up (#753: "Emulator needed" on a multi-disk ADF).
                    if refused.about_game_file {
                        blocker.kind = LaunchBlockerKind::AmiberryContentFormatUnsupported;
                    }
                }
            }
        }
        let is_try = offers
            .iter()
            .any(|(_, id, request)| id == profile_id && request.unverified);
        if !is_try
            || candidate.readiness == LaunchReadiness::Blocked
            || candidate
                .warnings
                .iter()
                .any(|w| w.kind == LaunchWarningKind::IdentityUnverified)
        {
            continue;
        }
        candidate.warnings.push(LaunchWarning::new(
            LaunchWarningKind::IdentityUnverified,
            UNIDENTIFIED_AMIBERRY_WARNING,
        ));
        if candidate.readiness == LaunchReadiness::Ready {
            candidate.readiness = LaunchReadiness::ReadyWithWarnings;
        }
    }
    let count = |r: LaunchReadiness| plan.candidates.iter().filter(|c| c.readiness == r).count();
    plan.summary.ready = count(LaunchReadiness::Ready);
    plan.summary.ready_with_warnings = count(LaunchReadiness::ReadyWithWarnings);
    plan.summary.blocked = count(LaunchReadiness::Blocked);
}

pub(crate) fn inputs_for(
    identity: &AmigaAdfLaunchIdentity,
    content: &Path,
    roots: &AmigaProfileDiscoveryRoots,
    database: PathBuf,
    config: PathBuf,
) -> AdfLaunchInputs {
    let (status, _) = adf_canonical_identity(identity);
    #[allow(unused_mut)]
    let mut inputs = collect(status, roots, |profile| {
        build_fsuae_adf_request(
            identity,
            content,
            profile,
            roots,
            database.clone(),
            config.clone(),
        )
    });
    #[cfg(target_os = "linux")]
    collect_amiberry(&mut inputs, identity, content, roots, &database, &config);
    inputs
}

/// Native Amiberry beside FS-UAE for the same catalogue-verified disk (owner
/// batch #753). It is opt-in for ADF content (core's planner): a ready
/// FS-UAE or RetroArch route keeps Play, and Amiberry is used when chosen or
/// remembered, or when it is the only ready route. Only an existing installation with a program is listed; a
/// missing Kickstart is a firmware step, and any other refusal leaves the
/// installation ineligible with core's reason kept for the click.
#[cfg(target_os = "linux")]
fn collect_amiberry(
    inputs: &mut AdfLaunchInputs,
    identity: &AmigaAdfLaunchIdentity,
    content: &Path,
    roots: &AmigaProfileDiscoveryRoots,
    database: &Path,
    config: &Path,
) {
    let (profiles, requests, refusals) = amiberry_offers(roots, |profile| {
        build_amiberry_adf_request(
            identity,
            content,
            profile,
            roots,
            database.to_path_buf(),
            config.to_path_buf(),
        )
    });
    inputs.profiles.extend(profiles);
    inputs.amiberry.extend(requests);
    inputs.amiberry_refusals.extend(refusals);
}

/// Every existing Amiberry installation with a program, as a planner
/// profile, and an offer where `build` accepts it.
#[cfg(target_os = "linux")]
fn amiberry_offers(
    roots: &AmigaProfileDiscoveryRoots,
    build: impl Fn(
        &archivefs_core::patch_manager::AmigaProfile,
    ) -> Result<AmiberryAdfLaunchRequest, AmiberryAdfRefusal>,
) -> AmiberryOffers {
    let mut profiles = Vec::new();
    let mut requests = Vec::new();
    let mut refusals = Vec::new();
    for profile in discover_amiga_profiles(roots).profiles {
        if !is_usable_amiberry(&profile, roots) {
            continue;
        }
        let (eligible, firmware) = match build(&profile) {
            Ok(request) => {
                requests.push(("amiberry".to_string(), profile.profile_id.clone(), request));
                (true, FirmwareReadiness::NotRequired)
            }
            Err(AmiberryAdfRefusal::KickstartNotReady(_)) => (true, FirmwareReadiness::Missing),
            Err(refusal) => {
                refusals.push(AmiberryRefused {
                    profile_id: profile.profile_id.clone(),
                    reason: refusal.reason(),
                    about_game_file: refusal.is_about_the_game_file(),
                });
                (false, FirmwareReadiness::NotRequired)
            }
        };
        profiles.push(StandaloneProfileInput {
            adapter_id: "amiberry",
            profile_id: profile.profile_id.clone(),
            profile_path: Some(profile.configuration_root.clone()),
            eligible,
            firmware,
        });
    }
    (profiles, requests, refusals)
}

/// An existing Amiberry installation with a program: a native executable,
/// or the installed Flatpak for the Flatpak's own settings folder.
#[cfg(target_os = "linux")]
fn is_usable_amiberry(
    profile: &archivefs_core::patch_manager::AmigaProfile,
    roots: &AmigaProfileDiscoveryRoots,
) -> bool {
    profile.emulator == AmigaEmulatorKind::Amiberry
        && profile.eligible
        && archivefs_core::launch::amiberry_adf_program_present(profile, roots)
}

/// Whether "Try anyway" as `system` can offer native Amiberry for this file:
/// an ADF, tried as the Amiga, with an Amiberry installation that has a
/// program (owner batch #753: the promised "Try anyway" must not depend on a
/// RetroArch core). The installation answer is reused for a few seconds.
pub(crate) fn has_route(path: &Path, system: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::sync::Mutex;
        static INSTALLED: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
        if system != "Amiga" || !is_amiga_adf(path, None) {
            return false;
        }
        let Ok(mut known) = INSTALLED.lock() else {
            return false;
        };
        if let Some((at, answer)) = *known
            && at.elapsed() < Duration::from_secs(5)
        {
            return answer;
        }
        let answer = AmigaProfileDiscoveryRoots::from_environment().is_some_and(|roots| {
            discover_amiga_profiles(&roots)
                .profiles
                .iter()
                .any(|profile| is_usable_amiberry(profile, &roots))
        });
        *known = Some((Instant::now(), answer));
        answer
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (path, system);
        false
    }
}

/// Amiberry for "Try anyway" on an ADF with no catalogue identity: offered
/// only once the unverified lane has settled the file as Amiga under its own
/// `unverified:` key (the person confirmed the system), bound to that key,
/// and re-derived by core at the click. Worked out off this thread (in place
/// on this computer's own disks) and reused briefly for the same unchanged
/// file; `None` until it is known. Never launch authority.
#[cfg(target_os = "linux")]
pub(crate) fn unverified_amiberry_inputs(adf: &Path, game_key: &str) -> Option<AmiberryOffers> {
    let roots = AmigaProfileDiscoveryRoots::from_environment()?;
    unverified_amiberry_inputs_in(adf, game_key, &roots)
}

/// [`unverified_amiberry_inputs`] for given discovery roots.
#[cfg(target_os = "linux")]
pub(crate) fn unverified_amiberry_inputs_in(
    adf: &Path,
    game_key: &str,
    roots: &AmigaProfileDiscoveryRoots,
) -> Option<AmiberryOffers> {
    if !is_amiga_adf(adf, None)
        || !archivefs_core::launch::unverified_media::is_unverified_key(game_key)
    {
        return None;
    }
    let also = crate::storage_gate::also(&(game_key, format!("{roots:?}")));
    let (game_key, roots) = (game_key.to_string(), roots.clone());
    (*crate::storage_gate::looked_for("amiberry-trial", adf, also, IDENTITY_REUSE, move |adf| {
        unverified_amiberry_offers(adf, &game_key, &roots)
    })?)
    .clone()
}

/// [`unverified_amiberry_inputs`] for given discovery roots, uncached.
#[cfg(target_os = "linux")]
pub(crate) fn unverified_amiberry_offers(
    adf: &Path,
    game_key: &str,
    roots: &AmigaProfileDiscoveryRoots,
) -> Option<AmiberryOffers> {
    let offers = amiberry_offers(roots, |profile| {
        build_unverified_amiberry_adf_request(adf, game_key, profile, roots)
    });
    (!offers.0.is_empty()).then_some(offers)
}

/// FS-UAE as a per-game alternative to RetroArch PUAE for a zipped Amiga
/// IPF disk set (owner decision 2026-12-02). Offered only once the
/// unverified lane has settled the game as Amiga under its own content key,
/// and only for a ZIP whose disks name the Amiga. Profile discovery and the
/// plugin check are reused briefly for the same unchanged ZIP; core
/// re-checks everything at click time.
pub(crate) fn ipf_zip_inputs(zip: &Path, game_key: &str) -> Option<IpfZipLaunchInputs> {
    if !zip
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
        || !archivefs_core::launch::unverified_media::is_unverified_key(game_key)
    {
        return None;
    }
    // Every disk in the ZIP must name the Amiga in its own IPF header. Read
    // once for an unchanged ZIP, by the child reader unless the ZIP is on
    // this computer's own disks; nothing is offered until it is known.
    if !crate::storage_gate::job_says_yes("ipf-zip", &["Amiga"], zip)? {
        return None;
    }
    let now = stamp(&[zip]);
    IPF_ZIP.with(|cache| {
        if let Some((cached, key, at_stamp, at, inputs)) = cache.borrow().as_ref()
            && cached == zip
            && key == game_key
            && *at_stamp == now
            && at.elapsed() < IDENTITY_REUSE
        {
            return inputs.clone();
        }
        let inputs = fresh_ipf_zip_inputs(zip, game_key);
        *cache.borrow_mut() = Some((
            zip.to_path_buf(),
            game_key.to_string(),
            now,
            Instant::now(),
            inputs.clone(),
        ));
        inputs
    })
}

fn fresh_ipf_zip_inputs(zip: &Path, game_key: &str) -> Option<IpfZipLaunchInputs> {
    // That every disk in the ZIP names the Amiga was asked by the caller.
    let roots = AmigaProfileDiscoveryRoots::from_environment()?;
    let states_root = archivefs_core::launch::fsuae_ipf_zip::default_states_root()?;
    let inputs = collect(
        CanonicalIdentityStatus::Resolved(archivefs_core::launch::ResolvedIdentity {
            platform_id: "Amiga".into(),
            game_key: game_key.into(),
        }),
        &roots,
        |profile| {
            archivefs_core::launch::fsuae_ipf_zip::build_fsuae_ipf_zip_request(
                zip,
                game_key,
                profile,
                &roots,
                states_root.clone(),
            )
        },
    );
    (!inputs.profiles.is_empty()).then_some(inputs)
}

fn collect<R, E>(
    status: CanonicalIdentityStatus,
    roots: &AmigaProfileDiscoveryRoots,
    build: impl Fn(&archivefs_core::patch_manager::AmigaProfile) -> Result<R, E>,
) -> AdfLaunchInputs<R> {
    let mut profiles = Vec::new();
    let mut requests = Vec::new();
    for profile in discover_amiga_profiles(roots).profiles {
        if profile.emulator != AmigaEmulatorKind::FsUae {
            continue;
        }
        let profile_facts = archivefs_core::amiga_game_readiness::profile_facts(&profile);
        let (eligible, firmware) = match fsuae_adf_profile_refusal(&profile, &profile_facts) {
            // A missing Kickstart is a firmware step, not a broken emulator.
            Some(FsUaeAdfLaunchError::KickstartNotReady(_)) => (true, FirmwareReadiness::Missing),
            Some(_) => (false, FirmwareReadiness::NotRequired),
            None => match build(&profile) {
                Ok(request) => {
                    requests.push(("fsuae".to_string(), profile.profile_id.clone(), request));
                    (true, FirmwareReadiness::NotRequired)
                }
                Err(_) => (false, FirmwareReadiness::NotRequired),
            },
        };
        profiles.push(StandaloneProfileInput {
            adapter_id: "fsuae",
            profile_id: profile.profile_id.clone(),
            profile_path: profile.global_config_path.clone(),
            eligible,
            firmware,
        });
    }
    AdfLaunchInputs {
        identity: status,
        profiles,
        requests,
        #[cfg(target_os = "linux")]
        amiberry: Vec::new(),
        #[cfg(target_os = "linux")]
        amiberry_refusals: Vec::new(),
    }
}

#[cfg(test)]
#[path = "amiga_adf_tests.rs"]
mod tests;

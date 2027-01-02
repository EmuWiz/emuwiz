//! One answer to "can EmuWiz launch this installation?", shared by Doctor
//! and the launcher.
//!
//! The answer is not a separate guess: it is produced by running the same
//! profile discovery and launch-binding resolution that the launch layer
//! itself uses (`resolve_*_native_launch_binding`). An installation that a
//! binding resolves to is launchable; one that is detected but that no
//! binding resolves to is reported as detected-but-not-launchable with the
//! first blocker, never as "Ready" and never as "not installed".

use std::path::{Path, PathBuf};

use crate::emulator_lifecycle::ExactBinding;
use crate::launch::installation::{InstallationKind, LaunchInstallation};
use crate::launch::installation_known::{
    DOLPHIN, DUCKSTATION, FLYCAST, FOLDER_PROGRAMS, KnownEmulator, KnownInstallRoots, LISTED_ONLY,
    LOOSE_PROGRAMS, MELONDS, PCSX2, PPSSPP, RPCS3, discover_appimages, discover_folder_program,
    discover_loose_program,
};
use crate::patch_manager::{
    DolphinLocalDiscoveryRoots, DuckStationProfileDiscoveryRoots, MelonDsProfileDiscoveryRoots,
    Pcsx2ProfileDiscoveryRoots, PpssppProfileDiscoveryRoots, Rpcs3ProfileDiscoveryRoots,
    discover_dolphin_local_profiles, discover_duckstation_profiles, discover_melonds_profiles,
    discover_pcsx2_profiles, discover_ppsspp_profiles, discover_rpcs3_profiles,
    resolve_dolphin_each_copy, resolve_dolphin_native_launch_binding,
    resolve_duckstation_native_launch_binding, resolve_melonds_native_launch_binding,
    resolve_pcsx2_native_launch_binding, resolve_ppsspp_native_launch_binding,
    resolve_rpcs3_each_copy, resolve_rpcs3_native_launch_binding,
};

/// Whether an installation can be launched by EmuWiz.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LaunchSupport {
    Launchable {
        kind: InstallationKind,
    },
    /// Detected, but no launch binding resolves to it.
    NotLaunchableYet {
        reason: String,
    },
    /// An AppImage EmuWiz found by itself. EmuWiz never starts a program it
    /// found on its own beside someone else's settings folder: the user
    /// confirms it once with "Use this installation", which is exactly the
    /// caller-confirmed executable the launch binding accepts.
    AwaitingConfirmation {
        path: PathBuf,
    },
    /// This emulator's launch adapter does not report installation support.
    NotAssessed,
}

impl LaunchSupport {
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Launchable { kind } => format!("Ready to launch ({})", kind_label(*kind)),
            Self::NotLaunchableYet { reason } => {
                format!("Installed, but this installation type is not launchable yet: {reason}")
            }
            Self::AwaitingConfirmation { path } => format!(
                "Found at {}, but not confirmed yet. Choose \"Use this installation\" to confirm it; Play stays off until you do.",
                path.display()
            ),
            Self::NotAssessed => "Launch support not assessed for this emulator".into(),
        }
    }
}

#[must_use]
pub fn kind_label(kind: InstallationKind) -> &'static str {
    match kind {
        InstallationKind::Native => "native",
        InstallationKind::AppImage => "AppImage",
        InstallationKind::Flatpak => "Flatpak",
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KnownAppImage {
    pub emulator_id: &'static str,
    pub path: PathBuf,
    pub portable_marker: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ResolvedBinding {
    emulator_id: &'static str,
    executable: PathBuf,
    installation: LaunchInstallation,
}

/// Facts gathered once from the real profile/binding resolution.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LaunchAssessment {
    pub appimages: Vec<KnownAppImage>,
    resolved: Vec<ResolvedBinding>,
    blockers: Vec<(&'static str, String)>,
    assessed: Vec<&'static str>,
}

impl LaunchAssessment {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.assessed.is_empty()
    }

    /// Support for one detected installation of `emulator_id`.
    #[must_use]
    pub fn support_for(&self, emulator_id: &str, binding: &ExactBinding) -> LaunchSupport {
        let chosen = crate::emulator_install_choice::chosen_program(emulator_id);
        self.support_for_chosen(emulator_id, binding, chosen.as_deref())
    }

    /// [`Self::support_for`] with the program the player chose given, so the
    /// answer does not depend on the saved choices (tests, and callers that
    /// already read them).
    #[must_use]
    pub fn support_for_chosen(
        &self,
        emulator_id: &str,
        binding: &ExactBinding,
        chosen: Option<&std::path::Path>,
    ) -> LaunchSupport {
        if !self
            .assessed
            .iter()
            .any(|id| id.eq_ignore_ascii_case(emulator_id))
        {
            return LaunchSupport::NotAssessed;
        }
        let matches = |resolved: &&ResolvedBinding| {
            resolved.emulator_id.eq_ignore_ascii_case(emulator_id)
                && match binding {
                    ExactBinding::FlatpakApp { app_id } => matches!(
                        &resolved.installation,
                        LaunchInstallation::Flatpak { app_id: id } if id == app_id
                    ),
                    ExactBinding::NativeExecutable { path }
                    | ExactBinding::PortableExecutable { path }
                    | ExactBinding::UnknownExternal { path } => {
                        !matches!(resolved.installation, LaunchInstallation::Flatpak { .. })
                            && &resolved.executable == path
                    }
                    ExactBinding::ManagedInstall {
                        executable_path, ..
                    } => &resolved.executable == executable_path,
                }
        };
        // The chosen copy may be a link; what is bound is its real program.
        let behind_chosen_link = |resolved: &&ResolvedBinding| {
            resolved.emulator_id.eq_ignore_ascii_case(emulator_id)
                && !matches!(resolved.installation, LaunchInstallation::Flatpak { .. })
                && crate::emulator_install_choice::Choice::for_binding(binding)
                    .and_then(|choice| choice.path().map(std::path::Path::to_path_buf))
                    .is_some_and(|path| {
                        chosen == Some(path.as_path())
                            && crate::emulator_install_choice::starts_chosen(
                                &path,
                                &resolved.executable,
                            )
                    })
        };
        if let Some(found) = (self.resolved.iter().find(matches))
            .or_else(|| self.resolved.iter().find(behind_chosen_link))
        {
            return LaunchSupport::Launchable {
                kind: found.installation.kind(),
            };
        }
        // Only where the confirmation is proven to bind: PPSSPP's launch
        // binding accepts a caller-confirmed executable for a settings
        // folder in the normal config location (see the regression test).
        if emulator_id.eq_ignore_ascii_case(PPSSPP.id)
            && let ExactBinding::NativeExecutable { path }
            | ExactBinding::PortableExecutable { path }
            | ExactBinding::UnknownExternal { path } = binding
            && self.appimages.iter().any(|known| {
                known.emulator_id.eq_ignore_ascii_case(emulator_id) && &known.path == path
            })
            // A program the player already chose is never told to "choose it":
            // when it still does not launch, the real blocker is said instead.
            && !chosen.is_some_and(|c| crate::emulator_install_choice::same_program(c, path))
        {
            return LaunchSupport::AwaitingConfirmation { path: path.clone() };
        }
        let first = self
            .blockers
            .iter()
            .find(|(id, _)| id.eq_ignore_ascii_case(emulator_id))
            .map(|(_, detail)| detail.as_str())
            .unwrap_or(NEEDS_FIRST_START);
        LaunchSupport::NotLaunchableYet {
            reason: first.to_string(),
        }
    }

    fn add_resolved(
        &mut self,
        emulator_id: &'static str,
        executable: PathBuf,
        installation: LaunchInstallation,
    ) {
        self.resolved.push(ResolvedBinding {
            emulator_id,
            executable,
            installation,
        });
    }

    fn add_blocker(&mut self, emulator_id: &'static str, detail: String) {
        if self.blockers.len() < 32 {
            self.blockers.push((emulator_id, detail));
        }
    }
}

/// Why a copy that was never opened cannot start games yet. A page that shows
/// this reason can offer to open the copy.
pub const NEEDS_FIRST_START: &str =
    "no usable settings folder was found for it yet; start the emulator once so it creates one";

/// Every root the assessment needs. Built from the environment in
/// production and from a temp directory in tests.
pub struct AssessmentRoots {
    pub known: KnownInstallRoots,
    pub pcsx2: Pcsx2ProfileDiscoveryRoots,
    pub duckstation: DuckStationProfileDiscoveryRoots,
    pub ppsspp: PpssppProfileDiscoveryRoots,
    pub melonds: MelonDsProfileDiscoveryRoots,
    pub dolphin: DolphinLocalDiscoveryRoots,
    pub rpcs3: Rpcs3ProfileDiscoveryRoots,
}

impl AssessmentRoots {
    #[must_use]
    pub fn from_environment() -> Option<Self> {
        Some(Self {
            known: KnownInstallRoots::from_environment()?,
            pcsx2: Pcsx2ProfileDiscoveryRoots::from_environment().ok()?,
            duckstation: DuckStationProfileDiscoveryRoots::from_environment().ok()?,
            ppsspp: PpssppProfileDiscoveryRoots::from_environment().ok()?,
            melonds: MelonDsProfileDiscoveryRoots::from_environment().ok()?,
            // Emulator Setup judges every copy, chosen or not.
            dolphin: DolphinLocalDiscoveryRoots {
                follow_choice: false,
                ..DolphinLocalDiscoveryRoots::from_environment().ok()?
            },
            rpcs3: Rpcs3ProfileDiscoveryRoots::from_environment().ok()?,
        })
    }
}

/// Runs the real discovery and binding resolution for the emulators whose
/// launch adapters understand Native, AppImage and Flatpak installations.
/// Filesystem reads only; nothing is executed or written.
#[must_use]
pub fn assess_from_environment() -> LaunchAssessment {
    assess_from_environment_with_confirmed(&[])
}

/// [`assess_from_environment`], where `confirmed_ppsspp` are the PPSSPP
/// executables the player already chose with "Use this installation". They
/// enter discovery as caller-confirmed explicit executables, so the same
/// binding validation runs on them and a confirmed installation is
/// `Launchable` rather than still awaiting confirmation.
#[must_use]
pub fn assess_from_environment_with_confirmed(confirmed_ppsspp: &[PathBuf]) -> LaunchAssessment {
    AssessmentRoots::from_environment()
        .map(|mut roots| {
            roots
                .ppsspp
                .explicit_executables
                .extend(confirmed_ppsspp.iter().cloned());
            // A chosen PPSSPP with its own settings has its own folders; every
            // other copy is judged by the ordinary ones, or the way back to a
            // Flatpak or system PPSSPP would be closed.
            let chosen = crate::emulator_install_choice::chosen_program(PPSSPP.id);
            let own = crate::managed_emulator_install::beside::separate_profile_roots("ppsspp")
                .and(chosen)
                .zip(PpssppProfileDiscoveryRoots::ordinary_from_environment().ok());
            let mut assessment = match own {
                Some((program, ordinary)) => {
                    assess_with_own_settings_chosen(&mut roots, ordinary, &program)
                }
                None => assess(&roots),
            };
            add_chosen_programs(
                &mut assessment.appimages,
                crate::emulator_install_choice::chosen_program,
            );
            assessment
        })
        .unwrap_or_default()
}

/// [`assess`] while the chosen PPSSPP (`program`) has its own settings, so
/// `roots.ppsspp` names its folders: it is judged by those alone, and every
/// other copy by the `ordinary` ones.
fn assess_with_own_settings_chosen(
    roots: &mut AssessmentRoots,
    ordinary: PpssppProfileDiscoveryRoots,
    program: &Path,
) -> LaunchAssessment {
    let mut own = std::mem::replace(&mut roots.ppsspp, ordinary);
    roots.ppsspp.explicit_executables = std::mem::take(&mut own.explicit_executables);
    roots
        .ppsspp
        .explicit_executables
        .retain(|path| !crate::emulator_install_choice::same_program(path, program));
    let mut out = assess(roots);
    own.explicit_executables = vec![program.to_path_buf()];
    // Only this one program: nothing else found belongs to these settings.
    own.path_override = Some(Vec::new());
    crate::emulator_install_choice::without_choice(|| assess_ppsspp(&mut out, &own));
    out
}

/// The emulators a program can be chosen for in Emulator Setup, by the id
/// Emulator Setup lists them under.
const CHOSEN_PROGRAM_EMULATORS: &[&str] = &[
    "Amiberry",
    "Atari800",
    "Azahar",
    "Caprice32",
    "Cemu",
    "DeSmuME",
    "Dolphin",
    "DuckStation",
    "FS-UAE",
    "Flycast",
    "Hatari",
    "MAME",
    "melonDS",
    "Mesen",
    "mGBA",
    "openMSX",
    "PCSX2",
    "PPSSPP",
    "RMG",
    "RPCS3",
    "SameBoy",
    "shadPS4",
    "Snes9x",
    "Stella",
    "VICE",
    "Vita3K",
    "xemu",
    "Xenia",
];

/// A program chosen in Emulator Setup that no known place holds (Browse to
/// an unusual folder) is still one of that emulator's copies: Play starts
/// it, so Emulator Setup lists it as the chosen copy instead of calling the
/// choice "no longer found". Only an existing file is added; a chosen
/// program that has really gone stays gone.
pub fn add_chosen_programs(
    appimages: &mut Vec<KnownAppImage>,
    chosen: impl Fn(&str) -> Option<PathBuf>,
) {
    for &emulator_id in CHOSEN_PROGRAM_EMULATORS {
        let Some(path) = chosen(emulator_id) else {
            continue;
        };
        if !std::fs::metadata(&path).is_ok_and(|meta| {
            #[cfg(unix)]
            let runnable = {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode() & 0o111 != 0
            };
            #[cfg(not(unix))]
            let runnable = true;
            meta.is_file() && runnable
        }) {
            continue;
        }
        if appimages
            .iter()
            .any(|known| known.emulator_id.eq_ignore_ascii_case(emulator_id) && known.path == path)
        {
            continue;
        }
        // Only a marker the emulator itself is known to read beside this
        // program (its `installation_known` entry); anything else could
        // name a folder the emulator never uses, so it stays ordinary.
        let portable_marker = super::installation_known::known_emulator(emulator_id)
            .and_then(|known| super::installation_known::portable_marker_beside(known, &path));
        appimages.push(KnownAppImage {
            emulator_id,
            path,
            portable_marker,
        });
    }
}

/// Every AppImage, portable folder program and loose program the launch
/// resolver knows how to find under the player's home. Filesystem reads only.
#[must_use]
pub fn discover_known_programs(known: &KnownInstallRoots) -> Vec<KnownAppImage> {
    let mut found: Vec<KnownAppImage> = Vec::new();
    for def in [
        &PCSX2,
        &DUCKSTATION,
        &PPSSPP,
        &MELONDS,
        &DOLPHIN,
        &RPCS3,
        &FLYCAST,
    ] {
        found.extend(appimages_of(def, known));
    }
    for (id, folder, program) in FOLDER_PROGRAMS {
        if let Some(path) = discover_folder_program(folder, program, known) {
            found.push(KnownAppImage {
                emulator_id: id,
                path,
                portable_marker: None,
            });
        }
    }
    for (id, file) in LOOSE_PROGRAMS {
        if let Some(path) = discover_loose_program(file, known) {
            found.push(KnownAppImage {
                emulator_id: id,
                path,
                portable_marker: None,
            });
        }
    }
    for def in LISTED_ONLY {
        found.extend(appimages_of(def, known));
    }
    found
}

#[must_use]
pub fn assess(roots: &AssessmentRoots) -> LaunchAssessment {
    // Every copy is checked as it is, not through the player's saved choice
    // (which Play alone follows), so another copy can always be chosen.
    crate::emulator_install_choice::without_choice(|| assess_every_copy(roots))
}

/// The copies that can start `profile`. Two copies for one settings folder are
/// a question for Play, never a reason for Emulator Setup to offer neither:
/// each is then judged by itself, through the whole binding. The error is the
/// one for the profile as a whole.
fn each_copy<P: Clone, C: Clone, B, E>(
    profile: &P,
    copies: &[C],
    only: impl Fn(&mut P, C),
    resolve: impl Fn(&P) -> Result<B, E>,
) -> Result<Vec<B>, E> {
    let error = match resolve(profile) {
        Ok(binding) => return Ok(vec![binding]),
        Err(error) => error,
    };
    let found: Vec<B> = copies
        .iter()
        .filter_map(|copy| {
            let mut one = profile.clone();
            only(&mut one, copy.clone());
            resolve(&one).ok()
        })
        .collect();
    if found.is_empty() {
        Err(error)
    } else {
        Ok(found)
    }
}

fn assess_ppsspp(out: &mut LaunchAssessment, roots: &PpssppProfileDiscoveryRoots) {
    for profile in discover_ppsspp_profiles(roots)
        .profiles
        .iter()
        .filter(|p| p.eligible)
    {
        match each_copy(
            profile,
            &profile.executable_candidates,
            |one, copy| one.executable_candidates = vec![copy],
            resolve_ppsspp_native_launch_binding,
        ) {
            Ok(copies) => {
                for binding in copies {
                    out.add_resolved(PPSSPP.id, binding.executable, binding.installation);
                }
            }
            Err(e) => out.add_blocker(PPSSPP.id, format!("{}: {}", e.detail, profile.provenance)),
        }
    }
}

fn assess_every_copy(roots: &AssessmentRoots) -> LaunchAssessment {
    let mut out = LaunchAssessment {
        appimages: discover_known_programs(&roots.known),
        ..LaunchAssessment::default()
    };
    if let Ok(discovery) = discover_pcsx2_profiles(&roots.pcsx2) {
        out.assessed.push(PCSX2.id);
        for profile in discovery.profiles.iter().filter(|p| p.eligible) {
            match each_copy(
                profile,
                &profile.executable_candidates,
                |one, copy| one.executable_candidates = vec![copy],
                |one| resolve_pcsx2_native_launch_binding(one, &roots.pcsx2),
            ) {
                Ok(copies) => {
                    for binding in copies {
                        out.add_resolved(PCSX2.id, binding.executable, binding.installation);
                    }
                }
                Err(e) => {
                    out.add_blocker(PCSX2.id, format!("{}: {}", e.detail, profile.provenance))
                }
            }
        }
    }
    out.assessed.push(DUCKSTATION.id);
    for profile in discover_duckstation_profiles(&roots.duckstation)
        .profiles
        .iter()
        .filter(|p| p.eligible)
    {
        match each_copy(
            profile,
            &profile.executable_candidates,
            |one, copy| one.executable_candidates = vec![copy],
            |one| resolve_duckstation_native_launch_binding(one, &roots.duckstation),
        ) {
            Ok(copies) => {
                for binding in copies {
                    out.add_resolved(DUCKSTATION.id, binding.executable, binding.installation);
                }
            }
            Err(e) => out.add_blocker(
                DUCKSTATION.id,
                format!("{}: {}", e.detail, profile.provenance),
            ),
        }
    }
    out.assessed.push(PPSSPP.id);
    assess_ppsspp(&mut out, &roots.ppsspp);
    out.assessed.push(MELONDS.id);
    for profile in discover_melonds_profiles(&roots.melonds)
        .profiles
        .iter()
        .filter(|p| p.eligible)
    {
        match each_copy(
            profile,
            &profile.executable_candidates,
            |one, copy| one.executable_candidates = vec![copy],
            resolve_melonds_native_launch_binding,
        ) {
            Ok(copies) => {
                for binding in copies {
                    out.add_resolved(MELONDS.id, binding.executable, binding.installation);
                }
            }
            Err(e) => out.add_blocker(MELONDS.id, e.detail),
        }
    }
    out.assessed.push(DOLPHIN.id);
    let dolphin = discover_dolphin_local_profiles(&roots.dolphin);
    for profile in dolphin.profiles {
        if !profile.eligible {
            out.add_blocker(
                DOLPHIN.id,
                profile
                    .blocker
                    .unwrap_or_else(|| "profile is not launchable".into()),
            );
            continue;
        }
        // Each copy on its own, as for RPCS3: with several AppImages (or two
        // programs for one folder) every one can be chosen, not only the
        // first by name.
        let copies = resolve_dolphin_each_copy(&profile, &roots.dolphin);
        if copies.is_empty()
            && let Err(error) = resolve_dolphin_native_launch_binding(&profile, &roots.dolphin)
        {
            out.add_blocker(DOLPHIN.id, error.detail);
        }
        for binding in copies {
            out.add_resolved(DOLPHIN.id, binding.executable, binding.installation);
        }
    }
    out.assessed.push(RPCS3.id);
    let rpcs3 = discover_rpcs3_profiles(&roots.rpcs3);
    for profile in rpcs3.profiles {
        if !profile.eligible {
            out.add_blocker(
                RPCS3.id,
                profile
                    .blockers
                    .first()
                    .map(|blocker| blocker.detail.clone())
                    .unwrap_or_else(|| "profile is not launchable".into()),
            );
            continue;
        }
        // Each copy on its own: two native copies are a question for Play,
        // never a reason to offer neither in Setup.
        let copies = resolve_rpcs3_each_copy(&profile);
        if copies.is_empty()
            && let Err(error) = resolve_rpcs3_native_launch_binding(&profile)
        {
            out.add_blocker(RPCS3.id, error.detail);
        }
        for binding in copies {
            out.add_resolved(RPCS3.id, binding.executable, binding.installation);
        }
    }
    out
}

fn appimages_of(def: &'static KnownEmulator, known: &KnownInstallRoots) -> Vec<KnownAppImage> {
    discover_appimages(def, known)
        .into_iter()
        .map(|found| KnownAppImage {
            emulator_id: def.id,
            path: found.path,
            portable_marker: found.portable_marker,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// Emulator Setup checks every copy as it is: after choosing one copy
    /// (or when the chosen one has gone) the other can still be chosen.
    #[cfg(unix)]
    #[test]
    fn every_copy_stays_choosable_whatever_is_chosen() {
        use crate::emulator_install_choice::{Choice, set_in_memory_for_test, test_guard};
        use std::os::unix::fs::PermissionsExt;

        let _guard = test_guard();
        let Some(mut roots) = AssessmentRoots::from_environment() else {
            return;
        };
        let folder = tempfile::TempDir::new().unwrap();
        let root = folder.path();
        for profile in ["config/PCSX2", "home/.var/app/net.pcsx2.PCSX2/config/PCSX2"] {
            std::fs::create_dir_all(root.join(profile).join("inis")).unwrap();
        }
        let metadata = root.join("data/flatpak/app/net.pcsx2.PCSX2/current/active/metadata");
        std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        std::fs::write(&metadata, b"[Application]\nname=net.pcsx2.PCSX2\n").unwrap();
        let native = root.join("bin/pcsx2-qt");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        for program in [native.clone(), root.join("bin/flatpak")] {
            std::fs::write(&program, b"not executed").unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        roots.pcsx2 = Pcsx2ProfileDiscoveryRoots {
            home: root.join("home"),
            xdg_config_home: root.join("config"),
            xdg_data_home: root.join("data"),
            documents_home: root.join("home/Documents"),
            flatpak_system_root: root.join("system-flatpak"),
            appimage_directory: None,
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            path_override: Some(vec![root.join("bin")]),
        };
        roots.known = KnownInstallRoots {
            home: root.join("home"),
            user_data: root.join("data"),
            system_data: root.join("system-flatpak"),
            path_dirs: vec![root.join("bin")],
        };
        let flatpak = ExactBinding::FlatpakApp {
            app_id: "net.pcsx2.PCSX2".into(),
        };
        let program = ExactBinding::NativeExecutable {
            path: native.clone(),
        };
        let launchable =
            |support: LaunchSupport| matches!(support, LaunchSupport::Launchable { .. });
        let mut results = Vec::new();
        for choice in [
            Choice::Flatpak {
                app_id: "net.pcsx2.PCSX2".into(),
            },
            Choice::Path {
                path: native.clone(),
            },
            Choice::Path {
                path: root.join("gone/pcsx2-qt"),
            },
        ] {
            set_in_memory_for_test("PCSX2", Some(choice.clone()));
            let assessment = assess(&roots);
            results.push((
                choice,
                launchable(assessment.support_for("PCSX2", &flatpak)),
                launchable(assessment.support_for("PCSX2", &program)),
            ));
        }
        set_in_memory_for_test("PCSX2", None);
        for (choice, flatpak_ok, program_ok) in results {
            assert!(
                flatpak_ok && program_ok,
                "{choice:?}: {flatpak_ok} {program_ok}"
            );
        }
    }

    /// Two copies of PCSX2 beside one settings folder: Play asks which one,
    /// so Emulator Setup offers both; a program that is no longer runnable
    /// is not offered.
    #[cfg(unix)]
    #[test]
    fn two_copies_for_one_settings_folder_can_both_be_chosen() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = crate::emulator_install_choice::test_guard();
        let Some(mut roots) = AssessmentRoots::from_environment() else {
            return;
        };
        let folder = tempfile::TempDir::new().unwrap();
        let root = folder.path();
        std::fs::create_dir_all(root.join("config/PCSX2/inis")).unwrap();
        std::fs::create_dir_all(root.join("apps")).unwrap();
        let copies: Vec<PathBuf> = ["v2.2.0", "v2.4.0", "v2.6.0"]
            .iter()
            .map(|version| root.join(format!("apps/pcsx2-{version}.AppImage")))
            .collect();
        for (program, mode) in copies.iter().zip([0o755, 0o755, 0o644]) {
            std::fs::write(program, b"not executed").unwrap();
            std::fs::set_permissions(program, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        roots.pcsx2 = Pcsx2ProfileDiscoveryRoots {
            home: root.join("home"),
            xdg_config_home: root.join("config"),
            xdg_data_home: root.join("data"),
            documents_home: root.join("home/Documents"),
            flatpak_system_root: root.join("system-flatpak"),
            appimage_directory: None,
            portable_configuration_roots: Vec::new(),
            explicit_executables: copies.clone(),
            path_override: Some(Vec::new()),
        };
        roots.known = KnownInstallRoots {
            home: root.join("home"),
            user_data: root.join("data"),
            system_data: root.join("system-flatpak"),
            path_dirs: Vec::new(),
        };
        let assessment = assess(&roots);
        let offered: Vec<bool> = copies
            .iter()
            .map(|path| {
                let binding = ExactBinding::NativeExecutable { path: path.clone() };
                let support = assessment.support_for_chosen("PCSX2", &binding, None);
                matches!(support, LaunchSupport::Launchable { .. })
            })
            .collect();
        assert_eq!(offered, [true, true, false], "{assessment:?}");
    }

    /// While a second PPSSPP with its own settings is chosen, the Flatpak one
    /// keeps its settings in the ordinary folders and can be chosen again.
    #[cfg(unix)]
    #[test]
    fn a_flatpak_ppsspp_can_be_chosen_again_while_a_copy_with_its_own_settings_is_chosen() {
        use crate::emulator_install_choice::{set_in_memory_for_test, test_guard};
        use std::os::unix::fs::PermissionsExt;

        let _guard = test_guard();
        set_in_memory_for_test("PPSSPP", None);
        let Some(mut roots) = AssessmentRoots::from_environment() else {
            panic!("no roots");
        };
        let folder = tempfile::TempDir::new().unwrap();
        let root = folder.path();
        let home = root.join("home");
        let own_home = root.join("own");
        for settings in [
            home.join(".var/app/org.ppsspp.PPSSPP/config/ppsspp"),
            own_home.join(".config/ppsspp"),
        ] {
            std::fs::create_dir_all(settings.join("PSP/SYSTEM")).unwrap();
            std::fs::write(settings.join("PSP/SYSTEM/ppsspp.ini"), b"[General]\n").unwrap();
        }
        let user_data = home.join(".local/share");
        let metadata = user_data.join("flatpak/app/org.ppsspp.PPSSPP/current/active/metadata");
        std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        std::fs::write(&metadata, b"[Application]\nname=org.ppsspp.PPSSPP\n").unwrap();
        let second = root.join("installs/second/PPSSPP.AppImage");
        for program in [second.clone(), root.join("bin/flatpak")] {
            std::fs::create_dir_all(program.parent().unwrap()).unwrap();
            std::fs::write(&program, b"not executed").unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let in_home = |home: &Path| PpssppProfileDiscoveryRoots {
            home: home.to_path_buf(),
            xdg_config_home: home.join(".config"),
            xdg_data_home: home.join(".local/share"),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: vec![second.clone()],
            known_version_outputs: Default::default(),
            appimage_directory: None,
            path_override: Some(vec![root.join("bin")]),
        };
        roots.known = KnownInstallRoots {
            home: home.clone(),
            user_data,
            system_data: root.join("system"),
            path_dirs: vec![root.join("bin")],
        };
        roots.ppsspp = in_home(&own_home);
        let flatpak = ExactBinding::FlatpakApp {
            app_id: "org.ppsspp.PPSSPP".into(),
        };
        let second_binding = ExactBinding::NativeExecutable {
            path: second.clone(),
        };
        let launchable = |assessment: &LaunchAssessment, binding: &ExactBinding| {
            matches!(
                assessment.support_for_chosen("PPSSPP", binding, Some(&second)),
                LaunchSupport::Launchable { .. }
            )
        };
        // Judged by the second copy's folders alone, the way back is closed.
        assert!(!launchable(&assess(&roots), &flatpak));

        let both = assess_with_own_settings_chosen(&mut roots, in_home(&home), &second);
        assert!(launchable(&both, &flatpak), "the way back is open");
        assert!(launchable(&both, &second_binding), "the chosen one starts");
    }

    fn binding(path: &str) -> ExactBinding {
        ExactBinding::PortableExecutable {
            path: Path::new(path).to_path_buf(),
        }
    }

    #[test]
    fn an_emulator_that_was_not_assessed_is_never_reported_ready() {
        let assessment = LaunchAssessment::default();
        assert_eq!(
            assessment.support_for("PCSX2", &binding("/a/PCSX2.AppImage")),
            LaunchSupport::NotAssessed
        );
        assert!(assessment.is_empty());
    }

    #[test]
    fn a_resolved_binding_makes_exactly_its_installation_launchable() {
        let mut a = LaunchAssessment::default();
        a.assessed.push("PCSX2");
        a.add_resolved(
            "PCSX2",
            "/a/PCSX2.AppImage".into(),
            LaunchInstallation::AppImage {
                extract_and_run: false,
            },
        );
        a.add_resolved(
            "PCSX2",
            "/usr/bin/flatpak".into(),
            LaunchInstallation::flatpak("net.pcsx2.PCSX2").unwrap(),
        );
        assert_eq!(
            a.support_for("PCSX2", &binding("/a/PCSX2.AppImage")),
            LaunchSupport::Launchable {
                kind: InstallationKind::AppImage
            }
        );
        assert_eq!(
            a.support_for(
                "PCSX2",
                &ExactBinding::FlatpakApp {
                    app_id: "net.pcsx2.PCSX2".into()
                }
            ),
            LaunchSupport::Launchable {
                kind: InstallationKind::Flatpak
            }
        );
        // The flatpak program path alone does not make some other app launchable.
        assert!(matches!(
            a.support_for(
                "PCSX2",
                &ExactBinding::FlatpakApp {
                    app_id: "org.other.App".into()
                }
            ),
            LaunchSupport::NotLaunchableYet { .. }
        ));
    }

    #[test]
    fn a_detected_but_unbound_installation_is_not_launchable_yet_with_a_reason() {
        let mut a = LaunchAssessment::default();
        a.assessed.push("DuckStation");
        a.add_blocker("DuckStation", "no portable marker".into());
        match a.support_for("DuckStation", &binding("/a/DuckStation.AppImage")) {
            LaunchSupport::NotLaunchableYet { reason } => {
                assert!(reason.contains("portable marker"))
            }
            other => panic!("{other:?}"),
        }
        assert!(
            a.support_for("DuckStation", &binding("/a/DuckStation.AppImage"))
                .label()
                .starts_with("Installed, but this installation type is not launchable yet")
        );
    }

    #[test]
    fn a_chosen_appimage_that_still_cannot_launch_gets_the_real_reason_not_choose_it() {
        let mut a = LaunchAssessment::default();
        a.assessed.push("PPSSPP");
        a.add_blocker(
            "PPSSPP",
            "no usable settings folder was found for it".into(),
        );
        a.appimages.push(KnownAppImage {
            emulator_id: "PPSSPP",
            path: "/a/PPSSPP.AppImage".into(),
            portable_marker: None,
        });
        let b = binding("/a/PPSSPP.AppImage");
        // Not chosen: still asked to choose it.
        assert!(matches!(
            a.support_for_chosen("PPSSPP", &b, None),
            LaunchSupport::AwaitingConfirmation { .. }
        ));
        // Chosen: the real reason, never "choose it" again.
        match a.support_for_chosen("PPSSPP", &b, Some(Path::new("/a/PPSSPP.AppImage"))) {
            LaunchSupport::NotLaunchableYet { reason } => {
                assert!(reason.contains("settings folder"), "{reason}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_appimage_found_on_its_own_awaits_confirmation_instead_of_a_dead_end() {
        let mut a = LaunchAssessment::default();
        a.assessed.push("PPSSPP");
        a.add_blocker("PPSSPP", "no native or caller-confirmed executable".into());
        a.appimages.push(KnownAppImage {
            emulator_id: "PPSSPP",
            path: "/a/PPSSPP.AppImage".into(),
            portable_marker: None,
        });
        let support = a.support_for("PPSSPP", &binding("/a/PPSSPP.AppImage"));
        assert!(
            matches!(&support, LaunchSupport::AwaitingConfirmation { path } if path == Path::new("/a/PPSSPP.AppImage")),
            "{support:?}"
        );
        assert!(support.label().contains("Use this installation"));
        // Once confirmed (the binding resolves) it is simply launchable.
        a.add_resolved(
            "PPSSPP",
            "/a/PPSSPP.AppImage".into(),
            LaunchInstallation::AppImage {
                extract_and_run: false,
            },
        );
        assert_eq!(
            a.support_for("PPSSPP", &binding("/a/PPSSPP.AppImage")),
            LaunchSupport::Launchable {
                kind: InstallationKind::AppImage
            }
        );
    }

    /// A program chosen in an unusual folder is listed as that emulator's
    /// copy (so Emulator Setup shows it chosen, not "no longer found"); a
    /// chosen program that has gone is not; one already known is listed once.
    #[test]
    fn a_chosen_program_in_an_unusual_folder_is_one_of_the_copies() {
        let folder = tempfile::TempDir::new().unwrap();
        let unusual = folder.path().join("my emulators");
        std::fs::create_dir_all(&unusual).unwrap();
        let flycast = unusual.join("flycast-x86_64.AppImage");
        std::fs::write(&flycast, b"x").unwrap();
        let pcsx2 = unusual.join("pcsx2-v2.AppImage");
        std::fs::write(&pcsx2, b"x").unwrap();
        // A file that can't be run is not a copy, as for Play.
        let not_runnable = unusual.join("mGBA.AppImage");
        std::fs::write(&not_runnable, b"x").unwrap();
        #[cfg(unix)]
        for program in [&flycast, &pcsx2] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(unusual.join("portable.ini"), b"").unwrap();
        let gone = unusual.join("RMG");
        let known = folder.path().join("Stella");
        std::fs::write(&known, b"x").unwrap();
        let mut appimages = vec![KnownAppImage {
            emulator_id: "Stella",
            path: known.clone(),
            portable_marker: None,
        }];
        add_chosen_programs(&mut appimages, |emulator| match emulator {
            "Flycast" => Some(flycast.clone()),
            "PCSX2" => Some(pcsx2.clone()),
            "RMG" => Some(gone.clone()),
            "Stella" => Some(known.clone()),
            "mGBA" => Some(not_runnable.clone()),
            _ => None,
        });
        let listed = |id: &str| {
            appimages
                .iter()
                .filter(|app| app.emulator_id == id)
                .map(|app| app.path.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(listed("Flycast"), vec![flycast.clone()]);
        assert_eq!(listed("PCSX2"), vec![pcsx2.clone()]);
        assert!(listed("RMG").is_empty(), "{appimages:?}");
        #[cfg(unix)]
        assert!(listed("mGBA").is_empty(), "{appimages:?}");
        assert_eq!(listed("Stella"), vec![known]);
        let marker = appimages
            .iter()
            .find(|app| app.emulator_id == "PCSX2")
            .and_then(|app| app.portable_marker.clone());
        // PCSX2 never reads a marker beside its AppImage, so none is noted.
        assert_eq!(marker, None);
    }

    mod real_machine;
}

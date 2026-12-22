//! The emulators and RetroArch cores that could play one system, with what is
//! actually on the machine, for [`crate::emulator_recommendation::recommend`].
//!
//! Pure: callers pass what the existing background work already found (the
//! lifecycle projections the Emulators page shows and the core names in the
//! RetroArch core folders, kept apart per RetroArch: a core in the Flatpak's
//! folder does not let the system RetroArch play, and the reverse). Nothing here discovers, opens or runs anything, so
//! it is cheap enough to call while drawing a page. Versions are not read or
//! guessed: `needs_update` is true only when the lifecycle already says an
//! update is available.

use std::collections::BTreeSet;

use crate::emulator_coverage::SYSTEM_PREFERENCES;
use crate::emulator_lifecycle::{
    EmulatorLifecycleInstallation, EmulatorLifecycleProjection, ExactBinding, LifecycleState,
    LocalHealth,
};
use crate::emulator_recommendation::Choice;

const RETROARCH: &str = "RetroArch";

/// Core names (`mgba` for `mgba_libretro.so`) per RetroArch installation kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RetroArchCores {
    /// The system or user RetroArch: the distribution core folder and
    /// `~/.config/retroarch/cores`.
    pub native: BTreeSet<String>,
    /// The Flatpak `org.libretro.RetroArch`, in its own sandbox folder.
    pub flatpak: BTreeSet<String>,
}

impl RetroArchCores {
    /// Every core name, whichever RetroArch has it (the older merged view).
    #[must_use]
    pub fn merged(&self) -> BTreeSet<String> {
        self.native.union(&self.flatpak).cloned().collect()
    }

    /// The cores the RetroArch behind `binding` reads, and the other kind's
    /// cores with its plain name.
    fn split(
        &self,
        binding: &ExactBinding,
    ) -> (&BTreeSet<String>, &BTreeSet<String>, &'static str) {
        match binding {
            ExactBinding::FlatpakApp { .. } => {
                (&self.flatpak, &self.native, "the system RetroArch")
            }
            _ => (&self.native, &self.flatpak, "the Flatpak RetroArch"),
        }
    }
}

/// Every candidate for `platform` (the platform name the library stores),
/// best first by the reviewed preference table: standalone emulators, then
/// RetroArch cores. Candidates that are not installed are included with
/// `installed: false`, so a recommendation can offer to install them. Empty
/// when EmuWiz knows no emulator for the system.
#[must_use]
pub fn candidates_for(
    platform: &str,
    lifecycle: &[EmulatorLifecycleProjection],
    retroarch_cores: &RetroArchCores,
) -> Vec<Choice> {
    let Some(row) = SYSTEM_PREFERENCES
        .iter()
        .find(|row| row.system.eq_ignore_ascii_case(platform))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for id in row.standalone {
        let found = usable(lifecycle, id);
        out.push(Choice {
            emulator: found.map_or_else(|| (*id).to_string(), |(p, _)| p.emulator_id.clone()),
            core: None,
            install_id: found.map(|(_, i)| install_id(&i.exact_binding)),
            installed: found.is_some(),
            needs_update: found.is_some_and(|(p, _)| needs_update(p)),
        });
    }
    let retroarch = usable(lifecycle, RETROARCH);
    for core in row.cores {
        // Only the RetroArch EmuWiz would start counts.
        let installed = retroarch
            .is_some_and(|(_, i)| retroarch_cores.split(&i.exact_binding).0.contains(*core));
        out.push(Choice {
            emulator: RETROARCH.to_string(),
            core: Some((*core).to_string()),
            install_id: retroarch.map(|(_, i)| install_id(&i.exact_binding)),
            installed,
            // Core versions are not tracked; RetroArch's own update is not the core's.
            needs_update: false,
        });
    }
    out
}

/// The cores the RetroArch EmuWiz would start can load; empty when no
/// RetroArch is installed.
#[must_use]
pub fn cores_of_used_retroarch(
    lifecycle: &[EmulatorLifecycleProjection],
    retroarch_cores: &RetroArchCores,
) -> BTreeSet<String> {
    usable(lifecycle, RETROARCH)
        .map(|(_, i)| retroarch_cores.split(&i.exact_binding).0.clone())
        .unwrap_or_default()
}

/// When `core` is missing from the RetroArch EmuWiz would start but another
/// installed RetroArch has it, that other RetroArch's plain name, so the
/// player can be told instead of being sent to download it again.
#[must_use]
pub fn core_only_in_other_retroarch(
    lifecycle: &[EmulatorLifecycleProjection],
    retroarch_cores: &RetroArchCores,
    core: &str,
) -> Option<&'static str> {
    let (_, used) = usable(lifecycle, RETROARCH)?;
    let (own, other, name) = retroarch_cores.split(&used.exact_binding);
    let other_installed = lifecycle
        .iter()
        .filter(|p| p.emulator_id.eq_ignore_ascii_case(RETROARCH))
        .flat_map(|p| &p.installations)
        .any(|i| {
            !matches!(
                i.local_health,
                LocalHealth::MissingExecutable | LocalHealth::PermissionsProblem
            ) && matches!(i.exact_binding, ExactBinding::FlatpakApp { .. })
                != matches!(used.exact_binding, ExactBinding::FlatpakApp { .. })
        });
    (!own.contains(core) && other.contains(core) && other_installed).then_some(name)
}

/// The projection for `id` and the installation EmuWiz would use: the
/// selected one, else the first that is present and runnable.
fn usable<'a>(
    lifecycle: &'a [EmulatorLifecycleProjection],
    id: &str,
) -> Option<(
    &'a EmulatorLifecycleProjection,
    &'a EmulatorLifecycleInstallation,
)> {
    let projection = lifecycle
        .iter()
        .find(|p| p.emulator_id.eq_ignore_ascii_case(id))?;
    let runnable = |i: &&EmulatorLifecycleInstallation| {
        !matches!(
            i.local_health,
            LocalHealth::MissingExecutable | LocalHealth::PermissionsProblem
        )
    };
    let installation = projection
        .installations
        .iter()
        .filter(runnable)
        .find(|i| i.selected)
        .or_else(|| projection.installations.iter().find(runnable))?;
    Some((projection, installation))
}

fn needs_update(projection: &EmulatorLifecycleProjection) -> bool {
    projection.state == LifecycleState::InstalledUpdateAvailable
}

/// The Update Centre row key: the executable path, or the Flatpak app id.
fn install_id(binding: &ExactBinding) -> String {
    match binding {
        ExactBinding::NativeExecutable { path }
        | ExactBinding::PortableExecutable { path }
        | ExactBinding::UnknownExternal { path }
        | ExactBinding::ManagedInstall {
            executable_path: path,
            ..
        } => path.display().to_string(),
        ExactBinding::FlatpakApp { app_id } => app_id.clone(),
    }
}

#[cfg(test)]
#[path = "emulator_candidates_tests.rs"]
mod tests;

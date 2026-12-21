//! The emulators and RetroArch cores that could play one system, with what is
//! actually on the machine, for [`crate::emulator_recommendation::recommend`].
//!
//! Pure: callers pass what the existing background work already found (the
//! lifecycle projections the Emulators page shows and the core names in the
//! RetroArch core folders). Nothing here discovers, opens or runs anything, so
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

/// Every candidate for `platform` (the platform name the library stores),
/// best first by the reviewed preference table: standalone emulators, then
/// RetroArch cores. Candidates that are not installed are included with
/// `installed: false`, so a recommendation can offer to install them. Empty
/// when EmuWiz knows no emulator for the system.
#[must_use]
pub fn candidates_for(
    platform: &str,
    lifecycle: &[EmulatorLifecycleProjection],
    retroarch_cores: &BTreeSet<String>,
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
        let installed = retroarch.is_some() && retroarch_cores.contains(*core);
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

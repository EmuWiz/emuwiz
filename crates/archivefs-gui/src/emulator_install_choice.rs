//! GUI side of the shared installation choice (see the core module of the
//! same name): applies the saved choice to the lifecycle projections.

use std::collections::BTreeMap;

use archivefs_core::emulator_lifecycle::EmulatorLifecycleProjection;

pub(crate) use archivefs_core::emulator_install_choice::{
    Choice, all, chosen_program, forget, set, start_fresh_choices, unreadable_choices_file,
};

/// An existing file that can be run (a link to one counts).
fn is_program(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn key(emulator_id: &str) -> String {
    emulator_id.to_ascii_lowercase()
}

/// Marks the installation the player chose as the selected one. A choice that
/// no longer matches any detected installation is reported as stale, never
/// silently replaced by another one.
pub(crate) fn apply(
    projections: &mut [EmulatorLifecycleProjection],
    choices: &BTreeMap<String, Choice>,
) {
    for projection in projections {
        let Some(choice) = choices.get(&key(&projection.emulator_id)) else {
            continue;
        };
        let mut found = None;
        for installation in &mut projection.installations {
            installation.selected = choice.selects(&installation.exact_binding);
            if installation.selected {
                found = Some(installation.exact_binding.clone());
            }
        }
        // A program chosen under a name the scan does not know (xemu-kvm)
        // is still there: listed as itself and selected, never "can no
        // longer be found".
        if found.is_none()
            && let Some(path) = choice.path()
            && is_program(path)
        {
            let chosen = archivefs_core::emulator_lifecycle::chosen_program_installation(
                &projection.emulator_id,
                path,
            );
            found = Some(chosen.exact_binding.clone());
            projection.installations.push(chosen);
        }
        projection.stale_selected = found.is_none();
        projection.selected = found;
        // From the installations as they are now: a choice that was found
        // never keeps a "needs attention" set from an earlier program
        // setting.
        projection.state = archivefs_core::emulator_lifecycle::lifecycle_state(
            &projection.installations,
            projection.stale_selected,
        );
    }
}

//! GUI side of the shared installation choice (see the core module of the
//! same name): applies the saved choice to the lifecycle projections.

use std::collections::BTreeMap;

use archivefs_core::emulator_lifecycle::{EmulatorLifecycleProjection, lifecycle_state};

pub(crate) use archivefs_core::emulator_install_choice::{
    Choice, all, chosen_program, forget, set, start_fresh_choices, unreadable_choices_file,
};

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
        projection.stale_selected = found.is_none();
        projection.selected = found;
        // From the installations as they are now: a choice that was found
        // never keeps a "needs attention" set from the saved program setting.
        projection.state = lifecycle_state(&projection.installations, projection.stale_selected);
    }
}

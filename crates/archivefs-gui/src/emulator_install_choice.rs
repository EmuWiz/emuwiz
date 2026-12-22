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

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::emulator_lifecycle::{
        ExactBinding, LIFECYCLE_SCHEMA_VERSION, LifecycleState, chosen_program_installation,
    };
    use std::path::{Path, PathBuf};

    fn program(path: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_path_buf()
    }

    fn projection(
        state: LifecycleState,
        stale: bool,
        installations: Vec<archivefs_core::emulator_lifecycle::EmulatorLifecycleInstallation>,
    ) -> EmulatorLifecycleProjection {
        EmulatorLifecycleProjection {
            schema_version: LIFECYCLE_SCHEMA_VERSION,
            emulator_id: "xemu".into(),
            state,
            selected: None,
            stale_selected: stale,
            installations,
        }
    }

    fn choose(path: &Path) -> BTreeMap<String, Choice> {
        BTreeMap::from([(
            "xemu".to_string(),
            Choice::Path {
                path: path.to_path_buf(),
            },
        )])
    }

    /// A program chosen under a name the scan does not know (or outside the
    /// places it looks) is there: listed as itself, selected, and never
    /// "can no longer be found".
    #[test]
    fn a_chosen_program_the_scan_did_not_find_is_listed_and_selected() {
        let dir = tempfile::TempDir::new().unwrap();
        let chosen = program(&dir.path().join("elsewhere/xemu-kvm"));
        let mut projections = vec![projection(LifecycleState::Missing, false, Vec::new())];
        apply(&mut projections, &choose(&chosen));
        let projection = &projections[0];
        assert!(!projection.stale_selected);
        assert_ne!(projection.state, LifecycleState::Broken);
        assert_eq!(
            projection.selected,
            Some(ExactBinding::UnknownExternal {
                path: chosen.clone()
            })
        );
        assert_eq!(projection.installations.len(), 1);
        assert!(projection.installations[0].selected);
    }

    /// A chosen program that really has gone stays stale, never replaced.
    #[test]
    fn a_chosen_program_that_has_gone_stays_stale() {
        let dir = tempfile::TempDir::new().unwrap();
        let gone = dir.path().join("Applications/xemu-kvm");
        let mut projections = vec![projection(LifecycleState::Missing, false, Vec::new())];
        apply(&mut projections, &choose(&gone));
        assert!(projections[0].stale_selected);
        assert_eq!(projections[0].state, LifecycleState::Broken);
        assert!(projections[0].installations.is_empty());
    }

    /// A choice that is found never keeps the "needs attention" state the
    /// scan set from an earlier program setting.
    #[test]
    fn a_found_choice_does_not_keep_an_earlier_broken_state() {
        let dir = tempfile::TempDir::new().unwrap();
        let listed = program(&dir.path().join("Applications/xemu"));
        let mut installed = chosen_program_installation("xemu", &listed);
        installed.selected = false;
        let mut projections = vec![projection(LifecycleState::Broken, true, vec![installed])];
        apply(&mut projections, &choose(&listed));
        assert!(!projections[0].stale_selected);
        assert_ne!(projections[0].state, LifecycleState::Broken);
    }
}

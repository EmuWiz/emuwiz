//! GUI side of the shared installation choice (see the core module of the
//! same name): applies the saved choice to the lifecycle projections.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use archivefs_core::emulator_lifecycle::EmulatorLifecycleProjection;

pub(crate) use archivefs_core::emulator_install_choice::{
    Choice, all, chosen_program, forget, set, start_fresh_choices, unreadable_choices_file,
};

/// What the setup check found about a chosen program its scan did not list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChosenNote {
    /// The folder it is in is not available (a drive that isn't connected).
    Unavailable(PathBuf),
    /// It is a link. Play starts only the program itself (a link is refused
    /// there), so it is not selected either.
    Link,
}

fn key(emulator_id: &str) -> String {
    emulator_id.to_ascii_lowercase()
}

/// The setup check's half, on its worker only (it reads the disk): a program
/// chosen in Emulator Setup that the scan did not list by itself (a name it
/// does not know, such as `xemu-kvm`, or a place it does not look) and that
/// is there, by Play's own rule (a real file that can be run, not a link),
/// is added to that emulator's list as itself. What it found otherwise is
/// returned for the card to say.
pub(crate) fn add_chosen_programs(
    projections: &mut [EmulatorLifecycleProjection],
    choices: &BTreeMap<String, Choice>,
) -> BTreeMap<String, ChosenNote> {
    use std::os::unix::fs::PermissionsExt;
    let mut notes = BTreeMap::new();
    for projection in projections {
        let Some(path) = choices
            .get(&key(&projection.emulator_id))
            .and_then(Choice::path)
        else {
            continue;
        };
        let choice = Choice::Path {
            path: path.to_path_buf(),
        };
        if projection
            .installations
            .iter()
            .any(|installation| choice.selects(&installation.exact_binding))
        {
            continue;
        }
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                notes.insert(projection.emulator_id.clone(), ChosenNote::Link);
            }
            Ok(metadata) if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 => {
                projection.installations.push(
                    archivefs_core::emulator_lifecycle::chosen_program_installation(
                        &projection.emulator_id,
                        path,
                    ),
                );
            }
            Ok(_) => {}
            Err(_) => {
                if let Some(folder) = path.parent()
                    && !folder.is_dir()
                {
                    notes.insert(
                        projection.emulator_id.clone(),
                        ChosenNote::Unavailable(folder.to_path_buf()),
                    );
                }
            }
        }
    }
    notes
}

/// Marks the installation the player chose as the selected one, from the
/// lists alone: no disk is read, so this is safe on the window thread. A
/// choice that matches no listed installation is stale, never silently
/// replaced by another one, except a program chosen after the last setup
/// check (`checked`: the choices that check looked at), which is not known
/// yet either way: its emulator is returned as still being checked.
pub(crate) fn apply(
    projections: &mut [EmulatorLifecycleProjection],
    choices: &BTreeMap<String, Choice>,
    checked: &BTreeMap<String, Choice>,
) -> BTreeSet<String> {
    let mut pending = BTreeSet::new();
    for projection in projections {
        let id = key(&projection.emulator_id);
        let Some(choice) = choices.get(&id) else {
            continue;
        };
        let mut found = None;
        for installation in &mut projection.installations {
            installation.selected = choice.selects(&installation.exact_binding);
            if installation.selected {
                found = Some(installation.exact_binding.clone());
            }
        }
        let unchecked =
            found.is_none() && choice.path().is_some() && checked.get(&id) != Some(choice);
        if unchecked {
            pending.insert(projection.emulator_id.clone());
        }
        projection.stale_selected = found.is_none() && !unchecked;
        projection.selected = found;
        // From the installations as they are now: a choice that was found
        // never keeps a "needs attention" set from an earlier program
        // setting.
        projection.state = archivefs_core::emulator_lifecycle::lifecycle_state(
            &projection.installations,
            projection.stale_selected,
        );
    }
    pending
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

    /// The setup check (worker) then the card: a program chosen under a name
    /// the scan does not know, or outside the places it looks, is listed as
    /// itself, selected, and never "can no longer be found".
    #[test]
    fn a_chosen_program_the_scan_did_not_find_is_listed_and_selected() {
        let dir = tempfile::TempDir::new().unwrap();
        let chosen = program(&dir.path().join("elsewhere/xemu-kvm"));
        let choices = choose(&chosen);
        let mut projections = vec![projection(LifecycleState::Missing, false, Vec::new())];
        let notes = add_chosen_programs(&mut projections, &choices);
        assert!(notes.is_empty());
        let pending = apply(&mut projections, &choices, &choices);
        assert!(pending.is_empty());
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
        std::fs::create_dir_all(gone.parent().unwrap()).unwrap();
        let choices = choose(&gone);
        let mut projections = vec![projection(LifecycleState::Missing, false, Vec::new())];
        let notes = add_chosen_programs(&mut projections, &choices);
        assert!(
            notes.is_empty(),
            "its folder is there: gone, not unavailable"
        );
        apply(&mut projections, &choices, &choices);
        assert!(projections[0].stale_selected);
        assert_eq!(projections[0].state, LifecycleState::Broken);
        assert!(projections[0].installations.is_empty());
    }

    /// A chosen program in a folder that is not there (a drive that isn't
    /// connected) is named as unavailable by the setup check.
    #[test]
    fn a_chosen_program_on_a_missing_drive_is_named_unavailable() {
        let dir = tempfile::TempDir::new().unwrap();
        let away = dir.path().join("media/usb/xemu-kvm");
        let choices = choose(&away);
        let mut projections = vec![projection(LifecycleState::Missing, false, Vec::new())];
        let notes = add_chosen_programs(&mut projections, &choices);
        assert_eq!(
            notes.get("xemu"),
            Some(&ChosenNote::Unavailable(dir.path().join("media/usb")))
        );
        apply(&mut projections, &choices, &choices);
        assert!(projections[0].stale_selected);
    }

    /// Play refuses a chosen link (it starts only the program itself), so
    /// Setup never calls a link selected: it says why.
    #[test]
    fn a_chosen_link_is_not_selected_and_says_why() {
        let dir = tempfile::TempDir::new().unwrap();
        let real = program(&dir.path().join("real/xemu"));
        let link = dir.path().join("Applications/xemu-kvm");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let choices = choose(&link);
        let mut projections = vec![projection(LifecycleState::Missing, false, Vec::new())];
        let notes = add_chosen_programs(&mut projections, &choices);
        assert_eq!(notes.get("xemu"), Some(&ChosenNote::Link));
        apply(&mut projections, &choices, &choices);
        assert!(projections[0].installations.is_empty());
        assert!(projections[0].selected.is_none());
        assert!(projections[0].stale_selected);
    }

    /// The card's side reads no disk: a program chosen after the last setup
    /// check is "being checked", neither selected nor gone, even when it is
    /// there (a read would have found it) or when its folder does not exist
    /// (a read of a drive that doesn't answer would hang the window).
    #[test]
    fn a_choice_made_since_the_check_is_pending_and_never_read() {
        let dir = tempfile::TempDir::new().unwrap();
        let there = program(&dir.path().join("elsewhere/xemu-kvm"));
        let away = PathBuf::from("/nonexistent-emuwiz-test-drive/xemu-kvm");
        for chosen in [there, away] {
            let mut projections = vec![projection(LifecycleState::Broken, true, Vec::new())];
            let pending = apply(&mut projections, &choose(&chosen), &BTreeMap::new());
            assert!(pending.contains("xemu"), "{}", chosen.display());
            assert!(!projections[0].stale_selected, "{}", chosen.display());
            assert!(projections[0].selected.is_none());
            assert!(projections[0].installations.is_empty());
        }
    }

    /// A choice that is found never keeps the "needs attention" state the
    /// scan set from an earlier program setting.
    #[test]
    fn a_found_choice_does_not_keep_an_earlier_broken_state() {
        let dir = tempfile::TempDir::new().unwrap();
        let listed = program(&dir.path().join("Applications/xemu"));
        let mut installed = chosen_program_installation("xemu", &listed);
        installed.selected = false;
        let choices = choose(&listed);
        let mut projections = vec![projection(LifecycleState::Broken, true, vec![installed])];
        apply(&mut projections, &choices, &choices);
        assert!(!projections[0].stale_selected);
        assert_ne!(projections[0].state, LifecycleState::Broken);
    }

    /// CHRONOS's restart: xemu-kvm in Applications was chosen with "Use this
    /// installation", which also wrote the older program setting naming the
    /// same copy as an unknown external program. The real scan lists the
    /// copy under its own binding, so it calls that selection stale ("Needs
    /// attention"). Once the saved choice is applied the copy is selected
    /// and the card must not still need attention.
    #[test]
    fn a_found_choice_does_not_keep_the_scans_needs_attention() {
        use archivefs_core::emulator_lifecycle::{
            LifecycleContext, inspect_all_emulator_lifecycles,
        };
        use archivefs_core::launch::installation_support::KnownAppImage;
        let dir = tempfile::TempDir::new().unwrap();
        let kvm = program(&dir.path().join("Applications/xemu-kvm"));
        let mut context = LifecycleContext::default();
        context.launch_assessment.appimages.push(KnownAppImage {
            emulator_id: "xemu",
            path: kvm.clone(),
            portable_marker: None,
        });
        context.selected_bindings.insert(
            "xemu".into(),
            ExactBinding::UnknownExternal { path: kvm.clone() },
        );
        let mut projections: Vec<_> = inspect_all_emulator_lifecycles(&context)
            .into_iter()
            .filter(|projection| projection.emulator_id == "xemu")
            .collect();
        assert_eq!(projections.len(), 1);
        assert_eq!(
            projections[0].state,
            LifecycleState::Broken,
            "the scan alone calls the older setting stale"
        );
        let choices = choose(&kvm);
        let pending = apply(&mut projections, &choices, &choices);
        assert!(pending.is_empty());
        assert!(!projections[0].stale_selected);
        assert!(projections[0].selected.is_some());
        assert_ne!(projections[0].state, LifecycleState::Broken);
    }
}

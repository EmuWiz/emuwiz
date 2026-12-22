//! Which PCSX2 EmuWiz's Play starts, and so which PCSX2's settings the
//! APOLLO panels (picture, audio, patches, controller) may change.
//!
//! This is not a rule of its own. It asks the same questions Play asks: which
//! discovered PCSX2 profiles have a launch binding right now
//! (`resolve_pcsx2_native_launch_binding`), and, when several do, which one
//! the player's saved choice in Emulator Setup names. When that still leaves
//! more than one, it says so and the panels offer no Apply, rather than
//! picking one.

use std::path::PathBuf;

use crate::emulator_install_choice::Choice;
use crate::launch::installation::LaunchInstallation;
use crate::launch::play_installation::{self as shared_answer, installation_by_profile};
use crate::patch_manager::{
    Pcsx2InstallationType, Pcsx2ProfileDiscoveryRoots, discover_pcsx2_profiles,
    resolve_pcsx2_native_launch_binding,
};

/// The PCSX2 Play would start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayInstallation {
    pub profile_id: String,
    pub installation_type: Pcsx2InstallationType,
    /// PCSX2's settings folder for this installation (holds `inis/`).
    pub config_dir: PathBuf,
    pub executable: PathBuf,
    pub installation: LaunchInstallation,
}

impl PlayInstallation {
    /// Plain-English name for the panels.
    pub fn label(&self) -> String {
        match &self.installation {
            LaunchInstallation::Flatpak { .. } => "PCSX2 (Flatpak)".into(),
            LaunchInstallation::AppImage { .. }
                if self.installation_type == Pcsx2InstallationType::Portable =>
            {
                format!("portable PCSX2 in {}", self.config_dir.display())
            }
            _ => format!("PCSX2 at {}", self.executable.display()),
        }
    }

    fn named_by(&self, choice: &Choice) -> bool {
        match choice {
            Choice::Path { path } => &self.executable == path,
            Choice::Flatpak { app_id } => {
                matches!(&self.installation, LaunchInstallation::Flatpak { app_id: a } if a == app_id)
            }
        }
    }
}

/// The installation among `launchable` that Play uses, or why there is none.
pub fn select(
    mut launchable: Vec<PlayInstallation>,
    choice: Option<&Choice>,
) -> Result<PlayInstallation, String> {
    if launchable.is_empty() {
        return Err("EmuWiz can't find a PCSX2 it can start. Set one up in Emulator Setup.".into());
    }
    if let Some(choice) = choice {
        // A saved choice is the only copy Play starts: never fall back to another.
        let named: Vec<usize> = (0..launchable.len())
            .filter(|&i| launchable[i].named_by(choice))
            .collect();
        return match named.as_slice() {
            [one] => Ok(launchable.remove(*one)),
            [] => Err(
                "The PCSX2 you chose can't be started right now. Choose which PCSX2 to use in Emulator Setup."
                    .into(),
            ),
            _ => Err("More than one PCSX2 matches your choice. Choose which PCSX2 to use in Emulator Setup.".into()),
        };
    }
    if launchable.len() == 1 {
        return Ok(launchable.remove(0));
    }
    let names: Vec<String> = launchable.iter().map(PlayInstallation::label).collect();
    Err(format!(
        "EmuWiz finds more than one PCSX2 ({}) and can't tell which one Play starts. Choose one in Emulator Setup.",
        names.join("; ")
    ))
}

/// The installations Play could start: discovered, eligible, with a launch
/// binding that resolves now.
pub fn launchable(roots: &Pcsx2ProfileDiscoveryRoots) -> Result<Vec<PlayInstallation>, String> {
    let discovery = discover_pcsx2_profiles(roots).map_err(|e| e.to_string())?;
    Ok(discovery
        .profiles
        .iter()
        .filter_map(|profile| {
            let binding = resolve_pcsx2_native_launch_binding(profile, roots).ok()?;
            Some(PlayInstallation {
                profile_id: profile.profile_id.clone(),
                installation_type: profile.installation_type,
                config_dir: profile.configuration_path.clone(),
                executable: binding.executable,
                installation: binding.installation,
            })
        })
        .collect())
}

/// The PCSX2 Play starts, from the environment and the saved choice, then
/// read through the shared answer (`play_installation`) so the settings
/// folder and program are exactly the ones every other page uses.
pub fn play_installation() -> Result<PlayInstallation, String> {
    let roots = Pcsx2ProfileDiscoveryRoots::from_environment().map_err(|e| e.to_string())?;
    let mine = select(
        launchable(&roots)?,
        crate::emulator_install_choice::get("pcsx2").as_ref(),
    )?;
    let answer = installation_by_profile("pcsx2", &mine.profile_id);
    shared(mine, answer)
}

/// Combine the copy chosen above with the shared answer about it. `Exact`
/// supplies the settings folder and program; `Ambiguous` and `Gone` offer no
/// changes; `NotYetShared` keeps what was found here.
fn shared(
    mine: PlayInstallation,
    answer: shared_answer::PlayInstallation,
) -> Result<PlayInstallation, String> {
    use shared_answer::PlayInstallation as Answer;
    match answer {
        Answer::Exact(facts) => Ok(PlayInstallation {
            config_dir: facts.settings_folder,
            executable: facts.program,
            installation: facts.launch,
            ..mine
        }),
        Answer::Ambiguous { reason, .. } => Err(format!(
            "{reason} Choose which PCSX2 to use in Emulator Setup."
        )),
        Answer::Gone { what, .. } => Err(format!(
            "{what} Choose which PCSX2 to use in Emulator Setup."
        )),
        Answer::NotYetShared { .. } => Ok(mine),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inst(
        id: &str,
        ty: Pcsx2InstallationType,
        exe: &str,
        how: LaunchInstallation,
    ) -> PlayInstallation {
        PlayInstallation {
            profile_id: id.into(),
            installation_type: ty,
            config_dir: PathBuf::from(format!("/cfg/{id}")),
            executable: PathBuf::from(exe),
            installation: how,
        }
    }

    fn flatpak() -> PlayInstallation {
        inst(
            "flatpak",
            Pcsx2InstallationType::FlatpakUser,
            "/usr/bin/flatpak",
            LaunchInstallation::Flatpak {
                app_id: "net.pcsx2.PCSX2".into(),
            },
        )
    }

    fn portable() -> PlayInstallation {
        inst(
            "portable",
            Pcsx2InstallationType::Portable,
            "/apps/pcsx2/pcsx2.AppImage",
            LaunchInstallation::AppImage {
                extract_and_run: false,
            },
        )
    }

    #[test]
    fn one_launchable_installation_is_the_answer_without_a_choice() {
        assert_eq!(select(vec![flatpak()], None).unwrap().profile_id, "flatpak");
    }

    #[test]
    fn a_saved_choice_that_binds_nothing_never_falls_back_to_another_copy() {
        let other = Choice::Path {
            path: "/elsewhere".into(),
        };
        for list in [vec![flatpak()], vec![flatpak(), portable()]] {
            let e = select(list, Some(&other)).unwrap_err();
            assert!(e.contains("Choose which PCSX2"), "{e}");
        }
    }

    #[test]
    fn a_saved_flatpak_choice_picks_the_flatpak_of_two() {
        let c = Choice::Flatpak {
            app_id: "net.pcsx2.PCSX2".into(),
        };
        let got = select(vec![portable(), flatpak()], Some(&c)).unwrap();
        assert_eq!(got.profile_id, "flatpak");
        assert_eq!(got.label(), "PCSX2 (Flatpak)");
    }

    #[test]
    fn a_saved_path_choice_picks_that_program_of_two() {
        let c = Choice::Path {
            path: "/apps/pcsx2/pcsx2.AppImage".into(),
        };
        let got = select(vec![flatpak(), portable()], Some(&c)).unwrap();
        assert_eq!(got.profile_id, "portable");
        assert!(got.label().starts_with("portable PCSX2 in"));
    }

    #[test]
    fn two_installations_and_no_choice_is_ambiguous_and_names_both() {
        let e = select(vec![flatpak(), portable()], None).unwrap_err();
        assert!(e.contains("more than one PCSX2"), "{e}");
        assert!(e.contains("Flatpak") && e.contains("portable"), "{e}");
    }

    #[test]
    fn the_shared_answer_decides_ambiguous_and_gone_offer_no_changes_and_not_yet_shared_keeps_ours()
    {
        use shared_answer::PlayInstallation as Answer;
        let e = shared(
            flatpak(),
            Answer::Ambiguous {
                emulator: "pcsx2".into(),
                reason: "Two copies.".into(),
            },
        )
        .unwrap_err();
        assert!(
            e.contains("Two copies.") && e.contains("Emulator Setup"),
            "{e}"
        );
        let e = shared(
            flatpak(),
            Answer::Gone {
                emulator: "pcsx2".into(),
                what: "Nothing starts.".into(),
            },
        )
        .unwrap_err();
        assert!(e.contains("Nothing starts."), "{e}");
        let kept = shared(
            flatpak(),
            Answer::NotYetShared {
                emulator: "pcsx2".into(),
            },
        )
        .unwrap();
        assert_eq!(kept.profile_id, "flatpak");
    }

    #[test]
    fn nothing_launchable_says_so() {
        assert!(select(Vec::new(), None).unwrap_err().contains("can't find"));
    }
}

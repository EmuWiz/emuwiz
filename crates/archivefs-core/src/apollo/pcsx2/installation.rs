//! Which PCSX2 EmuWiz's Play starts, and so which PCSX2's settings the
//! APOLLO panels (picture, audio, patches, controller) may change.
//!
//! This is not a rule of its own: it reads the shared answer
//! (`launch::play_installation::installation_play_uses`). `Exact` is the one
//! copy Play starts; `Ambiguous` and `Gone` mean the panels offer no changes
//! and say why.

use std::path::PathBuf;

use crate::launch::installation::LaunchInstallation;
use crate::launch::play_installation::{
    self as shared_answer, FlatpakScope, InstallKind, installation_play_uses,
};
use crate::patch_manager::Pcsx2InstallationType;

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
}

/// The PCSX2 Play starts, read through the shared answer. `Err` is the
/// plain-English reason there is nothing to change.
pub fn play_installation() -> Result<PlayInstallation, String> {
    from_answer(installation_play_uses("pcsx2"))
}

const CHOOSE: &str = "Choose which PCSX2 to use in Emulator Setup.";

fn from_answer(answer: shared_answer::PlayInstallation) -> Result<PlayInstallation, String> {
    use shared_answer::PlayInstallation as Answer;
    match answer {
        Answer::Exact(facts) => {
            let facts = *facts;
            Ok(PlayInstallation {
                profile_id: facts.profile_id,
                installation_type: match facts.kind {
                    InstallKind::Flatpak {
                        scope: FlatpakScope::System,
                        ..
                    } => Pcsx2InstallationType::FlatpakSystem,
                    InstallKind::Flatpak { .. } => Pcsx2InstallationType::FlatpakUser,
                    InstallKind::Portable => Pcsx2InstallationType::Portable,
                    InstallKind::Native | InstallKind::AppImage => Pcsx2InstallationType::Native,
                },
                config_dir: facts.settings_folder,
                executable: facts.program,
                installation: facts.launch,
            })
        }
        Answer::Ambiguous { reason, .. } => Err(format!("{} {CHOOSE}", sentence(&reason))),
        Answer::Gone { what, .. } => Err(format!("{} {CHOOSE}", sentence(&what))),
        Answer::NotYetShared { .. } => Err(format!(
            "EmuWiz can't tell which PCSX2 Play starts yet. {CHOOSE}"
        )),
    }
}

/// A reason as a sentence: capital first, full stop last.
fn sentence(text: &str) -> String {
    let text = text.trim();
    let mut chars = text.chars();
    let mut out: String = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => return String::new(),
    };
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared_answer::PlayInstallation as Answer;

    fn facts(kind: InstallKind) -> shared_answer::PlayInstallationFacts {
        shared_answer::PlayInstallationFacts {
            emulator: "pcsx2".into(),
            profile_id: "p1".into(),
            display_name: "PCSX2".into(),
            kind,
            program: PathBuf::from("/usr/bin/flatpak"),
            launch: LaunchInstallation::Flatpak {
                app_id: "net.pcsx2.PCSX2".into(),
            },
            settings_folder: PathBuf::from("/home/x/.var/app/net.pcsx2.PCSX2/config/PCSX2"),
            config_file: None,
            overrides: Vec::new(),
            save_folders: Vec::new(),
            save_folders_state: shared_answer::SaveFoldersState::Known,
            core: None,
            core_library: None,
            shared_with: Vec::new(),
        }
    }

    #[test]
    fn exact_gives_the_settings_folder_and_program_of_the_copy_play_starts() {
        let got = from_answer(Answer::Exact(Box::new(facts(InstallKind::Flatpak {
            app_id: "net.pcsx2.PCSX2".into(),
            scope: FlatpakScope::User,
        }))))
        .unwrap();
        assert!(got.config_dir.ends_with("net.pcsx2.PCSX2/config/PCSX2"));
        assert_eq!(got.installation_type, Pcsx2InstallationType::FlatpakUser);
        assert_eq!(got.label(), "PCSX2 (Flatpak)");
        let portable = from_answer(Answer::Exact(Box::new(facts(InstallKind::Portable)))).unwrap();
        assert_eq!(portable.installation_type, Pcsx2InstallationType::Portable);
    }

    #[test]
    fn ambiguous_gone_and_not_yet_shared_offer_no_changes_and_say_why() {
        let e = from_answer(Answer::Ambiguous {
            emulator: "pcsx2".into(),
            reason: "more than one PCSX2 is set up and none is chosen".into(),
        })
        .unwrap_err();
        assert!(e.starts_with("More than one PCSX2"), "{e}");
        assert!(
            e.ends_with("Choose which PCSX2 to use in Emulator Setup."),
            "{e}"
        );
        let e = from_answer(Answer::Gone {
            emulator: "pcsx2".into(),
            what: "the PCSX2 you chose can't be found".into(),
        })
        .unwrap_err();
        assert!(
            e.contains("can't be found.") && e.contains("Emulator Setup"),
            "{e}"
        );
        let e = from_answer(Answer::NotYetShared {
            emulator: "pcsx2".into(),
        })
        .unwrap_err();
        assert!(e.contains("Emulator Setup"), "{e}");
    }
}

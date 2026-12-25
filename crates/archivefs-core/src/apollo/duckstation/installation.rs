//! Which DuckStation Play starts, and so whose settings the controller page
//! may change. Not a rule of its own: it reads the shared answer
//! (`launch::play_installation::installation_play_uses`). `Exact` is the one
//! copy Play starts; anything else means the page offers no changes and says
//! why. Where the settings folder is (portable, Flatpak, AppImage) is that
//! answer's business, never worked out here.

use std::path::PathBuf;

use crate::launch::play_installation::{
    self as shared_answer, InstallKind, installation_play_uses,
};

/// The DuckStation Play would start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayInstallation {
    pub profile_id: String,
    /// The folder that holds `settings.ini` (and `gamesettings/`).
    pub config_dir: PathBuf,
    /// The copy's own program for the running check; `None` for a Flatpak,
    /// whose program is only the `flatpak` launcher.
    pub program: Option<PathBuf>,
    pub label: String,
    /// The settings file the answer names (`settings.ini` in the folder when
    /// the answer names none).
    settings_file: PathBuf,
}

impl PlayInstallation {
    pub fn settings_file(&self) -> PathBuf {
        self.settings_file.clone()
    }

    pub fn game_settings_dir(&self) -> PathBuf {
        self.config_dir.join("gamesettings")
    }
}

const CHOOSE: &str = "Choose which DuckStation to use in Emulator Setup.";

/// The DuckStation Play starts. `Err` is the plain-English reason there is
/// nothing to change.
pub fn play_installation() -> Result<PlayInstallation, String> {
    from_answer(installation_play_uses("duckstation"))
}

fn from_answer(answer: shared_answer::PlayInstallation) -> Result<PlayInstallation, String> {
    use shared_answer::PlayInstallation as Answer;
    match answer {
        Answer::Exact(facts) => {
            let facts = *facts;
            let flatpak = matches!(facts.kind, InstallKind::Flatpak { .. });
            let label = if flatpak {
                "DuckStation (Flatpak)".to_string()
            } else {
                format!("DuckStation at {}", facts.program.display())
            };
            let settings_file = facts
                .config_file
                .clone()
                .unwrap_or_else(|| facts.settings_folder.join("settings.ini"));
            Ok(PlayInstallation {
                profile_id: facts.profile_id,
                settings_file,
                config_dir: facts.settings_folder,
                program: (!flatpak).then_some(facts.program),
                label,
            })
        }
        Answer::Ambiguous { reason, .. } => Err(format!("{} {CHOOSE}", sentence(&reason))),
        Answer::Gone { what, .. } => Err(format!("{} {CHOOSE}", sentence(&what))),
        Answer::NotYetShared { .. } => Err(format!(
            "EmuWiz can't tell which DuckStation Play starts yet. {CHOOSE}"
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
    use crate::launch::installation::LaunchInstallation;
    use crate::launch::play_installation::{FlatpakScope, PlayInstallation as Answer};

    fn facts(kind: InstallKind, program: &str) -> shared_answer::PlayInstallationFacts {
        shared_answer::PlayInstallationFacts {
            emulator: "duckstation".into(),
            profile_id: "d1".into(),
            display_name: "DuckStation".into(),
            kind,
            program: PathBuf::from(program),
            launch: LaunchInstallation::Flatpak {
                app_id: "org.duckstation.DuckStation".into(),
            },
            settings_folder: PathBuf::from("/home/x/some/folder"),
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
    fn exact_takes_the_folder_and_program_from_the_shared_answer_only() {
        let native = from_answer(Answer::Exact(Box::new(facts(
            InstallKind::Native,
            "/opt/duck/duckstation-qt",
        ))))
        .unwrap();
        assert_eq!(native.config_dir, PathBuf::from("/home/x/some/folder"));
        assert_eq!(
            native.program,
            Some(PathBuf::from("/opt/duck/duckstation-qt"))
        );
        assert!(native.settings_file().ends_with("some/folder/settings.ini"));
        let mut named = facts(InstallKind::Native, "/opt/duck/duckstation-qt");
        named.config_file = Some(PathBuf::from("/home/x/some/folder/named.ini"));
        let named = from_answer(Answer::Exact(Box::new(named))).unwrap();
        assert!(named.settings_file().ends_with("named.ini"));
        assert!(
            native
                .game_settings_dir()
                .ends_with("some/folder/gamesettings")
        );
        let flatpak = from_answer(Answer::Exact(Box::new(facts(
            InstallKind::Flatpak {
                app_id: "org.duckstation.DuckStation".into(),
                scope: FlatpakScope::User,
            },
            "/usr/bin/flatpak",
        ))))
        .unwrap();
        assert_eq!(flatpak.program, None);
        assert_eq!(flatpak.label, "DuckStation (Flatpak)");
    }

    #[test]
    fn nothing_is_offered_when_the_answer_is_not_exact() {
        let e = from_answer(Answer::NotYetShared {
            emulator: "duckstation".into(),
        })
        .unwrap_err();
        assert!(e.contains("can't tell which DuckStation") && e.contains("Emulator Setup"));
        let e = from_answer(Answer::Gone {
            emulator: "duckstation".into(),
            what: "the DuckStation you chose can't be found".into(),
        })
        .unwrap_err();
        assert_eq!(
            e,
            crate::launch::play_installation::duckstation::CHOSEN_GONE
        );
        // The one wording every page and Play share.
        let e = from_answer(Answer::Gone {
            emulator: "duckstation".into(),
            what: crate::launch::play_installation::duckstation::CHOSEN_GONE_WHAT.into(),
        })
        .unwrap_err();
        assert_eq!(
            e,
            crate::launch::play_installation::duckstation::CHOSEN_GONE
        );
    }
}

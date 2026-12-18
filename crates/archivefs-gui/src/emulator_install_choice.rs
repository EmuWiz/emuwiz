//! The installation the player picked for each emulator in Emulator Setup.
//!
//! One small file (`emulator_installation_choices.json`) beside the other
//! Emulator Setup files, keyed by the emulator's lifecycle id. It is the
//! single source that every page asking "which installation of this emulator
//! is in use?" reads, so Emulator Setup and the Save Centre cannot disagree.
//! It records a path or a Flatpak app id only; no emulator setting, save or
//! game file is touched by choosing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use archivefs_core::emulator_lifecycle::{
    EmulatorLifecycleProjection, ExactBinding, LifecycleState,
};
use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "emulator_installation_choices.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Choice {
    Path { path: PathBuf },
    Flatpak { app_id: String },
}

impl Choice {
    /// The choice that selects exactly this installation.
    pub(crate) fn for_binding(binding: &ExactBinding) -> Option<Self> {
        match binding {
            ExactBinding::NativeExecutable { path }
            | ExactBinding::PortableExecutable { path }
            | ExactBinding::UnknownExternal { path } => Some(Self::Path { path: path.clone() }),
            ExactBinding::ManagedInstall {
                executable_path, ..
            } => Some(Self::Path {
                path: executable_path.clone(),
            }),
            ExactBinding::FlatpakApp { app_id } => Some(Self::Flatpak {
                app_id: app_id.clone(),
            }),
        }
    }

    /// Whether this choice names that installation, whichever way the
    /// installation was classified (native, portable, managed, unknown).
    pub(crate) fn selects(&self, binding: &ExactBinding) -> bool {
        Self::for_binding(binding).as_ref() == Some(self)
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        match self {
            Self::Path { path } => Some(path),
            Self::Flatpak { .. } => None,
        }
    }
}

static CACHE: Mutex<Option<BTreeMap<String, Choice>>> = Mutex::new(None);

fn load_at(file: &Path) -> BTreeMap<String, Choice> {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_at(file: &Path, choices: &BTreeMap<String, Choice>) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(choices).map_err(std::io::Error::other)?;
    let temporary = file.with_extension("json.part");
    std::fs::write(&temporary, text)?;
    std::fs::rename(&temporary, file)
}

fn key(emulator_id: &str) -> String {
    emulator_id.to_ascii_lowercase()
}

/// Every saved choice, keyed by lower-case emulator id.
pub(crate) fn all() -> BTreeMap<String, Choice> {
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache
        .get_or_insert_with(|| {
            archivefs_core::app_dirs::config_path(FILE_NAME)
                .map(|file| load_at(&file))
                .unwrap_or_default()
        })
        .clone()
}

/// The saved choice for one emulator, if any.
pub(crate) fn get(emulator_id: &str) -> Option<Choice> {
    all().remove(&key(emulator_id))
}

/// The program path the player chose for this emulator, if they chose a
/// program (not a Flatpak). Launch adapters use it as their explicit program.
pub(crate) fn chosen_program(emulator_id: &str) -> Option<PathBuf> {
    get(emulator_id).and_then(|choice| choice.path().map(Path::to_path_buf))
}

/// Saves (or, for `None`, clears) the choice for one emulator.
pub(crate) fn set(emulator_id: &str, choice: Option<Choice>) {
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut choices = cache.take().unwrap_or_else(|| {
        archivefs_core::app_dirs::config_path(FILE_NAME)
            .map(|file| load_at(&file))
            .unwrap_or_default()
    });
    match choice {
        Some(choice) => choices.insert(key(emulator_id), choice),
        None => choices.remove(&key(emulator_id)),
    };
    if let Ok(file) = archivefs_core::app_dirs::config_path(FILE_NAME) {
        let _ = save_at(&file, &choices);
    }
    *cache = Some(choices);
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
        if projection.stale_selected {
            projection.state = LifecycleState::Broken;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn native(path: &str) -> ExactBinding {
        ExactBinding::NativeExecutable { path: path.into() }
    }

    #[test]
    fn a_choice_selects_the_same_program_however_it_was_classified() {
        let choice = Choice::for_binding(&native("/a/azahar")).unwrap();
        assert!(choice.selects(&ExactBinding::PortableExecutable {
            path: "/a/azahar".into()
        }));
        assert!(!choice.selects(&native("/b/azahar")));
        let flatpak = Choice::for_binding(&ExactBinding::FlatpakApp {
            app_id: "org.x.X".into(),
        })
        .unwrap();
        assert!(flatpak.path().is_none());
        assert!(!flatpak.selects(&native("/a/azahar")));
    }

    #[test]
    fn choices_round_trip_through_the_file() {
        let directory = std::env::temp_dir().join(format!(
            "emuwiz-install-choice-{}-{}",
            std::process::id(),
            line!()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join(FILE_NAME);
        let mut choices = BTreeMap::new();
        choices.insert(
            "azahar".to_string(),
            Choice::for_binding(&native("/a/azahar")).unwrap(),
        );
        choices.insert(
            "xemu".to_string(),
            Choice::Flatpak {
                app_id: "app.xemu.xemu".into(),
            },
        );
        save_at(&file, &choices).unwrap();
        assert_eq!(load_at(&file), choices);
        assert!(load_at(&directory.join("missing.json")).is_empty());
    }
}

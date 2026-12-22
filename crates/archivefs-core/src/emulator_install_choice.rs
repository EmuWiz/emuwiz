//! The installation the player picked for each emulator in Emulator Setup.
//!
//! One small file (`emulator_installation_choices.json`) in the EmuWiz config
//! folder, keyed by the emulator's lifecycle id. It is the single source every
//! page and every launch adapter reads for "which installation of this
//! emulator is in use?", so Emulator Setup, the Save Centre and Play cannot
//! disagree. It records a program path or a Flatpak app id only; no emulator
//! setting, save or game file is touched by choosing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::emulator_lifecycle::ExactBinding;

const FILE_NAME: &str = "emulator_installation_choices.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Choice {
    Path { path: PathBuf },
    Flatpak { app_id: String },
}

impl Choice {
    /// The choice that selects exactly this installation.
    #[must_use]
    pub fn for_binding(binding: &ExactBinding) -> Option<Self> {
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

    /// Whether this choice names that installation, however it was classified.
    #[must_use]
    pub fn selects(&self, binding: &ExactBinding) -> bool {
        Self::for_binding(binding).as_ref() == Some(self)
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Path { path } => Some(path),
            Self::Flatpak { .. } => None,
        }
    }
}

static CACHE: Mutex<Option<BTreeMap<String, Choice>>> = Mutex::new(None);

#[must_use]
pub fn load_at(file: &Path) -> BTreeMap<String, Choice> {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save_at(file: &Path, choices: &BTreeMap<String, Choice>) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(choices).map_err(std::io::Error::other)?;
    let temporary = file.with_extension("json.part");
    std::fs::write(&temporary, text)?;
    std::fs::rename(&temporary, file)
}

fn key(emulator_id: &str) -> String {
    emulator_id.to_ascii_lowercase()
}

fn load_saved() -> BTreeMap<String, Choice> {
    crate::app_dirs::config_path(FILE_NAME)
        .map(|file| load_at(&file))
        .unwrap_or_default()
}

/// Every saved choice, keyed by lower-case emulator id.
#[must_use]
pub fn all() -> BTreeMap<String, Choice> {
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.get_or_insert_with(load_saved).clone()
}

#[must_use]
pub fn get(emulator_id: &str) -> Option<Choice> {
    all().remove(&key(emulator_id))
}

/// The program the player chose for this emulator (not a Flatpak).
#[must_use]
pub fn chosen_program(emulator_id: &str) -> Option<PathBuf> {
    get(emulator_id).and_then(|choice| choice.path().map(Path::to_path_buf))
}

/// The same, as the list an adapter's `explicit_executables` field takes.
#[must_use]
pub fn chosen_programs(emulator_id: &str) -> Vec<PathBuf> {
    chosen_program(emulator_id).into_iter().collect()
}

/// Keeps only the installation the player chose, when it is among `items`.
/// When no choice is saved, or the chosen program is no longer among the
/// usable ones (it was uninstalled or moved), every item is returned and the
/// adapter's own selection rules apply, exactly as before; the player's
/// choice is never silently replaced by a guess while it still exists.
///
/// Only for finders that never report a Flatpak; a finder that does uses
/// [`prefer_chosen_installation`], or a saved Flatpak choice is ignored.
#[must_use]
pub fn prefer_chosen<T>(emulator_id: &str, items: Vec<T>, path_of: impl Fn(&T) -> &Path) -> Vec<T> {
    let Some(chosen) = chosen_program(emulator_id) else {
        return items;
    };
    if !items.iter().any(|item| path_of(item) == chosen) {
        return items;
    }
    items
        .into_iter()
        .filter(|item| path_of(item) == chosen)
        .collect()
}

/// How a finder identifies one installation it found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found<'a> {
    /// A program file: native, AppImage or portable.
    Program(&'a Path),
    /// A Flatpak, by its application id.
    Flatpak(&'a str),
}

impl Choice {
    fn is(&self, found: Found<'_>) -> bool {
        match (self, found) {
            (Self::Path { path }, Found::Program(program)) => path == program,
            (Self::Flatpak { app_id }, Found::Flatpak(found)) => app_id == found,
            _ => false,
        }
    }
}

/// [`prefer_chosen`] for finders that report Flatpaks too: a saved Flatpak
/// choice keeps only that Flatpak, a saved program keeps only that program.
/// With no choice every item is returned and the adapter's own rules apply.
///
/// A saved choice that is not among `items` (the program was removed, or the
/// `flatpak` program is missing) returns nothing: Play refuses instead of
/// silently starting a different copy, which may keep different saves and
/// settings. Emulator Setup then says the chosen installation can no longer
/// be found and offers to choose again or forget the choice.
#[must_use]
pub fn prefer_chosen_installation<T>(
    emulator_id: &str,
    items: Vec<T>,
    found: impl Fn(&T) -> Found<'_>,
) -> Vec<T> {
    let Some(chosen) = get(emulator_id) else {
        note_missing(emulator_id, false);
        return items;
    };
    let kept: Vec<T> = items
        .into_iter()
        .filter(|item| chosen.is(found(item)))
        .collect();
    note_missing(emulator_id, kept.is_empty());
    kept
}

/// Emulators whose saved choice matched none of the installations their
/// finder found in its latest search.
static CHOSEN_MISSING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn note_missing(emulator_id: &str, missing: bool) {
    let mut set = CHOSEN_MISSING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if missing {
        set.insert(key(emulator_id));
    } else {
        set.remove(&key(emulator_id));
    }
}

/// Whether `emulator_id`'s finder, in its latest search, found none of the
/// installation the player chose. Play then refuses rather than start a
/// different copy, and says this is the reason.
#[must_use]
pub fn chosen_installation_missing(emulator_id: &str) -> bool {
    CHOSEN_MISSING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&key(emulator_id))
}

/// A finder's [`Found`] for an installation described by `launch`.
#[must_use]
pub fn found_by_launch<'a>(
    path: &'a Path,
    launch: &'a crate::launch::installation::LaunchInstallation,
) -> Found<'a> {
    match launch {
        crate::launch::installation::LaunchInstallation::Flatpak { app_id } => {
            Found::Flatpak(app_id)
        }
        _ => Found::Program(path),
    }
}

/// Saves (or, for `None`, clears) the choice for one emulator.
pub fn set(emulator_id: &str, choice: Option<Choice>) {
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut choices = cache.take().unwrap_or_else(load_saved);
    match choice {
        Some(choice) => choices.insert(key(emulator_id), choice),
        None => choices.remove(&key(emulator_id)),
    };
    if let Ok(file) = crate::app_dirs::config_path(FILE_NAME) {
        let _ = save_at(&file, &choices);
    }
    *cache = Some(choices);
}

/// Tests that set a choice share one process-wide store, so they take turns.
#[cfg(test)]
pub(crate) fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static GUARD: Mutex<()> = Mutex::new(());
    GUARD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
pub(crate) fn set_in_memory_for_test(emulator_id: &str, choice: Option<Choice>) {
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let choices = cache.get_or_insert_with(BTreeMap::new);
    match choice {
        Some(choice) => choices.insert(key(emulator_id), choice),
        None => choices.remove(&key(emulator_id)),
    };
}

#[cfg(test)]
mod adapter_tests {
    use super::*;
    use crate::patch_manager::*;

    /// Every adapter below must hand the chosen program to its own discovery,
    /// so that the launch command is built for that program. The paths do not
    /// exist, so no other test is affected by them.
    #[test]
    fn each_wired_adapter_takes_the_chosen_program() {
        let _guard = test_guard();
        let ids = [
            "Cemu", "melonDS", "RMG", "SameBoy", "mGBA", "Flycast", "Stella", "Hatari", "Vita3K",
            "openMSX", "xemu", "Snes9x", "VICE", "Mesen", "Amiberry",
        ];
        for id in ids {
            set_in_memory_for_test(
                id,
                Some(Choice::Path {
                    path: format!("/nonexistent-emuwiz-choice/{id}").into(),
                }),
            );
        }
        let expect = |id: &str, got: &[PathBuf]| {
            assert_eq!(
                got,
                [PathBuf::from(format!("/nonexistent-emuwiz-choice/{id}"))],
                "{id} ignored the chosen program"
            );
        };
        expect(
            "Cemu",
            &CemuProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "melonDS",
            &MelonDsProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "RMG",
            &RmgProfileDiscoveryRoots::from_environment().explicit_executables,
        );
        expect(
            "SameBoy",
            &SameBoyProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "mGBA",
            &MgbaProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "Flycast",
            &FlycastProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "Stella",
            &StellaProfileDiscoveryRoots::from_environment().explicit_executables,
        );
        expect(
            "Hatari",
            &HatariProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "Vita3K",
            &Vita3kProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "openMSX",
            &OpenMsxProfileDiscoveryRoots::from_environment().explicit_executables,
        );
        expect(
            "xemu",
            &XemuProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "Snes9x",
            &Snes9xProfileDiscoveryRoots::from_environment().explicit_executables,
        );
        expect(
            "VICE",
            &ViceProfileDiscoveryRoots::from_environment().explicit_executables,
        );
        expect(
            "Mesen",
            &MesenProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables,
        );
        expect(
            "Amiberry",
            &AmigaProfileDiscoveryRoots::from_environment()
                .unwrap()
                .explicit_executables
                .iter()
                .map(|(_, path)| path.clone())
                .collect::<Vec<_>>(),
        );
        for id in ids {
            set_in_memory_for_test(id, None);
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
    fn a_flatpak_choice_keeps_only_that_flatpak_and_a_missing_one_keeps_nothing() {
        let _guard = test_guard();
        let items = [
            Found::Program(Path::new("/usr/bin/pcsx2")),
            Found::Flatpak("net.pcsx2.PCSX2"),
            Found::Flatpak("org.other.Other"),
        ];
        set_in_memory_for_test(
            "PCSX2",
            Some(Choice::Flatpak {
                app_id: "net.pcsx2.PCSX2".into(),
            }),
        );
        let kept = prefer_chosen_installation("PCSX2", items.to_vec(), |item| *item);
        set_in_memory_for_test(
            "PCSX2",
            Some(Choice::Flatpak {
                app_id: "net.pcsx2.Gone".into(),
            }),
        );
        let gone = prefer_chosen_installation("PCSX2", items.to_vec(), |item| *item);
        let gone_noted = chosen_installation_missing("pcsx2");
        set_in_memory_for_test("PCSX2", None);
        let unchosen = prefer_chosen_installation("PCSX2", items.to_vec(), |item| *item);
        assert_eq!(kept, vec![Found::Flatpak("net.pcsx2.PCSX2")]);
        // A chosen copy that has gone never lets another copy start.
        assert!(gone.is_empty());
        assert!(gone_noted);
        assert!(!chosen_installation_missing("pcsx2"));
        assert_eq!(unchosen, items.to_vec());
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

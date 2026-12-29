//! "Name my games by": which catalogue's names a person wants for their files,
//! for every system and for single ones.
//!
//! Only the *name offered* follows it. A file is still verified by its
//! contents alone, every list's own name stays on record, and changing the
//! choice renames nothing. It is read in one place, the naming decision
//! ([`crate::database::decide_dat_name`]); the planner never looks at it.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::model::DatEcosystem;
use super::release_names::only_a_number_apart;

/// Beside the list of DAT sources in the settings folder.
pub const NAMING_PREFERENCE_FILE: &str = "naming_preference.json";
/// Why a game gets no suggestion when the person keeps their own names.
pub const KEEPS_YOUR_NAMES: &str =
    "you chose to keep your own file names for this system, so no name is suggested";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NamesBy {
    /// The most authoritative list that has the file. A release number a file
    /// already carries stays.
    #[default]
    Automatic,
    NoIntro,
    NoIntroNumbered,
    Tosec,
    Redump,
    KeepMine,
}

/// One list's name for a file it matched by SHA-1 or SHA-256.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listed<'a> {
    pub provider: Option<DatEcosystem>,
    pub name: &'a str,
}

impl NamesBy {
    pub const ALL: [Self; 6] = [
        Self::Automatic,
        Self::NoIntro,
        Self::NoIntroNumbered,
        Self::Tosec,
        Self::Redump,
        Self::KeepMine,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "Automatic (best list for each game)",
            Self::NoIntro => "No-Intro",
            Self::NoIntroNumbered => "No-Intro with release numbers",
            Self::Tosec => "TOSEC",
            Self::Redump => "Redump",
            Self::KeepMine => "Keep my own file names",
        }
    }

    /// The one name of the chosen kind among `names`. `None`: the choice
    /// names no list, no such list has the file, or its lists differ.
    pub fn pick(self, names: &[Listed<'_>]) -> Option<usize> {
        let provider = match self {
            Self::Automatic | Self::KeepMine => return None,
            Self::NoIntro | Self::NoIntroNumbered => DatEcosystem::NoIntro,
            Self::Tosec => DatEcosystem::Tosec,
            Self::Redump => DatEcosystem::Redump,
        };
        let of_provider = |index: &usize| names[*index].provider == Some(provider);
        // `0123 - Game` beside `Game`: another list proves that the number is
        // not part of the title (as it is in `1942 - The Pacific Air War`).
        let numbered = |index: usize| {
            names.iter().any(|other| {
                names[index].name.len() > other.name.len()
                    && only_a_number_apart(names[index].name, other.name)
            })
        };
        let wanted: Vec<usize> = (0..names.len())
            .filter(of_provider)
            .filter(|index| match self {
                Self::NoIntro => !numbered(*index),
                Self::NoIntroNumbered => numbered(*index),
                _ => true,
            })
            .collect();
        let first = *wanted.first()?;
        wanted
            .iter()
            .all(|index| names[*index].name == names[first].name)
            .then_some(first)
    }
}

/// The saved choice. Anything a later EmuWiz added is written back unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamingPreference {
    #[serde(default)]
    pub all_systems: NamesBy,
    /// By system id; a system not listed follows `all_systems`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub systems: BTreeMap<String, NamesBy>,
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

fn system_id(system: &str) -> &str {
    crate::canonical_platform_for_alias(system).unwrap_or(system)
}

impl NamingPreference {
    pub fn for_system(&self, system: Option<&str>) -> NamesBy {
        system
            .and_then(|system| self.systems.get(system_id(system)))
            .copied()
            .unwrap_or(self.all_systems)
    }

    /// `None` lets the system follow the choice for all systems again.
    pub fn set_system(&mut self, system: &str, by: Option<NamesBy>) {
        let id = system_id(system).to_string();
        match by {
            Some(by) => self.systems.insert(id, by),
            None => self.systems.remove(&id),
        };
    }

    /// The saved choice; the default when nothing was saved. An unreadable
    /// file is an error, so that it is never replaced.
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.to_string()),
        }
    }

    /// The choice saved beside this list of DAT sources. One that cannot be
    /// read counts as "automatic"; the settings page says that it cannot.
    pub(crate) fn beside(dat_sources: &Path) -> Self {
        Self::load(&dat_sources.with_file_name(NAMING_PREFERENCE_FILE)).unwrap_or_else(|error| {
            log::warn!("the naming choice could not be read: {error}");
            Self::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(provider: DatEcosystem, name: &str) -> Listed<'_> {
        Listed {
            provider: Some(provider),
            name,
        }
    }

    #[test]
    fn each_choice_takes_its_own_lists_name_or_none() {
        let names = [
            listed(DatEcosystem::NoIntro, "0123 - Star Miner (Europe)"),
            listed(DatEcosystem::NoIntro, "Star Miner (Europe)"),
            listed(DatEcosystem::Tosec, "Star Miner (1988)(Acme)[0123]"),
        ];
        assert_eq!(NamesBy::NoIntro.pick(&names), Some(1));
        assert_eq!(NamesBy::NoIntroNumbered.pick(&names), Some(0));
        assert_eq!(NamesBy::Tosec.pick(&names), Some(2));
        for by in [NamesBy::Redump, NamesBy::Automatic, NamesBy::KeepMine] {
            assert_eq!(by.pick(&names), None);
        }
        // Only the plain list has it: no number is made up.
        assert_eq!(NamesBy::NoIntroNumbered.pick(&names[1..]), None);
        // A year in the title is no release number.
        let year = [listed(DatEcosystem::NoIntro, "1942 - The War (Europe)")];
        assert_eq!(NamesBy::NoIntro.pick(&year), Some(0));
        assert_eq!(NamesBy::NoIntroNumbered.pick(&year), None);
        // Two different names of the chosen kind: nothing is picked for the person.
        let two = [
            listed(DatEcosystem::Tosec, "Star Miner (1988)(Acme)[0123]"),
            listed(DatEcosystem::Tosec, "Star Miner (1988)(Acme)[a][0123]"),
        ];
        assert_eq!(NamesBy::Tosec.pick(&two), None);
    }

    #[test]
    fn a_system_follows_its_own_choice_and_an_unreadable_file_is_never_a_default() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(NAMING_PREFERENCE_FILE);
        assert_eq!(NamingPreference::load(&path).unwrap(), Default::default());
        std::fs::write(&path, r#"{"all_systems":"tosec","later":{"a":1}}"#).unwrap();
        let mut saved = NamingPreference::load(&path).unwrap();
        saved.set_system("Amiga", Some(NamesBy::NoIntroNumbered));
        assert_eq!(saved.for_system(Some("Amiga")), NamesBy::NoIntroNumbered);
        assert_eq!(saved.for_system(Some("N64")), NamesBy::Tosec);
        assert_eq!(saved.for_system(None), NamesBy::Tosec);
        let text = serde_json::to_string(&saved).unwrap();
        assert!(text.contains(r#""later":{"a":1}"#), "{text}");
        saved.set_system("Amiga", None);
        assert_eq!(saved.for_system(Some("Amiga")), NamesBy::Tosec);
        std::fs::write(&path, "{").unwrap();
        assert!(NamingPreference::load(&path).is_err());
    }
}

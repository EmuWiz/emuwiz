//! Which installed lists a system's games are checked against, and why each of
//! the others is not.
//!
//! It follows the rule automatic matching uses
//! ([`resolve_catalogue_for_platform`](super::catalogue_selection::resolve_catalogue_for_platform)
//! and the set the re-check builds from it): every enabled, checked, unchanged
//! single-file list of the system, and lists of extras beside at least one
//! game list. Reads configuration and file metadata, never a game.
use std::collections::BTreeMap;

use super::catalogue_recognition::{
    CatalogueRecognition, recognise_catalogue, tosec_system_platform,
};
use super::catalogue_selection::{
    CatalogueAvailability, CatalogueInventoryInputs, CatalogueRef, EvidenceValue,
    InstalledCatalogueSummary, canonical_platform_id, list_installed_catalogues,
};
use super::sources::DatSourceEntry;
use super::tosec_release_pack::classify_tosec_catalogue_name;

/// Why an installed list is not asked.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum LeftOut {
    Off,
    NeverValidated,
    Missing,
    Unreadable,
    NoChecksums,
    PackFolder,
    NotGames,
    NeedsReview,
    SeveralSystems,
    /// A system is set, but the list names another: matching refuses it.
    OtherSystem,
    /// Its name starts with the system, but not as a kind of list EmuWiz uses.
    SystemNotSet,
    /// Only lists of extras name the system: they are never used alone.
    OnlyExtras,
    /// More lists than are matched together: none of them is asked.
    TooMany,
}

impl LeftOut {
    /// The reason and what to do about it, in a sentence.
    pub fn words(&self) -> &'static str {
        match self {
            Self::Off => "Turned off. Turn it on in the list of catalogues to use it.",
            Self::NeverValidated => {
                "Not validated yet, or changed since. Press Validate in the list of catalogues."
            }
            Self::Missing => "Its file is not there now.",
            Self::Unreadable => "Its file could not be read as a catalogue.",
            Self::NoChecksums => "It has no checksums that game files can be compared with.",
            Self::PackFolder => {
                "A whole folder of catalogues is not used as one list. Add the lists inside it."
            }
            Self::NotGames => "Not a list of games (manuals, music or the like).",
            Self::NeedsReview => "It may fit, but you have to choose its system yourself.",
            Self::SeveralSystems => "It covers several systems at once.",
            Self::OtherSystem => {
                "The list itself names another system than the one set for it. Change its system."
            }
            Self::SystemNotSet => "No system is set for it. Set the system if it lists games.",
            Self::OnlyExtras => {
                "Extras only. They are used together with a game list, and there is none yet."
            }
            Self::TooMany => "Too many lists for this system, so none of them is used.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AskedList {
    pub name: String,
    /// A part of the system's games (homebrew, demos, compilations…).
    pub extras: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemLists {
    pub asked: Vec<AskedList>,
    pub left_out: Vec<(LeftOut, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConsultedLists {
    /// By canonical system id.
    pub systems: BTreeMap<String, SystemLists>,
    /// Lists that are not asked and name no one system.
    pub no_system: Vec<(LeftOut, String)>,
}

impl ConsultedLists {
    pub fn of(&self, platform: &str) -> SystemLists {
        let wanted = canonical_platform_id(platform).unwrap_or(platform);
        let mut all = SystemLists::default();
        for (system, lists) in &self.systems {
            if super::catalogue_recognition::same_platform(system, wanted) {
                all.asked.extend(lists.asked.iter().cloned());
                all.left_out.extend(lists.left_out.iter().cloned());
            }
        }
        all
    }
}

/// What the list's own header says, for one no system is set for.
fn recognised(entry: &DatSourceEntry) -> Option<(CatalogueRecognition, Option<&'static str>)> {
    let header = entry.health.current_header()?;
    let recognition = recognise_catalogue(header.name.as_deref(), header.ecosystem);
    // "Sinclair ZX Spectrum - Magazines": the system leads the name.
    let system = recognition.platform().or_else(|| {
        let system = classify_tosec_catalogue_name(header.name.as_deref()?).system;
        tosec_system_platform(&system).ok()
    });
    Some((recognition, system))
}

fn left_out(
    row: &InstalledCatalogueSummary,
    entry: Option<&DatSourceEntry>,
    recognition: Option<&CatalogueRecognition>,
    system: Option<&str>,
) -> Option<LeftOut> {
    if !row.enabled {
        return Some(LeftOut::Off);
    }
    match row.availability {
        CatalogueAvailability::Ready => {}
        CatalogueAvailability::AggregateFolder { .. } => return Some(LeftOut::PackFolder),
        CatalogueAvailability::NeedsValidation { .. } => return Some(LeftOut::NeverValidated),
        CatalogueAvailability::Missing { .. } | CatalogueAvailability::Unregistered { .. } => {
            return Some(LeftOut::Missing);
        }
        CatalogueAvailability::Corrupt { .. } | CatalogueAvailability::StaleManagedState { .. } => {
            return Some(LeftOut::Unreadable);
        }
    }
    if entry.is_some_and(|entry| entry.health.comparable_checksums == Some(false)) {
        return Some(LeftOut::NoChecksums);
    }
    if let Some(system) = system
        && row.capabilities.single_catalogue_1g1r
    {
        return recognition
            .is_some_and(|recognition| !recognition.allows_choice(system))
            .then_some(LeftOut::OtherSystem);
    }
    Some(match recognition {
        Some(CatalogueRecognition::NotGames { .. }) => LeftOut::NotGames,
        Some(CatalogueRecognition::NeedsReview { .. }) => LeftOut::NeedsReview,
        Some(CatalogueRecognition::SeveralSystems | CatalogueRecognition::Ambiguous { .. }) => {
            LeftOut::SeveralSystems
        }
        _ => LeftOut::SystemNotSet,
    })
}

pub fn consulted_lists(inputs: CatalogueInventoryInputs<'_>) -> ConsultedLists {
    let mut found = ConsultedLists::default();
    let mut older_parts = std::collections::BTreeSet::new();
    for row in list_installed_catalogues(inputs) {
        let entry = match &row.reference {
            CatalogueRef::Local { source_id, .. } => inputs.local_registry.get(source_id),
            // Managed: a BIOS list, and one that was never installed, are not
            // lists a person would expect to be asked.
            CatalogueRef::ManagedCurrent { .. } => {
                if !row.capabilities.single_catalogue_1g1r
                    && !matches!(
                        row.availability,
                        CatalogueAvailability::StaleManagedState { .. }
                    )
                {
                    continue;
                }
                None
            }
        };
        let set = match &row.platform {
            EvidenceValue::Assigned(system) | EvidenceValue::Confirmed(system) => {
                Some(canonical_platform_id(system).map_or_else(|| system.clone(), str::to_owned))
            }
            _ => None,
        };
        let own = entry.and_then(recognised);
        let why = left_out(
            &row,
            entry,
            own.as_ref().map(|(recognition, _)| recognition),
            set.as_deref(),
        );
        let system = set.or_else(|| own.and_then(|(_, system)| system.map(str::to_owned)));
        match (system, why) {
            (Some(system), None) => {
                let origin = entry.and_then(|entry| entry.origin.as_deref());
                if super::older_entries::is_older_part(origin) {
                    older_parts.insert(row.display_name.clone());
                }
                found
                    .systems
                    .entry(system)
                    .or_default()
                    .asked
                    .push(AskedList {
                        extras: entry.is_some_and(|entry| entry.platform.is_none()),
                        name: row.display_name,
                    });
            }
            (Some(system), Some(why)) => found
                .systems
                .entry(system)
                .or_default()
                .left_out
                .push((why, row.display_name)),
            (None, why) => found
                .no_system
                .push((why.unwrap_or(LeftOut::SystemNotSet), row.display_name)),
        }
    }
    for lists in found.systems.values_mut() {
        // As the check does: what is left of older revisions goes first.
        if lists.asked.len() > super::reaudit::MAX_CATALOGUES_PER_SYSTEM {
            let (older, asked) = std::mem::take(&mut lists.asked)
                .into_iter()
                .partition::<Vec<_>, _>(|list| older_parts.contains(&list.name));
            lists.asked = asked;
            lists
                .left_out
                .extend(older.into_iter().map(|list| (LeftOut::TooMany, list.name)));
        }
        let none_of_them = if lists.asked.iter().all(|list| list.extras) {
            Some(LeftOut::OnlyExtras)
        } else if lists.asked.len() > super::reaudit::MAX_CATALOGUES_PER_SYSTEM {
            Some(LeftOut::TooMany)
        } else {
            None
        };
        if let Some(why) = none_of_them {
            let asked = std::mem::take(&mut lists.asked);
            lists
                .left_out
                .extend(asked.into_iter().map(|list| (why.clone(), list.name)));
        }
        lists.asked.sort();
        lists.left_out.sort();
    }
    found.no_system.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::limits::DatLimits;
    use crate::dat::managed_sources::ManagedDatSources;
    use crate::dat::sources::{DatSourceKind, DatSourceRegistry, validate_dat_source};
    use std::path::Path;

    struct Lists {
        folder: tempfile::TempDir,
        registry: DatSourceRegistry,
    }

    impl Lists {
        fn new() -> Self {
            Self {
                folder: tempfile::tempdir().unwrap(),
                registry: DatSourceRegistry::new(),
            }
        }

        fn add(&mut self, name: &str, change: impl FnOnce(&mut DatSourceEntry)) {
            let id = format!("list-{}", self.registry.entries().len());
            let path = self.folder.path().join(format!("{id}.dat"));
            std::fs::write(
                &path,
                format!(
                    "<?xml version=\"1.0\"?>\n<datafile><header><name>{name}</name></header>\
                     <game name=\"A\"><rom name=\"a.tap\" size=\"1\" crc=\"00000001\" \
                     sha1=\"{}\"/></game></datafile>",
                    "a".repeat(40)
                ),
            )
            .unwrap();
            let mut entry =
                DatSourceEntry::new(id, name.to_owned(), path.clone(), DatSourceKind::File);
            entry.enabled = true;
            let (report, _) = validate_dat_source(&entry, DatLimits::default());
            entry.health = report.to_health(&path, DatSourceKind::File);
            change(&mut entry);
            self.registry.add(entry).unwrap();
        }

        fn consulted(&self) -> ConsultedLists {
            consulted_lists(CatalogueInventoryInputs {
                local_registry: &self.registry,
                managed_sources: &ManagedDatSources::default(),
                managed_root: Path::new("/nonexistent"),
                limits: DatLimits::default(),
            })
        }
    }

    const GAMES: &str = "Sinclair ZX Spectrum - Games - [TAP]";
    const DEMOS: &str = "Sinclair ZX Spectrum - Demos - [TAP]";

    fn spectrum(entry: &mut DatSourceEntry) {
        entry.platform = Some("ZX Spectrum".into());
    }

    #[test]
    fn every_list_of_the_system_is_asked_or_says_why_not() {
        let mut lists = Lists::new();
        lists.add(GAMES, spectrum);
        lists.add(DEMOS, |_| {});
        lists.add("Sinclair ZX Spectrum - Magazines - [TAP]", |_| {});
        lists.add("Sinclair ZX Spectrum - Games - [TZX]", |entry| {
            spectrum(entry);
            entry.enabled = false;
        });
        lists.add("Sinclair ZX Spectrum - Games - [Z80]", |entry| {
            spectrum(entry);
            entry.health = Default::default();
        });
        let of = lists.consulted().of("ZX Spectrum");
        let asked: Vec<(&str, bool)> = of
            .asked
            .iter()
            .map(|list| (list.name.as_str(), list.extras))
            .collect();
        assert_eq!(asked, [(DEMOS, true), (GAMES, false)]);
        let why: Vec<&LeftOut> = of.left_out.iter().map(|(why, _)| why).collect();
        assert_eq!(why.len(), 3, "{why:?}");
        assert!(why.contains(&&LeftOut::Off));
        assert!(why.contains(&&LeftOut::NeverValidated));
    }

    #[test]
    fn what_is_asked_is_what_matching_uses() {
        use crate::dat::catalogue_selection::{
            CatalogueResolveError, resolve_catalogue_for_platform,
        };
        let mut lists = Lists::new();
        lists.add(GAMES, spectrum);
        lists.add(DEMOS, |_| {});
        lists.add("Sinclair ZX Spectrum - Games - [TZX]", |entry| {
            spectrum(entry);
            entry.enabled = false;
        });
        let found = resolve_catalogue_for_platform(
            "ZX Spectrum",
            CatalogueInventoryInputs {
                local_registry: &lists.registry,
                managed_sources: &ManagedDatSources::default(),
                managed_root: Path::new("/nonexistent"),
                limits: DatLimits::default(),
            },
        );
        let Err(CatalogueResolveError::MultipleCandidates { candidates, .. }) = found else {
            panic!("{found:?}");
        };
        let mut used: Vec<String> = candidates.into_iter().map(|c| c.display_name).collect();
        used.sort();
        let asked: Vec<String> = lists
            .consulted()
            .of("ZX Spectrum")
            .asked
            .into_iter()
            .map(|list| list.name)
            .collect();
        assert_eq!(asked, used);
    }

    #[test]
    fn a_list_set_to_another_system_than_it_names_is_not_shown_as_asked() {
        let mut lists = Lists::new();
        lists.add(GAMES, spectrum);
        lists.add("Commodore C64 - Games - [D64]", spectrum);
        let of = lists.consulted().of("ZX Spectrum");
        assert_eq!(of.asked.len(), 1);
        assert_eq!(of.left_out[0].0, LeftOut::OtherSystem);
    }

    #[test]
    fn extras_alone_are_left_out_and_say_so() {
        let mut lists = Lists::new();
        lists.add(DEMOS, |_| {});
        let of = lists.consulted().of("ZX Spectrum");
        assert!(of.asked.is_empty());
        assert_eq!(of.left_out, [(LeftOut::OnlyExtras, DEMOS.to_owned())]);
    }

    #[test]
    fn a_whole_pack_folder_is_named_although_it_has_no_system() {
        let mut lists = Lists::new();
        let pack = lists.folder.path().join("pack");
        std::fs::create_dir(&pack).unwrap();
        let mut entry = DatSourceEntry::new(
            "pack".into(),
            "A whole pack".into(),
            pack,
            DatSourceKind::Folder,
        );
        entry.enabled = true;
        lists.registry.add(entry).unwrap();
        assert_eq!(
            lists.consulted().no_system,
            [(LeftOut::PackFolder, "A whole pack".to_owned())]
        );
    }
}

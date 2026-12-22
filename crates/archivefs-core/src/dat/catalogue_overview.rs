//! What the catalogue list holds and what of it is in use, counted once, so
//! that every page says the same.
//!
//! Counts come from the saved catalogue list and the imported packs. No
//! catalogue is read; only whether a file is still there is asked, through
//! the caller, because that can take long on a drive that does not answer.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use super::model::DatEcosystem;
use super::sources::recognition::{CatalogueUse, recognition_rows};
use super::sources::{DatHealthState, DatSourceEntry, DatSourceRegistry};
use super::tosec_release_pack::PersistedTosecPack;

/// The catalogues of one provider in the list, whichever way they came in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderInUse {
    pub catalogues: usize,
    pub switched_on: usize,
    /// Of those switched on: a system is set.
    pub with_system: usize,
    pub without_system: usize,
    pub systems: BTreeSet<String>,
}

/// A switched-off entry whose file is gone: left from a folder that was moved
/// or removed. It is no error and nothing is lost with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OldEntry {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    /// The highest folder on its path that is no longer there.
    pub missing_folder: PathBuf,
    /// Where a catalogue with the same file name is now, in words.
    pub elsewhere: Option<String>,
}

/// A switched-on catalogue that cannot be used as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueProblem {
    pub id: String,
    pub name: String,
    pub what: ProblemKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProblemKind {
    /// Its file is not there.
    Missing,
    /// Its file could not be read or is not a catalogue.
    Unusable,
    /// Its header names something else than the system set for it.
    WrongSystem,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogueOverview {
    /// Catalogue files in the imported packs, used or not.
    pub in_packs: usize,
    /// Catalogues in the list EmuWiz works from.
    pub in_list: usize,
    pub switched_on: usize,
    /// Of those switched on: read and checked, or still to be.
    pub checked: usize,
    pub to_check: usize,
    /// Of those switched on: a system is set, or none is.
    pub with_system: usize,
    pub without_system: usize,
    /// The library's games are checked against these.
    pub in_use: usize,
    /// The systems of those in use.
    pub systems: BTreeSet<String>,
    pub no_intro: ProviderInUse,
    pub problems: Vec<CatalogueProblem>,
    pub old_entries: Vec<OldEntry>,
}

/// Whether this is one of No-Intro's lists: its own header says so, or it was
/// imported from a No-Intro pack.
fn is_no_intro(entry: &DatSourceEntry) -> bool {
    entry
        .health
        .header
        .as_ref()
        .and_then(|header| header.ecosystem)
        == Some(DatEcosystem::NoIntro)
        || entry
            .origin
            .as_deref()
            .is_some_and(|origin| origin.contains("No-Intro pack"))
}

/// The highest folder above `path` that is gone.
fn missing_folder(path: &Path, is_gone: &dyn Fn(&Path) -> bool) -> PathBuf {
    path.ancestors()
        .skip(1)
        .filter(|folder| !folder.as_os_str().is_empty())
        .take_while(|folder| is_gone(folder))
        .last()
        .unwrap_or(path)
        .to_path_buf()
}

fn file_name(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_string_lossy().to_lowercase())
}

/// Counts the list. `is_gone` answers whether a path is certainly not there:
/// a drive that does not answer is not "gone".
pub fn catalogue_overview(
    registry: &DatSourceRegistry,
    packs: &[PersistedTosecPack],
    is_gone: &dyn Fn(&Path) -> bool,
) -> CatalogueOverview {
    let mut overview = CatalogueOverview {
        in_packs: packs.iter().map(|pack| pack.dats.len()).sum(),
        in_list: registry.entries().len(),
        ..Default::default()
    };
    let uses: BTreeMap<String, (CatalogueUse, Option<String>)> = recognition_rows(registry)
        .into_iter()
        .map(|row| {
            let used = row.catalogue_use();
            (row.source_id, (used, row.assigned))
        })
        .collect();
    let mut old = Vec::new();
    let mut present: HashMap<String, String> = HashMap::new();
    for entry in registry.entries() {
        let (used, system) = uses.get(&entry.id).cloned().unwrap_or_default();
        let no_intro = is_no_intro(entry);
        if no_intro {
            overview.no_intro.catalogues += 1;
        }
        let state = entry.health.state();
        // Only what the last check could not read, or a list nobody uses, is
        // looked for: the others were there.
        let gone = (!entry.enabled || state == DatHealthState::Unreadable) && is_gone(&entry.path);
        if !gone
            && state != DatHealthState::Unreadable
            && let Some(name) = file_name(&entry.path)
        {
            present.entry(name).or_insert_with(|| {
                format!(
                    "in your catalogue list as \u{201c}{}\u{201d}",
                    entry.display_name
                )
            });
        }
        if !entry.enabled {
            if gone {
                old.push(entry);
            }
            continue;
        }
        overview.switched_on += 1;
        if state == DatHealthState::NotChecked || used == CatalogueUse::NotChecked {
            overview.to_check += 1;
        } else {
            overview.checked += 1;
        }
        if used == CatalogueUse::InUse {
            overview.in_use += 1;
            overview.systems.extend(system.clone());
        }
        let problem = if gone {
            Some(ProblemKind::Missing)
        } else if matches!(state, DatHealthState::Invalid | DatHealthState::Unreadable) {
            Some(ProblemKind::Unusable)
        } else if matches!(used, CatalogueUse::Refused { .. }) {
            Some(ProblemKind::WrongSystem)
        } else {
            None
        };
        if let Some(what) = problem {
            overview.problems.push(CatalogueProblem {
                id: entry.id.clone(),
                name: entry.display_name.clone(),
                what,
            });
        }
        let has_system = system.is_some();
        overview.with_system += usize::from(has_system);
        overview.without_system += usize::from(!has_system);
        if no_intro {
            let provider = &mut overview.no_intro;
            provider.switched_on += 1;
            provider.with_system += usize::from(has_system);
            provider.without_system += usize::from(!has_system);
            provider.systems.extend(system);
        }
    }
    if !old.is_empty() {
        for pack in packs {
            // A pack whose own folder is gone holds nothing to point at.
            if is_gone(&pack.root_path) {
                continue;
            }
            for name in pack
                .dats
                .iter()
                .filter_map(|dat| file_name(&dat.relative_path))
            {
                present.insert(name, "in a pack you have imported".to_string());
            }
        }
    }
    overview.old_entries = old
        .into_iter()
        .map(|entry| OldEntry {
            id: entry.id.clone(),
            name: entry.display_name.clone(),
            path: entry.path.clone(),
            missing_folder: missing_folder(&entry.path, is_gone),
            elsewhere: file_name(&entry.path).and_then(|name| present.get(&name).cloned()),
        })
        .collect();
    overview
        .problems
        .sort_by(|a, b| a.what.cmp(&b.what).then_with(|| a.name.cmp(&b.name)));
    overview
}

/// The date in a provider's own version text, as `2023-10-12`.
/// No-Intro writes `20231012-123456`, TOSEC `2025-03-13`.
pub fn catalogue_date(version: &str) -> Option<String> {
    let digits: String = version
        .chars()
        .filter(|c| *c != '-')
        .take_while(char::is_ascii_digit)
        .take(8)
        .collect();
    let number = |from: usize, to: usize| digits.get(from..to)?.parse::<u32>().ok();
    let (year, month, day) = (number(0, 4)?, number(4, 6)?, number(6, 8)?);
    ((1980..2200).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day))
        .then(|| format!("{year:04}-{month:02}-{day:02}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::sources::DatSourceKind;
    use crate::dat::tosec_release_pack::inventory_release_pack;

    fn entry(id: &str, path: &Path, enabled: bool, platform: Option<&str>) -> DatSourceEntry {
        let mut entry = DatSourceEntry::new(
            id.to_string(),
            id.to_string(),
            path.to_path_buf(),
            DatSourceKind::File,
        );
        entry.enabled = enabled;
        entry.set_platform_by_person(platform.map(str::to_string));
        entry
    }

    #[test]
    fn old_switched_off_entries_are_no_errors_and_name_where_the_same_list_is() {
        let temp = tempfile::tempdir().unwrap();
        let pack_folder = temp.path().join("new pack/TOSEC");
        std::fs::create_dir_all(&pack_folder).unwrap();
        let name = "Atari ST - Games - [ST] (TOSEC-v2025-01-01_CM).dat";
        std::fs::write(pack_folder.join(name), "<datafile/>").unwrap();
        let inventory = inventory_release_pack(&temp.path().join("new pack")).unwrap();
        let pack = PersistedTosecPack {
            pack_id: inventory.pack_id,
            root_path: inventory.pack_root,
            imported_unix_seconds: 1,
            selections: Default::default(),
            ticked_dats: Default::default(),
            away_dats: Vec::new(),
            news: Vec::new(),
            dats: inventory.dats,
        };
        let here = |name: &str| {
            let path = temp.path().join(name);
            std::fs::write(&path, "<datafile/>").unwrap();
            path
        };
        let gone = temp.path().join("TOSEC/old");
        let mut set = entry("gb", &here("gb.dat"), true, Some("GameBoy"));
        set.origin = Some("browser-assisted No-Intro pack import".into());
        let mut unset = entry("unset", &here("unset.dat"), true, None);
        unset.origin = set.origin.clone();
        let mut lost = entry("lost", &gone.join("lost.dat"), true, None);
        lost.health.state = Some(DatHealthState::Unreadable);
        let mut registry = DatSourceRegistry::new();
        for entry in [
            set,
            unset,
            lost,
            entry("old", &gone.join(name), false, None),
            entry("older", &gone.join("only here.dat"), false, None),
            entry("off", &here("off.dat"), false, None),
        ] {
            registry.put_back(entry).unwrap();
        }
        let seen = catalogue_overview(&registry, &[pack], &|path| !path.exists());
        assert_eq!((seen.in_packs, seen.in_list, seen.switched_on), (1, 6, 3));
        assert_eq!((seen.with_system, seen.without_system), (1, 2));
        assert_eq!(seen.checked + seen.to_check, seen.switched_on);
        assert_eq!(seen.no_intro.catalogues, 2);
        assert_eq!(seen.no_intro.with_system, 1);
        assert_eq!(seen.no_intro.without_system, 1);
        assert_eq!(seen.no_intro.systems.len(), 1);
        // Only the switched-on one is a problem.
        let problems: Vec<_> = seen.problems.iter().map(|p| (&*p.id, p.what)).collect();
        assert_eq!(problems, [("lost", ProblemKind::Missing)]);
        let old: Vec<_> = seen
            .old_entries
            .iter()
            .map(|old| (&*old.id, old.elsewhere.is_some()))
            .collect();
        assert_eq!(old, [("old", true), ("older", false)]);
        for old in &seen.old_entries {
            assert_eq!(old.missing_folder, temp.path().join("TOSEC"));
        }
        // A drive that does not answer is not "gone".
        let silent = catalogue_overview(&registry, &[], &|_| false);
        assert!(silent.old_entries.is_empty());
    }

    #[test]
    fn a_catalogue_date_comes_from_the_providers_version_only() {
        assert_eq!(
            catalogue_date("20231012-123456").as_deref(),
            Some("2023-10-12")
        );
        assert_eq!(catalogue_date("2025-03-13").as_deref(), Some("2025-03-13"));
        for other in ["", "0.271", "20231399", "v1", "2023"] {
            assert_eq!(catalogue_date(other), None, "{other}");
        }
    }
}

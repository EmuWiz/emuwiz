//! What the catalogue list holds and what of it is in use, counted once, so
//! that every page says the same.
//!
//! Counts come from the saved catalogue list and the imported packs. No
//! catalogue is read; only whether a file is still there is asked, through
//! the caller, because that can take long on a drive that does not answer.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use super::catalogue_recognition::CatalogueRecognition;
use super::model::DatEcosystem;
use super::sources::recognition::{
    CatalogueUse, RecognitionState, recognition_rows, recognition_state,
};
use super::sources::{DatHealthState, DatSourceEntry, DatSourceKind, DatSourceRegistry};
use super::tosec_release_pack::PersistedTosecPack;

/// The catalogues of one provider in the list, whichever way they came in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderInUse {
    pub catalogues: usize,
    pub switched_on: usize,
    /// Of those switched on: a system is set.
    pub with_system: usize,
    pub without_system: usize,
    /// The systems a switched-on one is set to.
    pub systems: BTreeSet<String>,
    /// Games are checked against these.
    pub in_use: usize,
    /// The oldest and the newest date in the names of those in use.
    pub dates: Option<(String, String)>,
    /// The entries of those in use whose name gives no date.
    pub undated: Vec<String>,
}

impl ProviderInUse {
    /// Takes up the date of one in use.
    pub fn add_date(&mut self, date: String) {
        let (oldest, newest) = self
            .dates
            .take()
            .unwrap_or_else(|| (date.clone(), date.clone()));
        self.dates = Some((oldest.min(date.clone()), newest.max(date)));
    }

    /// Dates what the names left undated: `version` is what the provider
    /// wrote in the catalogue of that entry.
    pub fn date_from_versions(&mut self, version: impl Fn(&str) -> Option<String>) {
        for id in std::mem::take(&mut self.undated) {
            match version(&id).and_then(|version| catalogue_date(&version)) {
                Some(date) => self.add_date(date),
                None => self.undated.push(id),
            }
        }
    }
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
    /// Where its file is expected.
    pub path: PathBuf,
    pub what: ProblemKind,
    /// For a catalogue set to the wrong system: the one system its header
    /// names for certain, which the person can press to use.
    pub names_system: Option<String>,
}

/// A catalogue without a system whose header names systems, but not in a way
/// EmuWiz may settle by itself (extras, several systems, to be reviewed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemChoice {
    pub id: String,
    pub name: String,
    pub systems: Vec<String>,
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

/// A catalogue that would check games of `system` if it were switched on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchedOff {
    pub id: String,
    pub name: String,
    pub system: String,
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
    /// Of those switched on: new, and never looked at yet. Until then they
    /// check no game.
    pub new: usize,
    /// Of those switched on: a system is set, or none is.
    pub with_system: usize,
    pub without_system: usize,
    /// The library's games are checked against these.
    pub in_use: usize,
    /// The systems of those in use.
    pub systems: BTreeSet<String>,
    pub no_intro: ProviderInUse,
    pub problems: Vec<CatalogueProblem>,
    /// Of those without a system: the ones a person could settle.
    pub choices: Vec<SystemChoice>,
    /// Of those without a system: the ones whose header names it for certain.
    /// Not one whose system the person took away.
    pub certain: Vec<SystemChoice>,
    pub old_entries: Vec<OldEntry>,
    /// Switched off, with their file there and a known system.
    pub switched_off: Vec<SwitchedOff>,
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
    let mut off: HashMap<String, String> = HashMap::new();
    let uses: BTreeMap<String, (CatalogueUse, Option<String>)> = recognition_rows(registry)
        .into_iter()
        .map(|row| {
            let used = row.catalogue_use();
            let recognised = match &row.state {
                RecognitionState::Recognised(CatalogueRecognition::Games { platform }) => {
                    Some((*platform).to_string())
                }
                _ => None,
            };
            if used == CatalogueUse::SwitchedOff
                && let Some(system) = row.assigned.clone().or(recognised)
            {
                off.insert(row.source_id.clone(), system);
            }
            if used == CatalogueUse::NoSystem
                && row.assigned.is_none()
                && let RecognitionState::Recognised(recognised) = &row.state
            {
                if let CatalogueRecognition::Games { platform } = recognised
                    && registry
                        .get(&row.source_id)
                        .is_some_and(|entry| !entry.automatic_system_declined)
                {
                    overview.certain.push(SystemChoice {
                        id: row.source_id.clone(),
                        name: row.display_name.clone(),
                        systems: vec![(*platform).to_string()],
                    });
                }
                let systems: Vec<String> = match recognised {
                    CatalogueRecognition::Extras { platform, .. }
                    | CatalogueRecognition::NeedsReview { platform, .. } => {
                        vec![(*platform).to_string()]
                    }
                    CatalogueRecognition::Ambiguous { platforms } => {
                        platforms.iter().map(|one| (*one).to_string()).collect()
                    }
                    _ => Vec::new(),
                };
                if !systems.is_empty() {
                    overview.choices.push(SystemChoice {
                        id: row.source_id.clone(),
                        name: row.display_name.clone(),
                        systems,
                    });
                }
            }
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
            } else if let Some(system) = off.remove(&entry.id) {
                overview.switched_off.push(SwitchedOff {
                    id: entry.id.clone(),
                    name: entry.display_name.clone(),
                    system,
                });
            }
            continue;
        }
        // A folder nobody has looked into yet: whether it holds catalogues is
        // not known, and it checks no game.
        if entry.kind == DatSourceKind::Folder
            && state == DatHealthState::NotChecked
            && system.is_none()
        {
            overview.in_list -= 1;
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
        if state == DatHealthState::NotChecked
            && entry.kind == DatSourceKind::File
            && !is_gone(&entry.path)
        {
            overview.new += 1;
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
                path: entry.path.clone(),
                what,
                names_system: match (what, recognition_state(entry)) {
                    (
                        ProblemKind::WrongSystem,
                        RecognitionState::Recognised(CatalogueRecognition::Games { platform }),
                    ) => Some(platform.to_string()),
                    _ => None,
                },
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
            if used == CatalogueUse::InUse {
                provider.in_use += 1;
                match date_in_name(&entry.path) {
                    Some(date) => provider.add_date(date),
                    None => provider.undated.push(entry.id.clone()),
                }
            }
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

/// Where the old entries below `gone` are in the folder the person chose in
/// its place: the entry, and its path there. The chosen folder may be the
/// moved one itself, or one above or below it. `is_there` asks the disk.
pub fn found_again(
    old: &[OldEntry],
    gone: &Path,
    chosen: &Path,
    is_there: &dyn Fn(&Path) -> bool,
) -> Vec<(String, PathBuf)> {
    old.iter()
        .filter(|entry| entry.missing_folder == gone)
        .filter_map(|entry| {
            let from = gone.parent().unwrap_or(gone);
            let parts: Vec<_> = entry.path.strip_prefix(from).ok()?.components().collect();
            // The entry was that folder itself.
            let itself = (entry.path == gone).then(|| chosen.to_path_buf());
            (0..parts.len())
                .map(|skip| {
                    parts[skip..]
                        .iter()
                        .fold(chosen.to_path_buf(), |path, part| path.join(part))
                })
                .chain(itself)
                .find(|path| is_there(path))
                .map(|path| (entry.id.clone(), path))
        })
        .collect()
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

/// The date No-Intro puts in a catalogue's file name, as in
/// `Nintendo - Game Boy (20231012-123456).dat`.
fn date_in_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    name.rsplit('(')
        .filter_map(|part| part.split_once(')'))
        .find_map(|(inside, _)| catalogue_date(inside))
}

#[cfg(test)]
mod tests {
    use super::*;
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
            entry("off-gb", &here("off-gb.dat"), false, Some("GameBoy")),
        ] {
            registry.put_back(entry).unwrap();
        }
        let seen = catalogue_overview(&registry, &[pack], &|path| !path.exists());
        assert_eq!((seen.in_packs, seen.in_list, seen.switched_on), (1, 7, 3));
        // One without a system could not check a game, and an old one is gone.
        assert_eq!(seen.switched_off.len(), 1, "{:?}", seen.switched_off);
        assert_eq!(seen.switched_off[0].id, "off-gb");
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
    fn old_entries_are_found_in_the_folder_chosen_for_the_one_that_is_gone() {
        let gone = Path::new("/mnt/Pack (2025)");
        let old = |id: &str, path: &str| OldEntry {
            id: id.into(),
            name: id.into(),
            path: path.into(),
            missing_folder: gone.into(),
            elsewhere: None,
        };
        let entries = [
            old("atom", "/mnt/Pack (2025)/TOSEC/Atom"),
            old("st", "/mnt/Pack (2025)/TOSEC/ST"),
            OldEntry {
                missing_folder: "/other".into(),
                ..old("not asked", "/other/Atom")
            },
        ];
        let there = |path: &Path| path == Path::new("/data/Pack (2025)/TOSEC/Atom");
        // The moved folder, the one above it and the one below it all do.
        for chosen in ["/data/Pack (2025)", "/data", "/data/Pack (2025)/TOSEC"] {
            assert_eq!(
                found_again(&entries, gone, Path::new(chosen), &there),
                vec![(
                    "atom".to_string(),
                    PathBuf::from("/data/Pack (2025)/TOSEC/Atom")
                )],
                "{chosen}"
            );
        }
        assert!(found_again(&entries, gone, Path::new("/elsewhere"), &there).is_empty());
    }

    #[test]
    fn a_catalogue_date_is_found_in_the_file_name() {
        let date = |name: &str| date_in_name(Path::new(name));
        assert_eq!(
            date("/x/Nintendo - Game Boy (Private) (20231012-123456).dat").as_deref(),
            Some("2023-10-12")
        );
        assert_eq!(date("/x/Nintendo - Game Boy (Private).dat"), None);
        assert_eq!(date("/20231012/Nintendo - Game Boy.dat"), None);

        let mut have = ProviderInUse {
            undated: vec!["a".into(), "b".into(), "c".into()],
            ..ProviderInUse::default()
        };
        have.date_from_versions(|id| match id {
            "a" => Some("20250301-1".into()),
            "b" => Some("20231012-2".into()),
            _ => None,
        });
        assert_eq!(have.dates, Some(("2023-10-12".into(), "2025-03-01".into())));
        assert_eq!(have.undated, ["c"]);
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

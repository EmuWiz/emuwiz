//! What starting to use an imported pack changes in the catalogue list, told
//! before anything is changed.
use std::collections::BTreeMap;
use std::path::Path;

use super::{TosecPackDat, strip_tosec_version_marker};
use crate::dat::sources::{DatSourceEntry, DatSourceOwnership};
use crate::dat::tosec_system_projection::{PlatformForTosecSystem, platform_for_tosec_system};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackChange {
    /// Catalogues that come to the list and replace nothing.
    pub added: usize,
    /// Newer versions of catalogues in the list; those go.
    pub newer: usize,
    /// Exactly the same as one an earlier pack put in the list; that one goes.
    pub same: usize,
    /// Of the added ones: for a system that has a catalogue already, or whose
    /// system is not certain. A second catalogue can change a result. One that
    /// is switched off counts too: the person decided about that system.
    pub beside_others: usize,
    /// The list holds catalogues of an imported pack.
    pub pack_in_list: bool,
    /// The systems of the added ones, each once, where they are certain.
    pub systems: Vec<&'static str>,
}

impl PackChange {
    /// Nothing in the list is replaced and no result can change: EmuWiz may
    /// use the pack without asking.
    pub fn only_adds(&self) -> bool {
        self.added > 0
            && self.newer == 0
            && self.same == 0
            && self.beside_others == 0
            && !self.pack_in_list
    }
}

/// The catalogues of a new release by name, to find what each replaces.
pub(super) struct ByName<'a, T>(BTreeMap<String, Vec<(&'a str, &'a Path, T)>>);

impl<'a, T: Copy> ByName<'a, T> {
    pub(super) fn new(newer: impl Iterator<Item = (&'a str, &'a Path, T)>) -> Self {
        let mut names: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for one in newer {
            names
                .entry(strip_tosec_version_marker(one.0))
                .or_default()
                .push(one);
        }
        Self(names)
    }

    /// The newer version of this older catalogue. Only for exactly the same
    /// name, held once, in the same part of TOSEC, and not older. In any doubt
    /// `None`: both are kept.
    pub(super) fn newer_version_of(&self, name: &str, path: &Path) -> Option<T> {
        self.version_of(name, path).map(|(_, found)| found)
    }

    fn version_of(&self, name: &str, path: &Path) -> Option<(&'a str, T)> {
        let [(new_name, new_path, found)] =
            self.0.get(&strip_tosec_version_marker(name))?.as_slice()
        else {
            return None;
        };
        let part = |path: &Path| {
            path.components()
                .map(|part| part.as_os_str().to_string_lossy().to_ascii_uppercase())
                .find(|part| matches!(part.as_str(), "TOSEC" | "TOSEC-ISO" | "TOSEC-PIX"))
        };
        if let (Some(old), Some(new)) = (part(path), part(new_path))
            && old != new
        {
            return None;
        }
        (release_date(new_name)? >= release_date(name)?).then_some((*new_name, *found))
    }
}

/// One entry of the catalogue list, as far as [`replaced`] looks at it.
pub(super) struct Listed<'a> {
    pub ownership: &'a DatSourceOwnership,
    pub name: &'a str,
    pub origin: Option<&'a str>,
}

/// An entry that makes way for a catalogue of the pack being taken into use.
pub(super) struct Replaced<T> {
    /// Its place in the list.
    pub at: usize,
    pub by: T,
    /// Not a newer version but exactly the same file.
    pub same: bool,
}

/// Which entries of the list make way for pack `new_id`. The page counts with
/// this and using the pack removes with this, so they cannot disagree.
///
/// Only entries that an earlier TOSEC pack put there, also when the record of
/// that import is gone. The catalogue of the new pack must be a later version,
/// or of the same day and provably the same file. Everything else stays: what
/// the person added, and one of the same day whose content differs or is not
/// known.
pub(super) fn replaced<'a, T: Copy>(
    new_id: &str,
    new: &ByName<'a, T>,
    digest_of: impl Fn(T) -> Option<&'a str>,
    list: impl Iterator<Item = Listed<'a>>,
) -> Vec<Replaced<T>> {
    list.enumerate()
        .filter_map(|(at, entry)| {
            let (owner, path) = entry.ownership.imported_tosec_release_pack()?;
            if owner == new_id {
                return None;
            }
            let (new_name, by) = new.version_of(entry.name, path)?;
            let same = release_date(new_name) == release_date(entry.name);
            if same && digest_of(by)? != noted_digest(entry.origin?)? {
                return None;
            }
            Some(Replaced { at, by, same })
        })
        .collect()
}

/// The SHA-256 that `TosecDatProvenance::summary` notes in the origin of an
/// entry.
pub(super) fn noted_digest(origin: &str) -> Option<&str> {
    origin.split("; sha256 ").skip(1).find_map(|rest| {
        let (digest, _) = rest.split_once(';')?;
        (digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then_some(digest)
    })
}

/// `2025-03-13` of `Name (TOSEC-v2025-03-13_CM)`.
pub(super) fn release_date(name: &str) -> Option<&str> {
    let marker = &name[name.rfind("(TOSEC-v")? + "(TOSEC-v".len()..];
    let date = marker.get(..10)?;
    date.bytes()
        .enumerate()
        .all(|(at, byte)| match at {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        })
        .then_some(date)
}

/// What using `selected` of the pack changes in `list`. Reads no file.
pub fn pack_change<'a>(
    pack_id: &str,
    selected: impl Iterator<Item = &'a TosecPackDat>,
    list: &[DatSourceEntry],
) -> PackChange {
    let selected: Vec<&TosecPackDat> = selected.collect();
    let by_name = ByName::new(selected.iter().enumerate().map(|(index, dat)| {
        (
            dat.raw_catalogue_name.as_str(),
            dat.relative_path.as_path(),
            index,
        )
    }));
    let mut change = PackChange::default();
    let mut newer = vec![false; selected.len()];
    let mut same = vec![false; selected.len()];
    let mut have = vec![false; selected.len()];
    let mut systems: Vec<&str> = Vec::new();
    for entry in list {
        if let Some((owner, path)) = entry.ownership.imported_tosec_release_pack() {
            change.pack_in_list = true;
            let of_this = |dat: &&TosecPackDat| owner == pack_id && dat.relative_path == *path;
            if let Some(index) = selected.iter().position(of_this) {
                have[index] = true;
            } else if owner == pack_id
                && let Some(index) = by_name.newer_version_of(&entry.display_name, path)
            {
                // The same pack, changed in its folder.
                newer[index] = true;
            }
        }
        if let Some(system) = &entry.platform {
            let system = crate::canonical_platform_for_alias(system).unwrap_or(system);
            systems.push(system);
            systems.extend(crate::platform::equivalent_platform_ids(system));
        }
    }
    let listed = list.iter().map(|entry| Listed {
        ownership: &entry.ownership,
        name: &entry.display_name,
        origin: entry.origin.as_deref(),
    });
    let digest_of = |index: usize| selected[index].content_sha256.as_deref();
    for one in replaced(pack_id, &by_name, digest_of, listed) {
        let kind = if one.same { &mut same } else { &mut newer };
        kind[one.by] = true;
    }
    change.newer = newer.iter().filter(|newer| **newer).count();
    let only_same = same
        .iter()
        .zip(&newer)
        .filter(|(same, newer)| **same && !**newer);
    change.same = only_same.count();
    for (index, dat) in selected.iter().enumerate() {
        if newer[index] || same[index] || have[index] {
            continue;
        }
        change.added += 1;
        let of = platform_for_tosec_system(&dat.system);
        let alone = matches!(
            of,
            PlatformForTosecSystem::Platform(system) if !systems.contains(&system)
        );
        if let PlatformForTosecSystem::Platform(system) = of
            && !change.systems.contains(&system)
        {
            change.systems.push(system);
        }
        change.beside_others += usize::from(!alone);
    }
    change
}

#[cfg(test)]
mod tests {
    use super::*;

    fn newer(old: (&str, &str), new: &[(&str, &str)]) -> Option<usize> {
        ByName::new(
            new.iter()
                .enumerate()
                .map(|(index, (name, path))| (*name, Path::new(*path), index)),
        )
        .newer_version_of(old.0, Path::new(old.1))
    }

    #[test]
    fn only_the_same_catalogue_is_replaced_never_a_similar_one() {
        let old = ("Apple II - Games - [DSK] (TOSEC-v2020-01-01_CM)", "a.dat");
        let same = ("Apple II - Games - [DSK] (TOSEC-v2025-03-13_CM)", "b.dat");
        assert_eq!(newer(old, &[same]), Some(0));
        for other in [
            "Apple II - Games - [NIB] (TOSEC-v2025-03-13_CM)",
            "Apple II - Games (TOSEC-v2025-03-13_CM)",
            "Apple IIGS - Games - [DSK] (TOSEC-v2025-03-13_CM)",
            "apple ii - games - [dsk] (TOSEC-v2025-03-13_CM)",
            // Older than the one in use, or of an unknown age.
            "Apple II - Games - [DSK] (TOSEC-v2019-03-13_CM)",
            "Apple II - Games - [DSK]",
        ] {
            assert_eq!(newer(old, &[(other, "b.dat")]), None, "{other}");
        }
        // The name twice: which one it is, is not certain.
        assert_eq!(newer(old, &[same, same]), None);
        assert_eq!(
            newer(
                (old.0, "TOSEC/Apple/a.dat"),
                &[(same.0, "TOSEC-PIX/Apple/a.dat")]
            ),
            None,
            "another part of TOSEC"
        );
    }

    #[test]
    fn a_catalogue_switched_off_still_covers_its_system() {
        use super::super::{TosecFriendlyCategory, TosecMediaType};
        use crate::dat::sources::DatSourceKind;
        let dat = TosecPackDat {
            relative_path: "Commodore Amiga.dat".into(),
            raw_catalogue_name: "Commodore Amiga - Games - [ADF] (TOSEC-v2025-03-13_CM)".into(),
            system: "Commodore Amiga".into(),
            category: TosecFriendlyCategory::EverythingElse,
            media: TosecMediaType::Other,
            raw_category_label: String::new(),
            classification_confident: true,
            content_sha256: None,
        };
        let PlatformForTosecSystem::Platform(system) = platform_for_tosec_system(&dat.system)
        else {
            panic!("a certain system");
        };
        let change = |list: &[DatSourceEntry]| pack_change("pack", [&dat].into_iter(), list);
        assert!(change(&[]).only_adds());
        assert_eq!(change(&[]).systems, [system]);
        let mut off = DatSourceEntry::new(
            "own".into(),
            "Own".into(),
            "/own.dat".into(),
            DatSourceKind::File,
        );
        off.platform = Some(system.into());
        off.enabled = false;
        assert!(!change(&[off]).only_adds());
    }

    #[test]
    fn a_pack_is_used_without_asking_only_when_nothing_can_change() {
        let sure = PackChange {
            added: 3,
            ..Default::default()
        };
        assert!(sure.only_adds());
        for unsure in [
            PackChange {
                newer: 1,
                ..sure.clone()
            },
            PackChange {
                same: 1,
                ..sure.clone()
            },
            PackChange {
                beside_others: 1,
                ..sure.clone()
            },
            PackChange {
                pack_in_list: true,
                ..sure
            },
            PackChange::default(),
        ] {
            assert!(!unsure.only_adds(), "{unsure:?}");
        }
    }
}

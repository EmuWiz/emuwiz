//! The loose disk images of one game, so that all of them are played from
//! private copies (`game_working_copy`).
//!
//! Names are read by the media-set code's own reader
//! ([`filename_evidence`]), and only names that say so make disks one game:
//! the same folder, format, title and variant, each disk saying which disk,
//! side or role it is and no two the same. Any other disk is a game of its
//! own.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::dat::policy::tags::{languages_of_name, regions_of_name};
use crate::media_set::{MediaEvidence, MediaFamily, OrdinalUnit, filename_evidence};
use crate::zip_floppy_set::{MAX_FLOPPY_DISK_BYTES, MAX_FLOPPY_DISKS};

fn evidence(name: &str) -> MediaEvidence {
    filename_evidence(name, Some(MediaFamily::Floppy))
}

/// Whether the text of a trailing group can name what one disk holds. One
/// that says anything about the release (a region, language, revision,
/// version or year) stays part of the name. It may count its own kind of disk:
/// `(Opening Disk 0)`.
fn names_a_disk(label: &str) -> bool {
    let label = label
        .rsplit_once(' ')
        .filter(|(kind, number)| {
            (1..=2).contains(&number.len())
                && number.bytes().all(|b| b.is_ascii_digit())
                && kind.rsplit_once(' ').is_some_and(|(_, unit)| {
                    unit.eq_ignore_ascii_case("disk") || unit.eq_ignore_ascii_case("disc")
                })
        })
        .map_or(label, |(kind, _)| kind);
    let group = format!("({label})");
    !label.is_empty()
        && label.chars().all(|c| c.is_alphabetic() || c == ' ')
        && label.chars().count() > 3
        && regions_of_name(&group).is_empty()
        && languages_of_name(&group).is_empty()
        && evidence(&group).variant == Default::default()
}

/// The name and, apart from it, a label after the group that counts the disk.
/// TOSEC names disks `(Disk 1 of 4 Side A)(Main)`.
fn split_label(stem: &str) -> (&str, Option<String>) {
    if let Some(before) = stem.strip_suffix(')')
        && let Some((name, label)) = before.rsplit_once(")(")
        && let Some(open) = name.rfind('(')
        && names_a_disk(label)
    {
        let counted = evidence(&stem[open..=name.len()]);
        if counted.ordinal.is_some() && counted.expected_count.is_some() {
            return (&stem[..=name.len()], Some(label.to_lowercase()));
        }
    }
    (stem, None)
}

struct Name {
    says: MediaEvidence,
    label: Option<String>,
    format: String,
}

/// What the name says, when it can be relied on.
fn read(path: &Path) -> Option<Name> {
    let format = path.extension()?.to_str()?.to_lowercase();
    let (name, label) = split_label(path.file_stem()?.to_str()?);
    let says = evidence(name);
    let disk = |unit: OrdinalUnit| unit == OrdinalUnit::Disk || unit == OrdinalUnit::Disc;
    // "Vitamin D 2" is not a second disk: a bare "d" counts only in "d2".
    let spaced_d = name
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| word.eq_ignore_ascii_case("d"));
    (says.notes.is_empty()
        && !spaced_d
        && says.ordinal.as_ref().is_none_or(|o| disk(o.unit))
        && says.title.as_ref().is_some_and(|t| !t.is_empty()))
    .then_some(Name {
        says,
        label,
        format,
    })
}

/// Which of the game's disks it is; nothing for a disk that does not say.
type Which = (Option<u16>, Option<u8>, Option<String>);

fn which(says: &MediaEvidence) -> Which {
    (
        says.ordinal.as_ref().map(|o| o.number),
        says.side.as_ref().map(|s| s.number),
        says.role.as_ref().map(|r| format!("{r:?}")),
    )
}

/// Labels set aside must be one to a disk, on every disk of the whole set the
/// names count; otherwise they may tell releases apart.
fn labels_are_sound(found: &[(Which, PathBuf, Option<String>)], of: &MediaEvidence) -> bool {
    let labels: BTreeSet<_> = found.iter().filter_map(|f| f.2.as_ref()).collect();
    if labels.is_empty() {
        return true;
    }
    let numbers: BTreeSet<u16> = found.iter().filter_map(|f| f.0.0).collect();
    let count = of.expected_count.as_ref().map_or(0, |c| c.count);
    labels.len() == found.len() && numbers.into_iter().eq(1..=count)
}

/// The disks of the game `content` is a disk of: `content` first, then the
/// others in their order, going round.
pub(super) fn disks_of(content: &Path) -> Result<Vec<PathBuf>, String> {
    let alone = vec![content.to_path_buf()];
    let (Some(chosen), Some(folder)) = (read(content), content.parent()) else {
        return Ok(alone);
    };
    let listing = std::fs::read_dir(folder)
        .map_err(|e| format!("cannot look for the game's other disks: {e}"))?;
    let mut found = vec![(which(&chosen.says), content.to_path_buf(), chosen.label)];
    for entry in listing {
        let path = entry
            .map_err(|e| format!("cannot look for the game's other disks: {e}"))?
            .path();
        let Some(other) = read(&path).filter(|_| path != content) else {
            continue;
        };
        let usable = || {
            std::fs::symlink_metadata(&path)
                .is_ok_and(|m| m.is_file() && (1..=MAX_FLOPPY_DISK_BYTES).contains(&m.len()))
        };
        if other.format == chosen.format
            && other.says.title == chosen.says.title
            && other.says.variant == chosen.says.variant
            && other.says.expected_count == chosen.says.expected_count
            && usable()
        {
            found.push((which(&other.says), path, other.label));
        }
    }
    found.sort();
    // Two disks that say the same, or two that say nothing: which is meant is
    // a guess.
    if found.windows(2).any(|pair| pair[0].0 == pair[1].0)
        || !labels_are_sound(&found, &chosen.says)
    {
        return Ok(alone);
    }
    if found.len() > MAX_FLOPPY_DISKS {
        return Err("more disks look like this game's than one game may have".into());
    }
    let mut disks: Vec<PathBuf> = found.into_iter().map(|(_, path, _)| path).collect();
    let at = disks.iter().position(|path| path == content).unwrap_or(0);
    disks.rotate_left(at);
    Ok(disks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(names: &[&str], chosen: &str) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        for name in names {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        disks_of(&dir.path().join(chosen))
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn the_disks_of_one_game_are_found_from_any_of_them() {
        for names in [
            [
                "G (1987)(Pub)(Disk 2 of 10).d64",
                "G (1987)(Pub)(Disk 10 of 10).d64",
            ],
            ["G (Disk 1).g64", "G (Disk 2).g64"],
            ["G (Disk A).d64", "G (Disk B).d64"],
            ["G (Side A).g64", "G (Side B).g64"],
            ["G_s1.d64", "G_s2.d64"],
            ["G_d1s1.d64", "G_d1s2.d64"],
            ["G - Disk 1 Side 1.d64", "G - Disk 1 Side 2.d64"],
            ["G (Europe) (Disk 1).d64", "G (Europe) (Disk 2).d64"],
            ["Game.d64", "Game (Data Disk).d64"],
        ] {
            assert_eq!(of(&names, names[0]), names);
            assert_eq!(of(&names, names[1]), [names[1], names[0]]);
        }
        let labelled = [
            "U V(Disk 1 of 2 Side A)(Main).g64",
            "U V(Disk 1 of 2 Side B)(Dungeon).g64",
            "U V(Disk 2 of 2 Side A)(Town).g64",
            "U V(Disk 2 of 2 Side B)(Keep).g64",
        ];
        assert_eq!(of(&labelled, labelled[0]), labelled);
        let counted = [
            "F (Japan)(Disk 1 of 3)(Opening Disk 0).dsk",
            "F (Japan)(Disk 2 of 3)(Opening Disk 1).dsk",
            "F (Japan)(Disk 3 of 3)(Game Disk 0).dsk",
        ];
        assert_eq!(of(&counted, counted[0]), counted);
        assert_eq!(of(&counted[..2], counted[0]), [counted[0]]);
        let kinds = [
            "I (Japan)(Game Disk 1 of 2).dsk",
            "I (Japan)(Game Disk 2 of 2).dsk",
        ];
        assert_eq!(of(&kinds, kinds[0]), kinds);
        // Only part of the set, or one label twice, proves less.
        assert_eq!(of(&labelled[..2], labelled[0]), [labelled[0]]);
        let same = ["G (Disk 1 of 2)(Hacked).d64", "G (Disk 2 of 2)(Hacked).d64"];
        assert_eq!(of(&same, same[0]), [same[0]]);
    }

    #[test]
    fn anything_else_is_a_game_of_its_own() {
        for other in [
            "G (Disk 2)[a].d64",
            "G (Disk 2).g64",
            "H (Disk 2).d64",
            "G (Disk 2) (Europe).d64",
            "G (Disk 2 of 3).d64",
            "G 2.d64",
            "G (Discovery).d64",
            "G (Disk 2 of 2)(One)(Two).d64",
            "G.txt",
        ] {
            let only = ["G (Disk 1).d64", other];
            assert_eq!(of(&only, only[0]), [only[0]], "{other}");
        }
        for only in [
            ["G (USA).d64", "G (Europe).d64"],
            ["G (Portugal) (Disk 1).d64", "G (Brazil) (Disk 2).d64"],
            ["G (Rev 1) (Disk 1).d64", "G (Rev 2) (Disk 2).d64"],
            ["G v1.0 (Disk 1).d64", "G v1.1 (Disk 2).d64"],
            ["G Part 1.d64", "G Part 2.d64"],
            ["Vitamin D 1.d64", "Vitamin D 2.d64"],
            ["Beyond Zork (Side A).d64", "Beyone Zork (Side B).d64"],
            ["Giana s1.d64", "Giana s2.d64"],
            // Both would be disk 1: which belongs is a guess.
            ["G (Disk 1).d64", "G_(Disk 1).d64"],
            ["G (Disk 1).d64", "G (Disk 1)(Alt).d64"],
        ] {
            assert_eq!(of(&only, only[0]), [only[0]]);
        }
        // A label that says what release it is, is never set aside.
        for labels in [
            ["Europe", "USA"],
            ["Germany", "France"],
            ["Rev A", "Rev B"],
            ["Revision One", "Revision Two"],
            ["PAL", "NTSC"],
            ["En", "De"],
            ["1987", "1988"],
            ["v1.0", "v1.1"],
            ["Demo", "Budget"],
            ["Europe Disk 1", "USA Disk 2"],
            ["Opening 1", "Opening 2"],
        ] {
            let names = [
                format!("G (Disk 1 of 2)({}).d64", labels[0]),
                format!("G (Disk 2 of 2)({}).d64", labels[1]),
            ];
            let names = [names[0].as_str(), names[1].as_str()];
            assert_eq!(of(&names, names[0]), [names[0]], "{labels:?}");
        }
    }
}

//! Keeps in use, beside a newer pack, the entries of the older one that no
//! list has any more: see [`crate::dat::older_entries`].

use super::*;
use crate::dat::catalogue_recognition::{CatalogueRecognition, recognise_catalogue};
use crate::dat::model::DatEcosystem;
pub use crate::dat::older_entries::OLDER_ENTRIES;
use crate::dat::older_entries::{Names, OnlyThere};

/// An older list, and what only it has.
struct Older {
    index: usize,
    only: OnlyThere,
}

fn unreadable(why: String) -> NoIntroPackImportError {
    NoIntroPackImportError::State(why)
}

/// Adds to the staged lists, for each list in use that a newer one `replaced`,
/// the entries that no list of its system has any more.
pub(super) fn keep_what_is_only_there(
    members: &mut Vec<NoIntroPackStateMember>,
    staging: &Path,
    mine: &[NoIntroPackStateMember],
    my_snapshot: &Path,
    replaced: &[usize],
) -> Result<(), NoIntroPackImportError> {
    let file = |snapshot: &Path, index: usize| snapshot.join("dats").join(format!("{index}.dat"));
    let mut newer: BTreeMap<(String, String), Names> = BTreeMap::new();
    let mut older = Vec::new();
    for &index in replaced {
        let list = &mine[index];
        if members
            .iter()
            .any(|one| one.artifact_sha256 == list.artifact_sha256)
        {
            continue;
        }
        let key = list_key(list);
        if !newer.contains_key(&key) {
            let mut names = Names::default();
            for (at, _) in members
                .iter()
                .enumerate()
                .filter(|(_, one)| list_key(one) == key)
            {
                names.add(&file(staging, at)).map_err(unreadable)?;
            }
            newer.insert(key.clone(), names);
        }
        let Some(names) = newer.get_mut(&key) else {
            continue;
        };
        let only = OnlyThere::of(&file(my_snapshot, index), names).map_err(unreadable)?;
        if only.any() {
            older.push(Older { index, only });
        }
    }
    leave_what_moved(members, staging, mine, &mut older)?;

    for one in older {
        if !one.only.any() {
            continue;
        }
        let list = &mine[one.index];
        let source = file(my_snapshot, one.index);
        let bytes = fs::read(&source).map_err(|error| io_error(&source, error))?;
        let bytes = one.only.cut(bytes);
        let target = file(staging, members.len());
        fs::write(&target, bytes).map_err(|error| io_error(&target, error))?;
        let member = format!(
            "{OLDER_ENTRIES}{}",
            list.member.trim_start_matches(OLDER_ENTRIES)
        );
        let read =
            import_no_intro_dat(&target).map_err(|error| NoIntroPackImportError::CorruptDat {
                member: member.clone(),
                error,
            })?;
        members.push(NoIntroPackStateMember {
            member,
            artifact_sha256: read.artifact_sha256,
            system_name: read.system_name,
            variant: read.variant,
            upstream_version: read.upstream_version,
            entry_count: read.entry_count,
            rom_count: read.rom_count,
        });
    }
    Ok(())
}

/// Entries that are in another game list of the same system now need no older
/// revision.
fn leave_what_moved(
    members: &[NoIntroPackStateMember],
    staging: &Path,
    mine: &[NoIntroPackStateMember],
    older: &mut [Older],
) -> Result<(), NoIntroPackImportError> {
    let system = |name: &str| {
        let found = recognise_catalogue(Some(name), Some(DatEcosystem::NoIntro));
        match found {
            CatalogueRecognition::Games { platform } => Some((platform, true)),
            CatalogueRecognition::Extras { platform, .. } => Some((platform, false)),
            _ => None,
        }
    };
    let mut of_system: BTreeMap<&str, Vec<&mut Older>> = BTreeMap::new();
    for one in older {
        if let Some((platform, _)) = system(&mine[one.index].system_name) {
            of_system.entry(platform).or_default().push(one);
        }
    }
    for (platform, lists) in of_system {
        let mut there = Names::default();
        for (at, one) in members.iter().enumerate() {
            if system(&one.system_name) == Some((platform, true)) {
                there
                    .add(&staging.join("dats").join(format!("{at}.dat")))
                    .map_err(unreadable)?;
            }
        }
        for one in lists {
            one.only.leave(&there);
        }
    }
    Ok(())
}

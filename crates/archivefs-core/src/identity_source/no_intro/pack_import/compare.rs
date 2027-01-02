//! What a new pack adds, removes and changes, counted over its entries.

use super::*;

/// The first half of a SHA-256: entries are only counted, and a whole pack has
/// too many to keep their texts.
type Short = [u8; 16];

fn short(text: &str) -> Short {
    let mut short = [0; 16];
    short.copy_from_slice(&Sha256::digest(text.as_bytes())[..16]);
    short
}

struct Entry {
    key: Short,
    name: Short,
    hash: Short,
}

/// What comparing needs of one list.
struct ListEntries {
    scope: String,
    metadata: (Option<String>, usize, usize),
    entries: Vec<Entry>,
}

impl ListEntries {
    fn of(source: &ImportedNoIntroSource) -> Self {
        let scope = format!("{}|{:?}", source.system_name, source.variant);
        let mut seen = BTreeSet::new();
        let mut entries = Vec::new();
        for refs in [
            &source.index.by_sha1,
            &source.index.by_md5,
            &source.index.by_crc32,
            &source.index.by_sha256,
        ] {
            for entry in refs.values().flatten() {
                let key = short(&format!("{scope}|{:?}", entry.member_key));
                if !seen.insert(key) {
                    continue;
                }
                let checksum = entry
                    .checksums
                    .iter()
                    .max_by_key(|checksum| checksum.algorithm);
                let hash = checksum.map_or_else(
                    || "no-checksum".to_string(),
                    |checksum| format!("{}:{}", checksum.algorithm.label(), checksum.value),
                );
                entries.push(Entry {
                    key,
                    name: short(&format!("{}::{}", entry.game_name, entry.rom_name)),
                    hash: short(&hash),
                });
            }
        }
        Self {
            scope,
            metadata: (
                source.upstream_version.clone(),
                source.entry_count,
                source.rom_count,
            ),
            entries,
        }
    }
}

/// Compares two already validated No-Intro source sets. This function never
/// reads ROMs and never uses filenames as identity when a DAT checksum exists.
pub fn compare_no_intro_sources(
    active: &[ImportedNoIntroSource],
    candidate: &[ImportedNoIntroSource],
) -> NoIntroPackDelta {
    let active: Vec<_> = active.iter().map(ListEntries::of).collect();
    let candidate: Vec<_> = candidate.iter().map(ListEntries::of).collect();
    compare(
        &active.iter().collect::<Vec<_>>(),
        &candidate.iter().collect::<Vec<_>>(),
    )
}

/// The same for the staged pack and the one in use. The lists are read one at
/// a time, and one that is in both is read once.
pub fn compare_staged_no_intro_entries_at(
    storage_root: &Path,
) -> Result<Option<NoIntroPackDelta>, NoIntroPackImportError> {
    let Some(active) = active_snapshot(storage_root)? else {
        return Ok(None);
    };
    let Some(candidate) = staged_snapshot(storage_root)? else {
        return Ok(None);
    };
    if active.0 == candidate.0 {
        return Ok(Some(NoIntroPackDelta::default()));
    }
    let mut read: BTreeMap<&str, ListEntries> = BTreeMap::new();
    for (snapshot, members) in [&active, &candidate] {
        for (index, member) in members.iter().enumerate() {
            if !read.contains_key(member.artifact_sha256.as_str()) {
                let list = ListEntries::of(&load_source(snapshot, index, member)?);
                read.insert(&member.artifact_sha256, list);
            }
        }
    }
    let lists = |members: &[NoIntroPackStateMember]| -> Vec<&ListEntries> {
        members
            .iter()
            .filter_map(|member| read.get(member.artifact_sha256.as_str()))
            .collect()
    };
    Ok(Some(compare(&lists(&active.1), &lists(&candidate.1))))
}

/// Name and checksum of every entry. Of two with one key the first counts.
fn entry_map(lists: &[&ListEntries]) -> BTreeMap<Short, (Short, Short)> {
    let mut entries = BTreeMap::new();
    for entry in lists.iter().flat_map(|list| &list.entries) {
        entries.entry(entry.key).or_insert((entry.name, entry.hash));
    }
    entries
}

fn hash_to_names(entries: &BTreeMap<Short, (Short, Short)>) -> BTreeSet<(Short, Short)> {
    entries
        .values()
        .map(|(name, hash)| (*hash, *name))
        .collect()
}

fn names_of(
    names: &BTreeSet<(Short, Short)>,
    hash: Short,
) -> impl Iterator<Item = &(Short, Short)> {
    names.range((hash, [0; 16])..=(hash, [u8::MAX; 16]))
}

fn compare(active: &[&ListEntries], candidate: &[&ListEntries]) -> NoIntroPackDelta {
    let active_entries = entry_map(active);
    let candidate_entries = entry_map(candidate);
    let mut delta = NoIntroPackDelta::default();
    let mut renamed_hashes = BTreeSet::new();
    for (key, (active_name, active_hash)) in &active_entries {
        let Some((candidate_name, candidate_hash)) = candidate_entries.get(key) else {
            delta.entries_removed += 1;
            continue;
        };
        if active_hash != candidate_hash {
            delta.entries_changed += 1;
            delta.hash_changes += 1;
        } else if active_name != candidate_name {
            delta.renamed_canonical_entries += 1;
            renamed_hashes.insert(*active_hash);
        }
    }
    let in_both = active_entries.len() - delta.entries_removed;
    delta.entries_added = candidate_entries.len() - in_both;

    let active_names = hash_to_names(&active_entries);
    let candidate_names = hash_to_names(&candidate_entries);
    let hashes: BTreeSet<Short> = active_names.iter().map(|(hash, _)| *hash).collect();
    delta.renamed_canonical_entries += hashes
        .into_iter()
        .filter(|hash| !renamed_hashes.contains(hash))
        .filter(|hash| names_of(&candidate_names, *hash).next().is_some())
        .filter(|hash| !names_of(&active_names, *hash).eq(names_of(&candidate_names, *hash)))
        .count();

    let metadata = |lists: &[&ListEntries]| -> BTreeMap<String, _> {
        lists
            .iter()
            .map(|list| (list.scope.clone(), list.metadata.clone()))
            .collect()
    };
    let active_metadata = metadata(active);
    let candidate_metadata = metadata(candidate);
    let scopes: BTreeSet<&String> = active_metadata
        .keys()
        .chain(candidate_metadata.keys())
        .collect();
    delta.metadata_changes = scopes
        .into_iter()
        .filter(|scope| active_metadata.get(*scope) != candidate_metadata.get(*scope))
        .cloned()
        .collect();
    delta
}

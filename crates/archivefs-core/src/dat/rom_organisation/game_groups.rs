//! Which entries of one rename belong together: each disc of a set, its
//! companion files (tracks, sheets), the saves renamed with any of them and
//! any saves an Undo carried. Held or put back, all of them stay together.
//!
//! Worked out once for a transaction: a bulk rename has thousands of files,
//! and looking through all of them again for each one takes minutes.
use super::game_rename::{SAVE_ENTRY_KEY, save_game_of};
use crate::dat::rename_apply::model::TransactionEntry;
use crate::database::organisation_paths::{COMPANION_KEY, disc_set_of};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub(crate) struct GameGroups<'a> {
    entries: &'a [TransactionEntry],
    /// The group of each entry, by its old path.
    group_of: HashMap<&'a Path, usize>,
    /// The entries of each group, in the transaction's order.
    groups: HashMap<usize, Vec<usize>>,
    /// Folder and name, without its ending, of each disc sheet.
    sheets: HashSet<(Option<&'a Path>, String)>,
}

/// Paths and disc sets that were found to belong together.
#[derive(Default)]
struct Joined<'a> {
    paths: HashMap<&'a Path, usize>,
    sets: HashMap<String, usize>,
    parent: Vec<usize>,
}

impl<'a> Joined<'a> {
    fn new_node(parent: &mut Vec<usize>) -> usize {
        parent.push(parent.len());
        parent.len() - 1
    }

    fn path(&mut self, path: &'a Path) -> usize {
        let parent = &mut self.parent;
        *self
            .paths
            .entry(path)
            .or_insert_with(|| Self::new_node(parent))
    }

    fn set(&mut self, lead: String) -> usize {
        let parent = &mut self.parent;
        *self
            .sets
            .entry(lead)
            .or_insert_with(|| Self::new_node(parent))
    }

    fn root(&mut self, mut node: usize) -> usize {
        while self.parent[node] != node {
            self.parent[node] = self.parent[self.parent[node]];
            node = self.parent[node];
        }
        node
    }

    fn join(&mut self, one: usize, other: usize) {
        let (one, other) = (self.root(one), self.root(other));
        self.parent[other] = one;
    }
}

#[cfg(test)]
thread_local! {
    /// How many entries were looked at, to group them and to answer.
    pub(crate) static TEST_LOOKED_AT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl<'a> GameGroups<'a> {
    pub(crate) fn new(entries: &'a [TransactionEntry]) -> Self {
        #[cfg(test)]
        TEST_LOOKED_AT.set(TEST_LOOKED_AT.get() + entries.len());
        let mut joined = Joined::default();
        let mut sheets = HashSet::new();
        for entry in entries {
            let own = joined.path(&entry.source_path);
            if entry.unknown.contains_key(SAVE_ENTRY_KEY) {
                if let Some(game) = save_game_of(entry) {
                    let game = joined.path(game);
                    joined.join(game, own);
                }
                continue;
            }
            if let Some(lead) = disc_set_of(entry) {
                let set = joined.set(lead);
                joined.join(set, own);
            }
            let companion_of = entry
                .unknown
                .get(COMPANION_KEY)
                .and_then(|value| value.get("lead"))
                .and_then(serde_json::Value::as_str);
            if let Some(lead) = companion_of {
                let lead = joined.path(Path::new(lead));
                joined.join(lead, own);
            }
            if super::disc_sets::sheet_kind(&entry.source_path).is_some() {
                sheets.insert(place_and_stem(&entry.source_path));
            }
        }
        let mut group_of = HashMap::new();
        let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
        for (index, entry) in entries.iter().enumerate() {
            let node = joined.path(&entry.source_path);
            let group = joined.root(node);
            group_of.insert(entry.source_path.as_path(), group);
            groups.entry(group).or_default().push(index);
        }
        Self {
            entries,
            group_of,
            groups,
            sheets,
        }
    }

    /// Every entry of the game `entry` belongs to, `entry` included.
    pub(crate) fn of(&self, entry: &TransactionEntry) -> Vec<&'a TransactionEntry> {
        let group: Vec<_> = self
            .group_of
            .get(entry.source_path.as_path())
            .and_then(|group| self.groups.get(group))
            .into_iter()
            .flatten()
            .map(|&index| &self.entries[index])
            .collect();
        #[cfg(test)]
        TEST_LOOKED_AT.set(TEST_LOOKED_AT.get() + group.len());
        group
    }

    /// Whether saves can be named after `entry`'s file: a sheet (playlist,
    /// cue, gdi) always; any other file unless a sheet of the same rename in
    /// its folder has its name (a track of that sheet).
    pub(crate) fn can_own_saves(&self, entry: &TransactionEntry) -> bool {
        super::disc_sets::sheet_kind(&entry.source_path).is_some()
            || !self.sheets.contains(&place_and_stem(&entry.source_path))
    }
}

fn place_and_stem(path: &Path) -> (Option<&Path>, String) {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    (path.parent(), stem)
}

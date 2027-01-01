//! Which copies of a game the player's front ends depend on: RetroArch
//! playlists, ES-DE's gamelists and collections, and the `gamelist.xml` and
//! `metadata.pegasus.txt` beside the games. Read only; no list is changed.
//!
//! A list written by a scraper names every file, copies included, so being
//! named alone says nothing. A copy is needed where it is when a list names it
//! and not the other copies, so the game would leave that list, or when its
//! entry holds something of the player's own: a favourite, a play count, an
//! emulator choice, a place in a collection.

use crate::emulator_environment::es_de_metadata::{canonical_game_path, read_bounded_list};
use crate::es_de_gamelist_relink::{decode, es_de_root, es_de_systems, rom_roots};
use crate::retroarch_playlist_relink::{playlist_dirs, playlists_listing};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// As large as a gamelist may be for the rest of EmuWiz, and some more: what
/// is too large to read is not known, and then nothing of it moves.
const MAX_LIST_BYTES: usize = 32 * 1024 * 1024;

/// The files one list names, and whether the entry holds the player's own.
type Entries = HashMap<PathBuf, bool>;

/// The lists that name some of the files asked for.
#[derive(Debug, Clone, Default)]
pub struct FrontEndLists {
    lists: Vec<(PathBuf, Entries)>,
    /// Lists that could not be read, with the folder whose games they name.
    unread: Vec<(PathBuf, PathBuf)>,
}

/// Why a copy is not moved: the list, and whether its own entry is the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeededByList {
    pub list: PathBuf,
    pub own_data: bool,
}

impl FrontEndLists {
    /// Reads the lists that can name one of `games`. `home` is `None` in
    /// tests: then only the lists beside the games are read.
    pub fn read(home: Option<&Path>, games: &BTreeSet<PathBuf>) -> Self {
        let mut found = Self::default();
        if games.is_empty() {
            return found;
        }
        // Beside the games, or in a folder above that holds several of them.
        let folders: BTreeSet<&Path> = games
            .iter()
            .flat_map(|game| game.ancestors().skip(1).take(3))
            .collect();
        for folder in folders {
            found.add(&folder.join("gamelist.xml"), folder, games, gamelist);
            found.add(&folder.join("metadata.pegasus.txt"), folder, games, pegasus);
        }
        let Some(home) = home else {
            return found;
        };
        let (es_de, roots) = (es_de_root(home), rom_roots(home));
        for system in es_de_systems(&es_de, &roots) {
            if games.iter().any(|game| game.starts_with(&system.folder)) {
                let list = es_de.join("gamelists").join(&system.name);
                found.add(&list.join("gamelist.xml"), &system.folder, games, gamelist);
            }
        }
        let collections = std::fs::read_dir(es_de.join("collections"));
        for list in collections.into_iter().flatten().flatten() {
            let list = list.path();
            if list.extension().is_some_and(|kind| kind == "cfg") {
                for root in &roots {
                    found.add(&list, root, games, collection);
                }
            }
        }
        // RetroArch keeps its entries when a file is gone, and then they fail.
        let mut playlists: BTreeMap<PathBuf, Entries> = BTreeMap::new();
        for (game, lists) in playlists_listing(&playlist_dirs(home), games) {
            for list in lists {
                playlists
                    .entry(list)
                    .or_default()
                    .insert(game.clone(), true);
            }
        }
        found.lists.extend(playlists);
        found
    }

    fn add(
        &mut self,
        list: &Path,
        folder: &Path,
        games: &BTreeSet<PathBuf>,
        entries: fn(&str, &Path) -> Option<Entries>,
    ) {
        match std::fs::symlink_metadata(list) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            _ => {}
        }
        // ES-DE may be told to keep its gamelist beside the games.
        if self.lists.iter().any(|(known, _)| known == list) {
            return;
        }
        let read = read_bounded_list(list, MAX_LIST_BYTES)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|text| entries(&text, folder));
        match read {
            Some(mut named) => {
                named.retain(|game, _| games.contains(game));
                if !named.is_empty() {
                    self.lists.push((list.to_path_buf(), named));
                }
            }
            None => self.unread.push((list.to_path_buf(), folder.to_path_buf())),
        }
    }

    /// The lists that name this file: its entry fails once the file is moved.
    #[must_use]
    pub fn naming(&self, game: &Path) -> Vec<PathBuf> {
        self.lists
            .iter()
            .filter(|(_, named)| named.contains_key(game))
            .map(|(list, _)| list.clone())
            .collect()
    }

    /// The copies of one group that stay where they are because of a list.
    /// `Err` when a list that may name one of them could not be read.
    pub fn needed(&self, copies: &[PathBuf]) -> Result<HashMap<PathBuf, NeededByList>, String> {
        if let Some((list, _)) = self
            .unread
            .iter()
            .find(|(_, folder)| copies.iter().any(|copy| copy.starts_with(folder)))
        {
            return Err(format!(
                "the game list {} could not be read",
                list.display()
            ));
        }
        let mut needed = HashMap::new();
        for (list, named) in &self.lists {
            let everywhere = copies.iter().all(|copy| named.contains_key(copy));
            for copy in copies {
                let Some(own_data) = named.get(copy).copied() else {
                    continue;
                };
                if own_data || !everywhere {
                    needed.entry(copy.clone()).or_insert_with(|| NeededByList {
                        list: list.clone(),
                        own_data,
                    });
                }
            }
        }
        Ok(needed)
    }
}

/// A list's `./Game.gb`, or a whole path.
fn named_file(folder: &Path, raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    if Path::new(raw).is_absolute() {
        return Some(PathBuf::from(raw));
    }
    let name = folder.file_name()?.to_str()?;
    // Without the `.` of `./Game.gb`, as the library has it.
    canonical_game_path(folder.parent()?, name, raw).map(|path| path.components().collect())
}

/// Whether a gamelist value is the player's own: not written by a scraper.
fn is_own(tag: &[u8], value: &str) -> bool {
    let value = value.trim();
    match tag {
        b"favorite" | b"completed" | b"kidgame" | b"hidden" | b"broken" | b"nogamecount"
        | b"nomultiscrape" | b"hidemetadata" => value.eq_ignore_ascii_case("true") || value == "1",
        b"playcount" | b"playtime" | b"gametime" => value.parse::<f64>() != Ok(0.0),
        b"lastplayed" | b"altemulator" | b"controller" | b"collectionsortname" => true,
        _ => false,
    }
}

/// `None` when the text is not a well-formed gamelist.
fn gamelist(xml: &str, folder: &Path) -> Option<Entries> {
    use quick_xml::events::Event;
    let xml = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut entries = Entries::new();
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut from = 0;
    let (mut path, mut own) = (None, false);
    loop {
        let before = usize::try_from(reader.buffer_position()).ok()?;
        match reader.read_event().ok()? {
            Event::Start(start) => {
                stack.push(start.name().as_ref().to_vec());
                from = usize::try_from(reader.buffer_position()).ok()?;
                if stack.len() == 2 {
                    (path, own) = (None, false);
                }
            }
            Event::End(_) => {
                if stack.len() == 3 {
                    let tag = stack[2].as_slice();
                    let text = xml.get(from..before)?;
                    if tag == b"path" {
                        // Anything but plain text is a path nobody can tell.
                        let text = decode(text).filter(|_| !text.contains('<'))?;
                        path = named_file(folder, &text);
                    } else if !text.trim().is_empty() {
                        own |= is_own(tag, text);
                    }
                } else if stack.len() == 2
                    && let Some(path) = path.take()
                {
                    *entries.entry(path).or_default() |= own;
                }
                stack.pop()?;
            }
            Event::Eof => break,
            _ => {}
        }
    }
    stack.is_empty().then_some(entries)
}

/// The `file:` and `files:` of a Pegasus list.
fn pegasus(text: &str, folder: &Path) -> Option<Entries> {
    let mut entries = Entries::new();
    let mut files = false;
    for line in text.lines() {
        let value = if line.starts_with([' ', '\t']) {
            line
        } else if let Some((key, value)) = line.split_once(':') {
            files = matches!(key.trim(), "file" | "files");
            value
        } else {
            files = false;
            continue;
        };
        if files
            && !value.trim().is_empty()
            && let Some(path) = named_file(folder, value)
        {
            entries.insert(path, false);
        }
    }
    Some(entries)
}

/// A collection the player made in ES-DE: one file a line.
fn collection(text: &str, roms: &Path) -> Option<Entries> {
    Some(
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| match line.strip_prefix("%ROMPATH%") {
                Some(rest) => roms.join(rest.trim_start_matches('/')),
                None => PathBuf::from(line),
            })
            .map(|path| (path, true))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Lists {
        temp: tempfile::TempDir,
    }

    impl Lists {
        fn put(&self, name: &str, text: &str) -> PathBuf {
            let path = self.temp.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        }
        fn needed(&self, copies: &[PathBuf]) -> Result<HashMap<PathBuf, NeededByList>, String> {
            let games = copies.iter().cloned().collect();
            FrontEndLists::read(Some(self.temp.path()), &games).needed(copies)
        }
    }

    fn list(entries: &[(&str, &str)]) -> String {
        let games: String = entries
            .iter()
            .map(|(path, more)| {
                format!("<game>\n<path>./{path}</path><name>G</name>{more}</game>\n")
            })
            .collect();
        format!("<?xml version=\"1.0\"?>\n<gameList>\n{games}</gameList>\n")
    }

    #[test]
    fn a_copy_stays_when_only_it_is_listed_or_its_entry_is_the_players() {
        let lists = Lists {
            temp: tempfile::tempdir().unwrap(),
        };
        let one = lists.put("gb/Tom & Co (World).gb", "x");
        let two = lists.put("gb/Tom.gb", "x");
        let copies = [one.clone(), two.clone()];
        assert!(lists.needed(&copies).unwrap().is_empty());

        // A scraper lists both: the game stays in the list either way.
        let named = "Tom &amp; Co (World).gb";
        let beside = lists.put(
            "gb/gamelist.xml",
            &list(&[(named, "<playcount>0</playcount>"), ("Tom.gb", "")]),
        );
        assert!(lists.needed(&copies).unwrap().is_empty());

        // The other list names one of them.
        let pegasus = lists.put(
            "gb/metadata.pegasus.txt",
            "collection: Game Boy\n\ngame: Tom\nfile: Tom & Co (World).gb\n",
        );
        let needed = lists.needed(&copies).unwrap();
        assert_eq!(needed.len(), 1);
        assert_eq!(needed[&one].list, pegasus);
        assert!(!needed[&one].own_data);

        // The player's own play count is on the other copy.
        lists.put(
            "gb/gamelist.xml",
            &list(&[(named, ""), ("Tom.gb", "<playcount>3</playcount>")]),
        );
        let needed = lists.needed(&copies).unwrap();
        assert_eq!(needed.len(), 2);
        assert_eq!(
            needed[&two],
            NeededByList {
                list: beside,
                own_data: true
            }
        );

        // A list nobody can read: nothing beside it is known.
        lists.put("gb/gamelist.xml", "<gameList><game><path>./Tom.gb</pa");
        assert!(lists.needed(&copies).unwrap_err().contains("gamelist.xml"));
    }

    #[test]
    fn es_de_lists_and_collections_and_retroarch_playlists_are_read_from_home() {
        let lists = Lists {
            temp: tempfile::tempdir().unwrap(),
        };
        let one = lists.put("ROMs/gb/One.gb", "x");
        let two = lists.put("ROMs/gb/Two.gb", "x");
        let copies = [one.clone(), two.clone()];
        let only = |path: &Path, needed: HashMap<PathBuf, NeededByList>| {
            assert_eq!(needed.keys().collect::<Vec<_>>(), [path]);
        };
        let es_de = lists.put("ES-DE/gamelists/gb/gamelist.xml", &list(&[("One.gb", "")]));
        only(&one, lists.needed(&copies).unwrap());
        std::fs::remove_file(es_de).unwrap();
        let mine = lists.put("ES-DE/collections/custom-Mine.cfg", "%ROMPATH%/gb/Two.gb\n");
        only(&two, lists.needed(&copies).unwrap());
        std::fs::remove_file(mine).unwrap();
        // Both in a playlist: either one would leave an entry that fails.
        let item = |path: &Path| format!(r#"{{"path":"{}","label":"G"}}"#, path.display());
        lists.put(
            ".config/retroarch/playlists/Nintendo - Game Boy.lpl",
            &format!(r#"{{"items":[{},{}]}}"#, item(&one), item(&two)),
        );
        assert_eq!(lists.needed(&copies).unwrap().len(), 2);
    }
}

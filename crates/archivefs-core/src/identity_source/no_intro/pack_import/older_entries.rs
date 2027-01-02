//! A newer list may lack entries the older one had. A game verified by one of
//! them stays verified: those entries, and only those, stay in use as the older
//! revision, under its own name and date. What both lists have is the newer
//! one's alone, so the two never disagree and nothing is counted twice.

use super::*;
use crate::dat::catalogue_recognition::{CatalogueRecognition, recognise_catalogue};
use crate::dat::limits::DatLimits;
use crate::dat::model::{DatEcosystem, DatGameEntry, DatRomEntry};
use std::collections::{HashMap, HashSet};

/// How the member of such a list starts.
pub const OLDER_ENTRIES: &str = "older revision: ";

/// What lists name, by checksum and by game.
#[derive(Default)]
struct Names {
    sums: HashSet<String>,
    /// The games and files with a CRC and size.
    crcs: HashMap<String, HashSet<(String, String)>>,
    games: HashSet<String>,
}

fn crc(rom: &DatRomEntry) -> Option<String> {
    let (crc, size) = (rom.crc32.as_ref()?, rom.size_bytes?);
    Some(format!("{}/{size}", crc.to_ascii_lowercase()))
}

/// The checksums that prove what a file is.
fn strong(rom: &DatRomEntry) -> Vec<String> {
    [&rom.sha256, &rom.sha1, &rom.md5]
        .into_iter()
        .flatten()
        .map(|sum| sum.to_ascii_lowercase())
        .collect()
}

fn each_game(
    path: &Path,
    visit: &mut dyn FnMut(DatGameEntry),
) -> Result<(), NoIntroPackImportError> {
    crate::dat::parsers::visit_dat_file_raw(path, DatLimits::default(), &mut |game| {
        visit(game);
        Ok(())
    })
    .map(|_| ())
    .map_err(|error| NoIntroPackImportError::State(error.to_string()))
}

impl Names {
    fn add(&mut self, path: &Path) -> Result<(), NoIntroPackImportError> {
        each_game(path, &mut |game| {
            for rom in &game.roms {
                self.add_file(&game.name, rom);
            }
            self.games.insert(game.name);
        })
    }

    fn add_file(&mut self, game: &str, rom: &DatRomEntry) {
        self.sums.extend(strong(rom));
        if let Some(crc) = crc(rom) {
            let named = (game.to_string(), rom.name.clone());
            self.crcs.entry(crc).or_default().insert(named);
        }
    }

    /// Whether what verified this file is not there any more. A CRC alone
    /// verifies nothing: a file that is there by its CRC only, under the same
    /// name, still needs the older entry. Under another name the newer name
    /// counts, and the game is checked again.
    fn lack(&self, game: &str, rom: &DatRomEntry) -> bool {
        let strong = strong(rom);
        if strong.iter().any(|sum| self.sums.contains(sum)) {
            return false;
        }
        match crc(rom).map(|crc| self.crcs.get(&crc)) {
            Some(Some(named)) => {
                !strong.is_empty() && named.contains(&(game.to_string(), rom.name.clone()))
            }
            Some(None) => true,
            None => !strong.is_empty(),
        }
    }
}

/// An older list, and which of its games only it has.
struct Older {
    index: usize,
    only_here: Vec<bool>,
    /// The files of those games that no list had so far.
    lost: Vec<(String, Vec<DatRomEntry>)>,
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
                names.add(&file(staging, at))?;
            }
            newer.insert(key.clone(), names);
        }
        let Some(names) = newer.get_mut(&key) else {
            continue;
        };
        let (mut only_here, mut all_lost) = (Vec::new(), Vec::new());
        each_game(&file(my_snapshot, index), &mut |game| {
            let files = game.roms.len();
            let lost: Vec<_> = game
                .roms
                .into_iter()
                .filter(|rom| names.lack(&game.name, rom))
                .collect();
            // A game under a new name that shares files with the old one is
            // the newer list's; it is checked again.
            let only =
                !lost.is_empty() && (lost.len() == files || names.games.contains(&game.name));
            only_here.push(only);
            all_lost.push((game.name, if only { lost } else { Vec::new() }));
        })?;
        // The same list by its numbers does not bring them a second time.
        for (game, files) in &all_lost {
            for rom in files {
                names.add_file(game, rom);
            }
        }
        if only_here.contains(&true) {
            older.push(Older {
                index,
                only_here,
                lost: all_lost,
            });
        }
    }
    leave_what_moved(members, staging, mine, &mut older)?;

    for one in older {
        if !one.only_here.contains(&true) {
            continue;
        }
        let list = &mine[one.index];
        let source = file(my_snapshot, one.index);
        let bytes = fs::read(&source).map_err(|error| io_error(&source, error))?;
        // Of a list written in another way the whole stays.
        let bytes = only_these_games(&bytes, &one.only_here).unwrap_or(bytes);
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
                there.add(&staging.join("dats").join(format!("{at}.dat")))?;
            }
        }
        for one in lists {
            for (only, (game, files)) in one.only_here.iter_mut().zip(&one.lost) {
                *only &= files.iter().any(|rom| there.lack(game, rom));
            }
        }
    }
    Ok(())
}

/// The list with only the games marked in `keep`, byte for byte as they were.
/// `None` when its games cannot be told apart in the text.
fn only_these_games(list: &[u8], keep: &[bool]) -> Option<Vec<u8>> {
    let find = |from: usize, what: &[u8]| {
        list.get(from..)?
            .windows(what.len())
            .position(|part| part == what)
            .map(|at| from + at)
    };
    let (open, close): (&[u8], &[u8]) = if find(0, b"<game ").is_some() {
        (b"<game ", b"</game>")
    } else {
        (b"<machine ", b"</machine>")
    };
    let mut left = Vec::new();
    let (mut at, mut game) = (0, 0);
    while let Some(start) = find(at, open) {
        let head = find(start, b">")?;
        let mut end = if list[head - 1] == b'/' {
            head + 1
        } else {
            find(head, close)? + close.len()
        };
        while list.get(end).is_some_and(u8::is_ascii_whitespace) {
            end += 1;
        }
        left.extend_from_slice(&list[at..start]);
        if *keep.get(game)? {
            left.extend_from_slice(&list[start..end]);
        }
        (at, game) = (end, game + 1);
    }
    left.extend_from_slice(&list[at..]);
    (game == keep.len()).then_some(left)
}

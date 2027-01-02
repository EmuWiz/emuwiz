//! A newer list may lack entries the older one had. A game verified by one of
//! them stays verified: those entries, and only those, stay in use as the older
//! revision, under its own name and date. What both lists have is the newer
//! one's alone, so the two never disagree and nothing is counted twice.
use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::limits::DatLimits;
use super::model::{DatGameEntry, DatRomEntry};

/// How such a list is told apart from the others.
pub const OLDER_ENTRIES: &str = "older revision: ";

/// How the origin of what stays of an older revision begins: which entry has
/// the newer one follows, and which import it was.
pub(crate) const OLDER_ORIGIN: &str = "older revision beside ";
/// The origin of every list from a No-Intro pack.
pub const PACK_ORIGIN: &str = "browser-assisted No-Intro pack import";
/// Follows it where only an older revision's entries are left.
const OF_OLDER: &str = ", older revision";

/// The origin of a list from a No-Intro pack; `older`, one of what is left of
/// an older revision.
pub fn pack_origin(older: bool) -> String {
    format!("{PACK_ORIGIN}{}", if older { OF_OLDER } else { "" })
}

/// Whether a list is from a No-Intro pack.
pub fn is_from_pack(origin: Option<&str>) -> bool {
    origin
        .and_then(|origin| origin.strip_prefix(PACK_ORIGIN))
        .is_some_and(|rest| rest.is_empty() || rest == OF_OLDER)
}

/// Whether a list is what is left of an older revision beside a newer one.
pub fn is_older_part(origin: Option<&str>) -> bool {
    origin.is_some_and(|origin| {
        origin.starts_with(OLDER_ORIGIN) || origin.strip_prefix(PACK_ORIGIN) == Some(OF_OLDER)
    })
}

/// What lists name, by checksum and by game.
#[derive(Default)]
pub(crate) struct Names {
    sums: HashSet<String>,
    /// The games and files with a CRC and size.
    crcs: HashMap<String, HashSet<(String, String)>>,
    games: HashSet<String>,
}

fn crc(rom: &DatRomEntry) -> Option<String> {
    let (crc, size) = (rom.crc32.as_ref()?, rom.size_bytes?);
    Some(format!("{}/{size}", crc.to_ascii_lowercase()))
}

/// The checksums that prove what a file is. An MD5 counts where there is
/// nothing better: a result saved by SHA-1 does not find an entry by MD5.
fn strong(rom: &DatRomEntry) -> Vec<String> {
    let best: Vec<_> = [&rom.sha256, &rom.sha1].into_iter().flatten().collect();
    let sums = if best.is_empty() {
        rom.md5.iter().collect()
    } else {
        best
    };
    sums.into_iter()
        .map(|sum| sum.to_ascii_lowercase())
        .collect()
}

fn each_game(path: &Path, visit: &mut dyn FnMut(DatGameEntry)) -> Result<(), String> {
    super::parsers::visit_dat_file_raw(path, DatLimits::default(), &mut |game| {
        visit(game);
        Ok(())
    })
    .map(|_| ())
    .map_err(|error| error.to_string())
}

impl Names {
    pub(crate) fn add(&mut self, path: &Path) -> Result<(), String> {
        each_game(path, &mut |game| {
            for rom in &game.roms {
                self.add_file(&game.name, rom);
            }
            self.games.insert(game.name);
        })
    }

    fn add_file(&mut self, game: &str, rom: &DatRomEntry) {
        self.sums.extend(strong(rom));
        self.sums
            .extend(rom.md5.iter().map(|md5| md5.to_ascii_lowercase()));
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

/// Which games of an older list only it has.
#[derive(Default)]
pub(crate) struct OnlyThere {
    games: Vec<bool>,
    /// The files of those games that no list had so far.
    lost: Vec<(String, Vec<DatRomEntry>)>,
}

impl OnlyThere {
    /// What the list at `older` has and `names` lack. From then on `names`
    /// have it: the same list by its numbers does not bring it a second time.
    pub(crate) fn of(older: &Path, names: &mut Names) -> Result<Self, String> {
        let mut only = Self::default();
        each_game(older, &mut |game| {
            let files = game.roms.len();
            let lost: Vec<_> = game
                .roms
                .into_iter()
                .filter(|rom| names.lack(&game.name, rom))
                .collect();
            // A game under a new name that shares files with the old one is
            // the newer list's; it is checked again.
            let here =
                !lost.is_empty() && (lost.len() == files || names.games.contains(&game.name));
            only.games.push(here);
            only.lost
                .push((game.name, if here { lost } else { Vec::new() }));
        })?;
        for (game, files) in &only.lost {
            for rom in files {
                names.add_file(game, rom);
            }
        }
        Ok(only)
    }

    pub(crate) fn any(&self) -> bool {
        self.games.contains(&true)
    }

    pub(crate) fn all(&self) -> bool {
        !self.games.contains(&false)
    }

    /// Entries that are in another list of the system now need no older
    /// revision.
    pub(crate) fn leave(&mut self, there: &Names) {
        for (only, (game, files)) in self.games.iter_mut().zip(&self.lost) {
            *only &= files.iter().any(|rom| there.lack(game, rom));
        }
    }

    /// The list with these games alone; of one written in a way that cannot be
    /// taken apart the whole stays.
    pub(crate) fn cut(&self, list: Vec<u8>) -> Vec<u8> {
        only_these_games(&list, &self.games).unwrap_or(list)
    }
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
    // The last is how clrmamepro writes them, each from a line of its own.
    let kinds: [(&[u8], &[u8]); 3] = [
        (b"<game ", b"</game>"),
        (b"<machine ", b"</machine>"),
        (b"\ngame (", b"\n)"),
    ];
    let (open, close) = kinds
        .into_iter()
        .find(|(open, _)| find(0, open).is_some())?;
    let xml = open[0] == b'<';
    let mut left = Vec::new();
    let (mut at, mut game) = (0, 0);
    while let Some(start) = find(at, open) {
        let head = if xml {
            find(start, b">")?
        } else {
            start + open.len()
        };
        let mut end = if xml && list[head - 1] == b'/' {
            head + 1
        } else {
            find(head, close)? + close.len()
        };
        while xml && list.get(end).is_some_and(u8::is_ascii_whitespace) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_cut_in_either_way_of_writing() {
        let xml = "<datafile>\n<game name=\"A\"><rom/></game>\n<game name=\"B\"/>\n<game name=\"C\"></game>\n</datafile>";
        assert_eq!(
            only_these_games(xml.as_bytes(), &[false, true, false]).unwrap(),
            b"<datafile>\n<game name=\"B\"/>\n</datafile>"
        );
        let text = "clrmamepro (\n\tname \"L\"\n)\n\ngame (\n\tname \"A (1)\"\n)\n\ngame (\n\tname \"B\"\n)\n";
        assert_eq!(
            only_these_games(text.as_bytes(), &[false, true]).unwrap(),
            b"clrmamepro (\n\tname \"L\"\n)\n\n\ngame (\n\tname \"B\"\n)\n"
        );
        // Not as many as were read: nothing is cut.
        assert_eq!(only_these_games(text.as_bytes(), &[true]), None);
        assert_eq!(only_these_games(b"{}", &[]), None);
    }
}

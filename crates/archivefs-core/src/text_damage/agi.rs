//! Rebuilds the small files of a Sierra AGI game from the game itself.
//!
//! Written from the public description of the format. An index file is a row
//! of three-byte entries: a volume number and an offset, or `FF FF FF` for
//! none. Each offset leads to a resource that begins `12 34`. So of the bytes
//! a line ending may have been, the right one is the one whose entry leads to
//! a resource.

use super::line_endings::{Symbol, pairs, symbols};
use super::{Rebuilt, agi_objects};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// AGI games are a few hundred kilobytes; anything larger is not one.
const MAX_VOLUMES_BYTES: u64 = 32 * 1024 * 1024;
const MAX_INDEX_BYTES: u64 = 16 * 1024;
const V2_INDEXES: [&str; 4] = ["LOGDIR", "PICDIR", "VIEWDIR", "SNDDIR"];

/// The game's resources, which the copy left alone.
pub(super) struct Game {
    files: BTreeMap<String, PathBuf>,
    volumes: BTreeMap<u8, Vec<u8>>,
    /// One combined index with a header, and longer resource headers.
    combined: bool,
    indexes: Vec<String>,
}

fn read(path: &Path, limit: u64) -> Option<Vec<u8>> {
    (std::fs::metadata(path).ok()?.len() <= limit).then_some(())?;
    std::fs::read(path).ok()
}

impl Game {
    pub(super) fn open(folder: &Path) -> Option<Self> {
        let mut files = BTreeMap::new();
        for entry in std::fs::read_dir(folder).ok()?.take(4_096).flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_file())
                && let Some(name) = entry.file_name().to_str()
            {
                files.insert(name.to_ascii_uppercase(), entry.path());
            }
        }
        let (prefix, combined, indexes) = if files.contains_key("LOGDIR") {
            let indexes = V2_INDEXES
                .iter()
                .filter(|name| files.contains_key(**name))
                .map(|name| (*name).to_owned())
                .collect();
            (String::new(), false, indexes)
        } else {
            let mut found = files.keys().filter_map(|name| {
                let prefix = name.strip_suffix("DIR")?;
                (!prefix.is_empty() && files.contains_key(&format!("{prefix}VOL.0")))
                    .then(|| prefix.to_owned())
            });
            let prefix = found.next()?;
            if found.next().is_some() {
                return None;
            }
            let index = format!("{prefix}DIR");
            (prefix, true, vec![index])
        };
        let mut volumes = BTreeMap::new();
        let mut total = 0;
        for (name, path) in &files {
            let Some(number) = name
                .strip_prefix(&prefix)
                .and_then(|rest| rest.strip_prefix("VOL."))
                .and_then(|number| number.parse::<u8>().ok())
            else {
                continue;
            };
            let bytes = read(path, MAX_VOLUMES_BYTES)?;
            total += bytes.len() as u64;
            if total > MAX_VOLUMES_BYTES {
                return None;
            }
            volumes.insert(number, bytes);
        }
        (!volumes.is_empty()).then_some(Self {
            files,
            volumes,
            combined,
            indexes,
        })
    }

    /// The header and data of the resource an entry leads to.
    fn resource(&self, entry: [u8; 3]) -> Option<(&[u8], &[u8])> {
        let volume = self.volumes.get(&(entry[0] >> 4))?;
        let offset =
            usize::from(entry[0] & 15) << 16 | usize::from(entry[1]) << 8 | usize::from(entry[2]);
        let length = if self.combined { 7 } else { 5 };
        let header = volume.get(offset..offset + length)?;
        // The third byte repeats the volume number (its top bit says how a
        // picture is packed).
        if header[..2] != [0x12, 0x34] || header[2] & 127 != entry[0] >> 4 {
            return None;
        }
        let size = usize::from(u16::from_le_bytes([header[length - 2], header[length - 1]]));
        let data = volume.get(offset + length..offset + length + size)?;
        Some((header, data))
    }

    fn resolves(&self, entry: [u8; 3]) -> bool {
        entry == [0xff; 3] || self.resource(entry).is_some()
    }

    fn unresolved(&self, entries: &[u8]) -> usize {
        entries
            .chunks(3)
            .filter(|entry| !<[u8; 3]>::try_from(*entry).is_ok_and(|entry| self.resolves(entry)))
            .count()
    }

    pub(super) fn file(&self, name: &str, limit: u64) -> Option<Vec<u8>> {
        read(self.files.get(name)?, limit)
    }
}

/// A position between two entries: the next symbol, and whether the `0A` of a
/// pair read as both bytes is still to come.
type Place = (usize, bool);

#[derive(Clone, Copy)]
struct Step {
    unresolved: usize,
    /// How many different readings reach this place equally well.
    ways: usize,
    before: Place,
    entry: [u8; 3],
}

/// Every way to read the next three bytes from `place`.
fn entries_from(symbols: &[Symbol], place: Place) -> Vec<([u8; 3], Place)> {
    let mut open = vec![([0_u8; 3], place)];
    for byte in 0..3 {
        let mut next = Vec::with_capacity(open.len());
        for (entry, (at, half)) in open {
            let mut push = |value: u8, place: Place| {
                let mut entry = entry;
                entry[byte] = value;
                next.push((entry, place));
            };
            if half {
                push(b'\n', (at + 1, false));
                continue;
            }
            match symbols.get(at) {
                None => {}
                Some(Some(value)) => push(*value, (at + 1, false)),
                Some(None) => {
                    push(b'\n', (at + 1, false));
                    push(b'\r', (at + 1, false));
                    push(b'\r', (at, true));
                }
            }
        }
        open = next;
    }
    open
}

struct Body {
    entries: Vec<u8>,
    unresolved: usize,
    ways: usize,
}

/// The reading of `symbols` from `start` that leaves the fewest entries
/// leading nowhere.
fn read_entries(game: &Game, symbols: &[Symbol], start: Place) -> Option<Body> {
    let mut steps: HashMap<Place, Step> = HashMap::new();
    let mut open = BTreeSet::from([start]);
    steps.insert(
        start,
        Step {
            unresolved: 0,
            ways: 1,
            before: start,
            entry: [0; 3],
        },
    );
    while let Some(place) = open.pop_first() {
        let from = steps[&place];
        for (entry, next) in entries_from(symbols, place) {
            let unresolved = from.unresolved + usize::from(!game.resolves(entry));
            let step = Step {
                unresolved,
                ways: from.ways,
                before: place,
                entry,
            };
            match steps.get_mut(&next) {
                Some(known) if known.unresolved < unresolved => {}
                Some(known) if known.unresolved == unresolved => {
                    known.ways = known.ways.saturating_add(from.ways);
                }
                _ => {
                    steps.insert(next, step);
                    open.insert(next);
                }
            }
        }
    }
    let mut place = (symbols.len(), false);
    let last = *steps.get(&place)?;
    let mut entries = Vec::new();
    while place != start {
        let step = steps[&place];
        entries.push(step.entry);
        place = step.before;
    }
    entries.reverse();
    Some(Body {
        entries: entries.concat(),
        unresolved: last.unresolved,
        ways: last.ways,
    })
}

/// The combined index begins with four offsets, one for each kind.
const COMBINED_HEADER: usize = 8;

fn header_fits(header: &[u8], length: usize) -> bool {
    let at = |index: usize| usize::from(u16::from_le_bytes([header[index], header[index + 1]]));
    let starts = [at(0), at(2), at(4), at(6), length];
    starts[0] == COMBINED_HEADER
        && starts
            .windows(2)
            .all(|pair| pair[0] < pair[1] && (pair[1] - pair[0]) % 3 == 0)
}

fn headers_from(symbols: &[Symbol]) -> Vec<(Vec<u8>, Place)> {
    let mut open = vec![(Vec::new(), (0, false))];
    for _ in 0..COMBINED_HEADER {
        let mut next = Vec::new();
        for (bytes, (at, half)) in open {
            let mut push = |value: u8, place: Place| {
                let mut bytes: Vec<u8> = bytes.clone();
                bytes.push(value);
                next.push((bytes, place));
            };
            match symbols.get(at) {
                _ if half => push(b'\n', (at + 1, false)),
                None => {}
                Some(Some(value)) => push(*value, (at + 1, false)),
                Some(None) => {
                    push(b'\n', (at + 1, false));
                    push(b'\r', (at + 1, false));
                    push(b'\r', (at, true));
                }
            }
        }
        open = next;
    }
    open
}

struct Index {
    bytes: Vec<u8>,
    unresolved: usize,
    ways: usize,
}

fn read_index(game: &Game, symbols: &[Symbol]) -> Option<Index> {
    if !game.combined {
        return read_entries(game, symbols, (0, false)).map(|body| Index {
            bytes: body.entries,
            unresolved: body.unresolved,
            ways: body.ways,
        });
    }
    let mut best: Option<Index> = None;
    for (header, start) in headers_from(symbols) {
        let Some(body) = read_entries(game, symbols, start) else {
            continue;
        };
        if !header_fits(&header, COMBINED_HEADER + body.entries.len()) {
            continue;
        }
        let found = Index {
            bytes: [header, body.entries].concat(),
            unresolved: body.unresolved,
            ways: body.ways,
        };
        match &mut best {
            Some(best) if best.unresolved < found.unresolved => {}
            Some(best) if best.unresolved == found.unresolved => {
                best.ways = best.ways.saturating_add(found.ways);
            }
            best => *best = Some(found),
        }
    }
    best
}

/// The files of this game that hold line endings, rebuilt. Empty when this is
/// not an AGI game, when nothing needs rebuilding, or when a file shows it was
/// never copied as text.
pub(super) fn rebuild(folder: &Path) -> Vec<Rebuilt> {
    let Some(game) = Game::open(folder) else {
        return Vec::new();
    };
    let mut rebuilt = Vec::new();
    let mut rooms = None;
    for (number, name) in game.indexes.iter().enumerate() {
        let Some(bytes) = game.file(name, MAX_INDEX_BYTES) else {
            return Vec::new();
        };
        let Some(found) = symbols(&bytes) else {
            return Vec::new();
        };
        let changed = pairs(&found) > 0;
        let index = if changed {
            let Some(index) = read_index(&game, &found) else {
                return Vec::new();
            };
            let skip = if game.combined { COMBINED_HEADER } else { 0 };
            let before = game.unresolved(bytes.get(skip..).unwrap_or_default());
            rebuilt.push(Rebuilt {
                name: name.clone(),
                // Nothing in it led anywhere wrong: these may be its own bytes.
                proven: before > index.unresolved,
                certain: index.ways == 1 && index.unresolved == 0,
                unique: index.ways == 1,
                main: number == 0,
                bytes: index.bytes.clone(),
            });
            index.bytes
        } else {
            bytes
        };
        if number == 0 {
            rooms = Some(logic_entries(&game, &index));
        }
    }
    if let (Some(bytes), Some(logic)) = (game.file("OBJECT", MAX_INDEX_BYTES), rooms)
        && let Some(found) = symbols(&bytes)
        && pairs(&found) > 0
    {
        let rooms: BTreeSet<u8> = logic
            .iter()
            .filter(|(_, entry)| game.resource(*entry).is_some())
            .map(|(number, _)| *number)
            .collect();
        let words = || vocabulary(&game, &logic);
        let reading = agi_objects::rebuild(&found, &rooms, &words);
        rebuilt.push(Rebuilt {
            name: "OBJECT".into(),
            proven: false,
            certain: reading.as_ref().is_some_and(|reading| reading.certain),
            unique: false,
            main: false,
            bytes: reading.map_or(bytes, |reading| reading.bytes),
        });
    }
    rebuilt
}

/// Entry number and entry of each logic resource (a room is one of them).
fn logic_entries(game: &Game, index: &[u8]) -> Vec<(u8, [u8; 3])> {
    let entries = if game.combined {
        let at = |at: usize| {
            index
                .get(at..at + 2)
                .map(|bytes| usize::from(u16::from_le_bytes([bytes[0], bytes[1]])))
        };
        at(0)
            .zip(at(2))
            .and_then(|(start, end)| index.get(start..end))
            .unwrap_or_default()
    } else {
        index
    };
    entries
        .chunks_exact(3)
        .zip(0..=u8::MAX)
        .map(|(entry, number)| (number, [entry[0], entry[1], entry[2]]))
        .collect()
}

/// Every word the game knows: the ones a player may type and the ones in its
/// own messages.
fn vocabulary(game: &Game, logic: &[(u8, [u8; 3])]) -> BTreeSet<String> {
    let mut words = BTreeSet::new();
    if let Some(bytes) = game.file("WORDS.TOK", 256 * 1024) {
        typed_words(&bytes, &mut words);
    }
    for (_, entry) in logic {
        let Some((header, data)) = game.resource(*entry) else {
            continue;
        };
        // Compressed logic holds its messages plain; stored logic holds them
        // enciphered, as everywhere else in the game.
        let full = usize::from(u16::from_le_bytes([header[3], header[4]]));
        let text = if game.combined && full != data.len() {
            messages(&unpack(data, full), false)
        } else {
            messages(data, true)
        };
        for word in text.split(|byte| !byte.is_ascii_alphabetic() && *byte != b'\'') {
            if word.len() > 1 {
                words.insert(String::from_utf8_lossy(word).to_ascii_lowercase());
            }
        }
    }
    words
}

/// The typed words: each gives how much of the one before it keeps, then the
/// rest of its letters inverted, the last one marked.
fn typed_words(bytes: &[u8], words: &mut BTreeSet<String>) {
    let mut at = 52;
    let mut word: Vec<u8> = Vec::new();
    while let Some(keep) = bytes.get(at) {
        word.truncate(usize::from(*keep));
        at += 1;
        while let Some(byte) = bytes.get(at) {
            at += 1;
            word.push((byte & 127) ^ 127);
            if byte & 128 != 0 {
                break;
            }
        }
        at += 2;
        for part in word.split(|byte| *byte == b' ') {
            words.insert(String::from_utf8_lossy(part).to_ascii_lowercase());
        }
    }
}

/// The text after a logic resource's code and table of message positions.
fn messages(logic: &[u8], enciphered: bool) -> Vec<u8> {
    let Some(start) = logic
        .get(..2)
        .map(|bytes| usize::from(u16::from_le_bytes([bytes[0], bytes[1]])) + 2)
    else {
        return Vec::new();
    };
    let Some(count) = logic.get(start) else {
        return Vec::new();
    };
    let text = logic
        .get(start + 3 + 2 * usize::from(*count)..)
        .unwrap_or_default();
    if !enciphered {
        return text.to_vec();
    }
    text.iter()
        .enumerate()
        .map(|(at, byte)| agi_objects::cipher(*byte, at))
        .collect()
}

/// LZW with codes of 9 to 11 bits, lowest bit first; 256 starts afresh and
/// 257 ends.
fn unpack(data: &[u8], size: usize) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(size);
    // Where in `out` each code's string is, and how long it is.
    let mut strings: Vec<(usize, usize)> = Vec::new();
    let (mut bits, mut held, mut width) = (0_u32, 0_u32, 9);
    let mut last: Option<(usize, usize)> = None;
    let mut input = data.iter();
    while out.len() < size {
        while held < width {
            let Some(byte) = input.next() else { return out };
            bits |= u32::from(*byte) << held;
            held += 8;
        }
        let code = (bits & ((1 << width) - 1)) as usize;
        bits >>= width;
        held -= width;
        if code == 257 {
            break;
        }
        if code == 256 {
            strings.clear();
            width = 9;
            last = None;
            continue;
        }
        let start = out.len();
        if code < 256 {
            out.push(code as u8);
        } else {
            // A string of its own making: the last one and its first byte.
            let found = strings
                .get(code - 258)
                .copied()
                .or_else(|| last.map(|(at, length)| (at, length + 1)));
            let Some((at, length)) = found else {
                return out;
            };
            for offset in 0..length {
                let Some(byte) = out.get(at + offset).copied() else {
                    return out;
                };
                out.push(byte);
            }
        }
        if let Some((at, length)) = last {
            strings.push((at, length + 1));
            if strings.len() + 258 > (1 << width) - 1 && width < 11 {
                width += 1;
            }
        }
        last = Some((start, out.len() - start));
    }
    out
}

#[cfg(test)]
pub(super) mod tests;

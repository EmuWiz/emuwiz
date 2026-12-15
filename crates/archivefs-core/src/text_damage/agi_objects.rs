//! The list of things a player can carry in a Sierra AGI game: a table of
//! name positions and rooms, then the names, all enciphered with a fixed key.
//!
//! Every position must lead to the start of a name, which settles most of what
//! a line ending may have been. A letter inside a name is settled by the words
//! the game itself uses.

use super::line_endings::Symbol;
use std::collections::{BTreeMap, BTreeSet};

const KEY: &[u8; 11] = b"Avis Durgan";
/// Bytes of one table entry, and of the header before the table.
const ENTRY: usize = 3;
/// More readings than this are not followed.
const MOST: usize = 512;

pub(super) fn cipher(byte: u8, at: usize) -> u8 {
    byte ^ KEY[at % KEY.len()]
}

pub(super) struct Reading {
    pub(super) bytes: Vec<u8>,
    /// Only one reading fits the game.
    pub(super) certain: bool,
}

/// What a symbol may have been, deciphered, when it begins at `at`.
fn readings(symbol: Symbol, at: usize) -> Vec<Vec<u8>> {
    let plain = |bytes: &[u8]| -> Vec<u8> {
        bytes
            .iter()
            .enumerate()
            .map(|(offset, byte)| cipher(*byte, at + offset))
            .collect()
    };
    match symbol {
        Some(byte) => vec![plain(&[byte])],
        None => vec![plain(b"\n"), plain(b"\r"), plain(b"\r\n")],
    }
}

/// The table, deciphered, and the symbol after it.
fn tables(symbols: &[Symbol], rooms: &BTreeSet<u8>) -> Vec<(Vec<u8>, usize)> {
    let mut found = Vec::new();
    // Deciphered so far, the next symbol, and whether a room was one of
    // several readings.
    let mut open = vec![(Vec::<u8>::new(), 0_usize)];
    while let Some((table, next)) = open.pop() {
        let size = table
            .get(..2)
            .map(|bytes| usize::from(u16::from_le_bytes([bytes[0], bytes[1]])));
        if size.is_some_and(|size| size == 0 || !size.is_multiple_of(ENTRY) || size > 3_000) {
            continue;
        }
        if size.is_some_and(|size| table.len() == size + ENTRY) {
            found.push((table, next));
            if found.len() > MOST {
                return Vec::new();
            }
            continue;
        }
        let Some(symbol) = symbols.get(next) else {
            continue;
        };
        for reading in readings(*symbol, table.len()) {
            let mut longer = table.clone();
            longer.extend(reading);
            if size.is_some_and(|size| longer.len() > size + ENTRY) {
                continue;
            }
            let entry_fits = |end: usize| {
                let entry = &longer[end - ENTRY..end];
                let name = usize::from(u16::from_le_bytes([entry[0], entry[1]]));
                let open_room = symbol.is_none();
                size.is_some_and(|size| name >= size && name < symbols.len() * 2)
                    && (!open_room || matches!(entry[2], 0 | 255) || rooms.contains(&entry[2]))
            };
            let complete = longer.len() / ENTRY * ENTRY;
            if complete > ENTRY && complete > table.len() && !entry_fits(complete) {
                continue;
            }
            open.push((longer, next + 1));
        }
        if open.len() > MOST {
            return Vec::new();
        }
    }
    found
}

/// The names read so far: for each, every reading of it.
struct Names {
    names: Vec<BTreeSet<Vec<u8>>>,
    /// Two different rows of names end at the same place.
    tied: bool,
}

/// One name from symbol `next`, beginning at byte `at`: its readings and the
/// symbol after its closing zero.
fn name_from(symbols: &[Symbol], next: usize, at: usize) -> Vec<(Vec<u8>, usize)> {
    let mut found = Vec::new();
    let mut open = vec![(Vec::<u8>::new(), next)];
    while let Some((name, next)) = open.pop() {
        let Some(symbol) = symbols.get(next) else {
            // The last name may lack its zero.
            found.push((name, next));
            continue;
        };
        for reading in readings(*symbol, at + name.len()) {
            let mut longer = name.clone();
            longer.extend(&reading);
            if reading.last() == Some(&0) {
                found.push((longer, next + 1));
            } else if reading.iter().all(|byte| (32..127).contains(byte)) {
                open.push((longer, next + 1));
            }
        }
        if open.len() + found.len() > MOST {
            return Vec::new();
        }
    }
    found
}

/// Every row of names after `table` in which each position leads to a name.
fn names_after(symbols: &[Symbol], table: &[u8], next: usize) -> Vec<Names> {
    let starts: BTreeSet<usize> = table
        .chunks_exact(ENTRY)
        .skip(1)
        .map(|entry| usize::from(u16::from_le_bytes([entry[0], entry[1]])) + ENTRY)
        .collect();
    let mut open = BTreeMap::from([(
        (next, table.len()),
        Names {
            names: Vec::new(),
            tied: false,
        },
    )]);
    let mut complete = Vec::new();
    while let Some(((next, at), so_far)) = open.pop_first() {
        if next == symbols.len() {
            if starts.last().is_none_or(|last| *last < at) {
                complete.push(so_far);
            }
            continue;
        }
        let mut ends: BTreeMap<(usize, usize), BTreeSet<Vec<u8>>> = BTreeMap::new();
        for (name, after) in name_from(symbols, next, at) {
            let end = at + name.len();
            // A name that something leads into the middle of is not one name.
            if starts.range(at + 1..end).next().is_none() {
                ends.entry((after, end)).or_default().insert(name);
            }
        }
        for (end, readings) in ends {
            let mut names = so_far.names.clone();
            names.push(readings);
            let tied = so_far.tied;
            open.entry(end)
                .and_modify(|known| known.tied = true)
                .or_insert(Names { names, tied });
        }
        if open.len() > MOST {
            return Vec::new();
        }
    }
    // The last name may lack its zero, but only where no reading gives it one.
    let closed = |row: &Names| {
        row.names
            .last()
            .is_some_and(|name| name.iter().all(|reading| reading.last() == Some(&0)))
    };
    if complete.iter().any(closed) {
        complete.retain(closed);
    }
    complete
}

fn words_of(name: &[u8]) -> impl Iterator<Item = String> + '_ {
    name.split(|byte| !byte.is_ascii_alphabetic())
        .filter(|word| word.len() > 1)
        .map(|word| String::from_utf8_lossy(word).to_ascii_lowercase())
}

/// How many of its words the game never uses elsewhere.
fn unknown_words(name: &[u8], known: &BTreeSet<String>) -> usize {
    words_of(name)
        .filter(|word| {
            !known.contains(word)
                && !word
                    .strip_suffix('s')
                    .is_some_and(|single| known.contains(single))
        })
        .count()
}

/// Whether a name is written the way names are: no `~` and the like, and no
/// star between two letters.
fn usual(name: &[u8]) -> bool {
    !name.iter().any(|byte| b"~`|{}[]\\^_".contains(byte))
        && !name.windows(3).any(|near| {
            near[1] == b'*' && near[0].is_ascii_alphabetic() && near[2].is_ascii_alphabetic()
        })
}

/// The sign a name ends with, if it is not a letter or digit.
fn closing_sign(name: &[u8]) -> Option<u8> {
    name.strip_suffix(&[0])
        .unwrap_or(name)
        .last()
        .copied()
        .filter(|byte| !byte.is_ascii_alphanumeric())
}

/// The reading the game's own words and other names agree with. `true` when
/// there is exactly one.
fn choose(
    readings: &BTreeSet<Vec<u8>>,
    known: &BTreeSet<String>,
    closing: &BTreeMap<u8, usize>,
) -> (Vec<u8>, bool) {
    let mut left: Vec<&Vec<u8>> = readings.iter().collect();
    if left.len() > 1 {
        if left.iter().any(|name| usual(name)) {
            left.retain(|name| usual(name));
        }
        let fewest = left.iter().map(|name| unknown_words(name, known)).min();
        left.retain(|name| Some(unknown_words(name, known)) == fewest);
    }
    if left.len() > 1 {
        // Many games mark a kind of item by the sign after its name.
        let uses = |name: &Vec<u8>| {
            closing_sign(name)
                .and_then(|sign| closing.get(&sign))
                .copied()
                .unwrap_or(0)
        };
        if left.iter().any(|name| uses(name) >= 3) && left.iter().any(|name| uses(name) == 0) {
            left.retain(|name| uses(name) > 0);
        }
    }
    (left[0].clone(), left.len() == 1)
}

/// The list rebuilt. `words` is asked for only when a letter is open.
pub(super) fn rebuild(
    symbols: &[Symbol],
    rooms: &BTreeSet<u8>,
    words: &dyn Fn() -> BTreeSet<String>,
) -> Option<Reading> {
    let mut candidates: BTreeMap<Vec<u8>, bool> = BTreeMap::new();
    let mut vocabulary = None;
    for (table, next) in tables(symbols, rooms) {
        for row in names_after(symbols, &table, next) {
            let known = vocabulary.get_or_insert_with(words);
            let mut known = known.clone();
            let mut closing = BTreeMap::new();
            for name in row.names.iter().filter(|readings| readings.len() == 1) {
                let name = name.first()?;
                known.extend(words_of(name));
                if let Some(sign) = closing_sign(name) {
                    *closing.entry(sign).or_insert(0) += 1;
                }
            }
            let mut plain = table.clone();
            let mut certain = !row.tied;
            for readings in &row.names {
                let (name, sure) = choose(readings, &known, &closing);
                certain &= sure;
                plain.extend(name);
            }
            let bytes = plain
                .iter()
                .enumerate()
                .map(|(at, byte)| cipher(*byte, at))
                .collect();
            candidates.insert(bytes, certain);
        }
    }
    let alone = candidates.len() == 1;
    // With several, one whose every letter is settled is the better guess.
    candidates
        .into_iter()
        .max_by_key(|(_, certain)| *certain)
        .map(|(bytes, certain)| Reading {
            bytes,
            certain: certain && alone,
        })
}

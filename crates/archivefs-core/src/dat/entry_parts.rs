//! Whether a catalogue entry can stand for a whole game.
//!
//! Lists in ClrMamePro text form often give every file an entry of its own:
//! one disk of several, one side of a tape, the largest track of a disc. An
//! archive that holds that one file has everything the *entry* lists, and is
//! still only part of the game. Such an entry is marked as
//! [`DatGameEntry::unsupported_structure`], so no set built from it is ever
//! complete, and nothing is verified, renamed or counted by it. The names
//! decide here only against an entry; they never verify anything, and any
//! doubt means "not whole".

use std::collections::{HashMap, HashSet};

use super::model::{DatEcosystem, DatGameEntry};

/// Words for a part of a game, when a number or letter follows them.
const PARTS: [&str; 14] = [
    "disk", "disks", "disc", "discs", "diskette", "side", "tape", "cassette", "part", "track",
    "reel", "cd", "dvd", "layer",
];
/// What a bracket of its own says when it names one disk or file of several.
const ROLES: [&str; 29] = [
    "and",
    "boot",
    "character",
    "data",
    "ending",
    "game",
    "graphics",
    "install",
    "installer",
    "main",
    "map",
    "maps",
    "master",
    "music",
    "opening",
    "program",
    "programs",
    "save",
    "scenario",
    "sound",
    "startup",
    "user",
    "utilities",
    "utility",
    "work",
    "intro",
    "demo",
    "loader",
    "code",
];
/// Words that make a numbered bracket another version, not another part.
const VERSIONS: [&str; 24] = [
    "rev",
    "version",
    "ver",
    "v",
    "beta",
    "alpha",
    "proto",
    "prototype",
    "demo",
    "alt",
    "sample",
    "issue",
    "vol",
    "volume",
    "no",
    "release",
    "preview",
    "build",
    "hack",
    "trainer",
    "update",
    "tr",
    "level",
    "levels",
];
/// How TOSEC's square brackets for changed dumps begin (`[cr`, `[h2`, ...).
const DUMP_FLAGS: [&str; 11] = ["a", "b", "cr", "f", "h", "m", "o", "p", "t", "u", "tr"];
/// Files that say which tracks a disc has.
const SHEETS: [&str; 6] = ["cue", "gdi", "ccd", "mds", "toc", "m3u"];
/// Files that are always only part of a disc.
const DISC_PIECES: [&str; 7] = ["sub", "mdf", "wav", "ape", "flac", "ogg", "mp3"];
/// Larger than any cartridge that comes as `.bin`, so an image of a disc.
const LARGEST_CARTRIDGE: u64 = 32 << 20;

/// Marks every entry of one catalogue that cannot stand for a whole game.
pub(crate) fn mark(games: &mut [DatGameEntry], ecosystem: DatEcosystem) {
    // The chips of an arcade machine are no tracks of a disc.
    let discs = !matches!(ecosystem, DatEcosystem::MAMEArcade | DatEcosystem::FBNeo);
    let whole = whole_by_name(games);
    for (game, whole) in games.iter_mut().zip(whole) {
        // Only X68000 lists have DIM images, all named the TOSEC way.
        let dim = matches!(&game.roms[..], [rom] if rom.name.to_lowercase().ends_with(".dim"));
        game.unsupported_structure |= is_part(game, discs) || (dim && !whole);
    }
    // Parts that only show next to each other: `[city data 1]`, `[city data 2]`.
    let mut names: HashMap<String, HashSet<String>> = HashMap::new();
    let numbered = |game: &DatGameEntry| {
        let [rom] = &game.roms[..] else { return None };
        let same = without_numbers(&rom.name);
        same.map(|same| (same, rom.name.to_lowercase()))
    };
    for (same, name) in games.iter().filter_map(numbered) {
        names.entry(same).or_default().insert(name);
    }
    for game in games {
        if numbered(game).is_some_and(|(same, _)| names[&same].len() > 1) {
            game.unsupported_structure = true;
        }
    }
}

/// For each entry, whether its one file is by its TOSEC name a game of its own:
/// after `Title (year)(publisher)` come only marks known to say nothing about
/// a part, and no other entry of that release has anything else there. What is
/// not known is not harmless, so an unforeseen name is never a whole game.
pub(crate) fn whole_by_name(games: &[DatGameEntry]) -> Vec<bool> {
    let releases: Vec<Option<(String, bool)>> = games
        .iter()
        .map(|game| {
            let [rom] = &game.roms[..] else { return None };
            let (stem, _) = rom.name.rsplit_once('.')?;
            let (release, rest) = release(stem)?;
            Some((release, is_harmless(rest)))
        })
        .collect();
    let in_parts: HashSet<&str> = releases
        .iter()
        .flatten()
        .filter(|(_, harmless)| !harmless)
        .map(|(release, _)| release.as_str())
        .collect();
    releases
        .iter()
        .map(|found| {
            found
                .as_ref()
                .is_some_and(|(release, _)| !in_parts.contains(release.as_str()))
        })
        .collect()
}

/// `Title (year)(publisher)` in lower case, and what follows it.
fn release(stem: &str) -> Option<(String, &str)> {
    let year = |text: &str| {
        let mut groups = text.split('-');
        let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit() || b == b'x');
        groups.next().is_some_and(|year| {
            year.len() == 4 && (year.starts_with("19") || year.starts_with("20")) && digits(year)
        }) && groups.all(|group| group.len() == 2 && digits(group))
    };
    stem.match_indices('(').find_map(|(at, _)| {
        let (text, rest) = stem[at + 1..].split_once(')')?;
        let (_, rest) = rest.strip_prefix('(')?.split_once(')')?;
        let title = stem[..stem.len() - rest.len()].to_lowercase();
        (at > 0 && year(text)).then_some((title, rest))
    })
}

/// Whether `rest` of a TOSEC name has only its marks for a country, language
/// or development status, for a single disk, and for a changed dump.
fn is_harmless(mut rest: &str) -> bool {
    loop {
        rest = rest.trim_start();
        let (known, after) = if rest.is_empty() {
            return true;
        } else if let Some((text, after)) = rest.strip_prefix('(').and_then(|r| r.split_once(')')) {
            let codes = |case: fn(&u8) -> bool| {
                text.split('-')
                    .all(|code| code.len() == 2 && code.as_bytes().iter().all(case))
            };
            let known = codes(u8::is_ascii_uppercase)
                || codes(u8::is_ascii_lowercase)
                || [
                    "alpha",
                    "beta",
                    "preview",
                    "pre-release",
                    "proto",
                    "Disk 1 of 1",
                ]
                .contains(&text);
            (known, after)
        } else if let Some((text, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            let flag = text.split(' ').next().unwrap_or(text);
            let flag = flag.trim_end_matches(|c: char| c.is_ascii_digit());
            (text == "!" || DUMP_FLAGS.contains(&flag), after)
        } else {
            return false;
        };
        if !known {
            return false;
        }
        rest = after;
    }
}

/// Whether the entry is, or may be, only a part of a game.
fn is_part(game: &DatGameEntry, discs: bool) -> bool {
    let kind = |name: &str| {
        name.rsplit_once('.')
            .map(|(_, kind)| kind.to_ascii_lowercase())
            .unwrap_or_default()
    };
    let sheet = |name: &str| SHEETS.contains(&kind(name).as_str());
    if game.roms.len() > 1 && game.roms.iter().any(|rom| sheet(&rom.name)) {
        return false; // A disc with the sheet that lists its tracks.
    }
    let track = |rom: &super::model::DatRomEntry| {
        let kind = kind(&rom.name);
        // Raw sectors have 2352 bytes, or 2448 with what lies between them.
        let raw = |size: u64| {
            size.is_multiple_of(2352) || size.is_multiple_of(2448) || size > LARGEST_CARTRIDGE
        };
        DISC_PIECES.contains(&kind.as_str())
            || (matches!(kind.as_str(), "bin" | "img" | "raw") && rom.size_bytes.is_none_or(raw))
    };
    if (discs && game.roms.iter().any(track)) || names_a_part(&game.name) {
        return true;
    }
    match &game.roms[..] {
        [rom] => {
            let stem = rom
                .name
                .rsplit_once('.')
                .map_or(&*rom.name, |(stem, _)| stem);
            sheet(&rom.name) || names_a_part(stem)
        }
        _ => false,
    }
}

/// Lower-case words and numbers of `text`; `disk1` and `diskb` are two, `1of2`
/// is three.
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let text = text.to_ascii_lowercase();
    for word in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        if let Some((number, of)) = word.split_once("of")
            && digits(number)
            && digits(of)
        {
            words.extend([number, "of", of].map(str::to_string));
            continue;
        }
        let joined = PARTS.iter().find_map(|part| {
            let rest = word.strip_prefix(part)?;
            let number = matches!(rest.len(), 1..=3) && rest.bytes().all(|b| b.is_ascii_digit());
            let letter = *part == "disk" && matches!(rest.as_bytes(), [b'a'..=b'h']);
            ((number || letter) && word != "cd32").then_some((*part, rest))
        });
        match joined {
            Some((part, rest)) => words.extend([part.to_string(), rest.to_string()]),
            None if !word.is_empty() => words.push(word.to_string()),
            None => {}
        }
    }
    words
}

/// A number, letter or numeral that tells parts apart.
fn is_count(word: &str) -> bool {
    word.len() == 1
        || (word.len() <= 3 && word.bytes().all(|b| b.is_ascii_digit()))
        || matches!(
            word,
            "ii" | "iii" | "iv" | "vi" | "vii" | "viii" | "ix" | "one" | "two" | "three" | "four"
        )
}

/// Takes `(Disk) 1 of 1` out of `words`; true when one of several is left.
fn one_of_several(words: &mut Vec<String>) -> bool {
    let number = |word: &String| {
        (word.len() <= 3)
            .then(|| word.parse::<u32>().ok())
            .flatten()
    };
    let mut at = 1;
    while at + 1 < words.len() {
        if words[at] == "of"
            && number(&words[at - 1]).is_some()
            && let Some(of) = number(&words[at + 1])
        {
            if of != 1 {
                return true;
            }
            let named = at >= 2 && PARTS.contains(&words[at - 2].as_str());
            words.drain(at - 1 - usize::from(named)..=at + 1);
            at = 1;
        } else {
            at += 1;
        }
    }
    false
}

/// The innermost brackets of `name`: whether they are round, and their text.
fn brackets(name: &str) -> Vec<(bool, &str)> {
    let mut found = Vec::new();
    let mut open = None;
    for (at, c) in name.char_indices() {
        match (c, open) {
            ('(' | '[', _) => open = Some((c, at + 1)),
            (')', Some(('(', from))) | (']', Some(('[', from))) => {
                found.push((c == ')', &name[from..at]));
                open = None;
            }
            _ => {}
        }
    }
    found
}

fn names_a_part(name: &str) -> bool {
    let known = |list: &[&str], word: &String| list.contains(&word.as_str());
    // TOSEC's own mark for a file nobody could place.
    let mut all = words(name);
    if all.starts_with(&["zzz".into(), "unk".into()]) || one_of_several(&mut all) {
        return true;
    }
    if all
        .windows(2)
        .any(|pair| known(&PARTS, &pair[0]) && is_count(&pair[1]))
    {
        return true;
    }
    brackets(name).into_iter().any(|(round, text)| {
        let mut group = words(text);
        one_of_several(&mut group);
        // The publisher of the disks for Nintendo's own Disk Writer kiosks.
        if group.is_empty() || group == ["disk", "writer"] {
            return false;
        }
        if group.len() <= 4 && group.iter().any(|word| known(&PARTS, word)) {
            return true;
        }
        // `(Data)`, `(Boot)`, `(2)`, `(B)`; from E on a letter is a region.
        let plain = |c: char| c.is_ascii_alphanumeric() || c == ' ';
        let counts = |word: &String| {
            matches!(word.as_bytes(), [b'0'..=b'9' | b'a'..=b'd'] | [b'0'..=b'9', b'0'..=b'9'])
        };
        round
            && text.chars().all(plain)
            && group != ["demo"]
            && group.iter().all(|word| known(&ROLES, word) || counts(word))
    })
}

/// `name` without the number at the end of brackets such as `[city data 1]`;
/// `None` when it has no such bracket.
fn without_numbers(name: &str) -> Option<String> {
    let mut rest = name.to_lowercase();
    let mut changed = false;
    for (_, text) in brackets(&name.to_lowercase()) {
        let group = words(text);
        let [before @ .., last] = &group[..] else {
            continue;
        };
        let flag = before.first().is_some_and(|first| {
            let flag = first.trim_end_matches(|c: char| c.is_ascii_digit());
            DUMP_FLAGS.contains(&flag)
        });
        let number = last.len() == 1 || (last.len() == 2 && last.parse::<u8>().is_ok());
        if number
            && !flag
            && before
                .iter()
                .any(|w| w.bytes().all(|b| b.is_ascii_alphabetic()))
            && !group.iter().any(|w| VERSIONS.contains(&w.as_str()))
        {
            rest = rest.replacen(text, &format!("{} #", before.join(" ")), 1);
            changed = true;
        }
    }
    changed.then_some(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_marks_a_part_is_seen_in_the_forms_the_lists_use() {
        for part in [
            "3 Danhenkei Meka Fuzzy (1990)(Maker)(Disk 1 of 2)",
            "Game (Disk 1) (Disk A)",
            "Game (1991)(DO)(Disk 08 of 10)(Disk 7)",
            "GAME (DISK B)",
            "Game [Disk 2]",
            "TimeRace_DiskB",
            "Detana!! TwinBee[X68000](1of2)83.1",
            "Game disk1",
            "Game (USA) (Disc 2)",
            "Game (USA) (Track 02)",
            "Game (USA) (Layer 1)",
            "Game (1987)(Maker)(Side B)",
            "Game (1987)(Maker)(Tape 1 of 1 Side A)",
            "Game (1987)(Maker)(Part 2 of 3)",
            "Game (1987)(Maker)(2 of 3)",
            "Game - Part II",
            "Game (1987)(Maker)(Disk 1 of 1)(Side A)",
            "Game (Germany) (Data Disk)",
            "Game (Germany) (v1.0) (Startup Disk)",
            "Game (1987)(Maker)(Save Disk - Character Disk)",
            "Game (1987)(Maker)(Boot)",
            "Game (1987)(Maker)(Scenario 2)",
            "Game (1987)(Maker)(B)",
            "ZZZ-UNK-Stn_b",
        ] {
            assert!(names_a_part(part), "{part}");
        }
        for whole in [
            "Santakun (199x)(Active)",
            "Game (1990)(Maker)[a2]",
            "Game (1990)(Maker)(Disk 1 of 1)",
            "Track & Field (USA)",
            "Side Arms (1988)(Capcom)",
            "Disco (1988)(Maker)",
            "Dizzy 4 - Magicland Dizzy (1990)(Code Masters)(48K-128K)",
            "Slowglass (1990)(Slowglass)(+3)(ES)",
            "Myth (1989)(System 3)",
            "Game (1994)(Maker)(CD32)",
            "Game (Japan) (Disk Writer)",
            "Game (Europe) (Coverdisk - Amiga Power - Issue 12)",
            "Game (U) [!]",
            "Game (USA) (Demo)",
            "Game (1989)(Kingsoft)[cr QTX][m doscopy]",
            "1000 Miglia - 1927-1933 Volume 1 (1992)(Simulmondo)(en-it)",
        ] {
            assert!(!names_a_part(whole), "{whole}");
        }
    }

    #[test]
    fn only_a_name_with_nothing_unknown_after_the_publisher_is_whole() {
        let whole = |stem: &str| release(stem).is_some_and(|(_, rest)| is_harmless(rest));
        for name in [
            "Santakun (199x)(Active)",
            "Game (Special) (1990-05-01)(Maker)(JP)(en-ja)[a2][h Someone]",
            "Game (1990)(Maker)(Disk 1 of 1)[cr]",
            "Game (1990)(Maker)(beta)[!]",
        ] {
            assert!(whole(name), "{name}");
        }
        for name in [
            "Detana!! TwinBee[X68000](1of2)83.1",
            "Abunai Tengu Densetsu (1989)(Alice Soft)(JP)(Disk A)",
            "Sim City (1990)(Imagineer)[city data 2]",
            "Super Daisenryaku 68K (1990)(System Soft)[map data]",
            "Game (1990)(Maker)(Something nobody foresaw)",
            "Game (1990)(Maker) and more",
            "Game (1990)",
            "ZZZ-UNK-A",
        ] {
            assert!(!whole(name), "{name}");
        }
    }

    #[test]
    fn only_numbered_brackets_that_are_no_version_tell_parts_apart() {
        let same = |a, b| {
            let (a, b) = (without_numbers(a), without_numbers(b));
            a.is_some() && a == b
        };
        assert!(same(
            "Game (1990)(X)[city data 1].dim",
            "Game (1990)(X)[city data 2].dim"
        ));
        assert!(!same(
            "Game (1990)(X)[city data 1].dim",
            "Other (1990)(X)[city data 2].dim"
        ));
        for version in [
            ("Game (Beta 1).nes", "Game (Beta 2).nes"),
            ("Game (Rev A).nes", "Game (Rev B).nes"),
            ("Game (1990-08-02).nes", "Game (1990-08-20).nes"),
            (
                "Game (1990)(X)[h Maker 1].bin",
                "Game (1990)(X)[h Maker 2].bin",
            ),
            ("Game (1990)(X)[a1].bin", "Game (1990)(X)[a2].bin"),
        ] {
            assert!(!same(version.0, version.1), "{version:?}");
        }
    }
}

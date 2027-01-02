//! Whether two catalogue entry names can be two spellings of one release.
//!
//! Catalogues of one system list the same bytes under different naming
//! conventions: `Tetris (World) (Rev 1)` in one, `Tetris Rev 1
//! (1989)(Nintendo)(W)` in another. This comparison is asked only after each
//! catalogue matched the same content cryptographically; it decides whether
//! their names contradict each other, never what a file is.
//!
//! It only ever says "compatible" when the titles are equal and neither name
//! carries an edition marker (revision, beta, hack, bad dump, alternate,
//! compilation...) the other lacks. Anything it does not recognise counts as
//! such a marker, so an unknown convention stays a disagreement.

use std::collections::BTreeSet;
use unicode_normalization::UnicodeNormalization;

/// Whether `a` and `b` name the same release; see the module documentation.
pub fn compatible_release_names(a: &str, b: &str) -> bool {
    if a == b || only_a_number_apart(a, b) {
        return true;
    }
    // A release number in front is said about the list, not the game. On one
    // side only: two different numbers are two entries.
    match (without_number(a), without_number(b)) {
        (Some(plain), None) => same_release(plain, b) || same_release(a, b),
        (None, Some(plain)) => same_release(a, plain) || same_release(a, b),
        _ => same_release(a, b),
    }
}

/// Whether one of the names is the other with a release number in front.
pub fn only_a_number_apart(a: &str, b: &str) -> bool {
    numbered_form_of(a, b) || numbered_form_of(b, a)
}

fn without_number(name: &str) -> Option<&str> {
    let (_, plain) = name.split_once(" - ")?;
    numbered_form_of(name, plain).then_some(plain)
}

fn same_release(a: &str, b: &str) -> bool {
    let (Some(a), Some(b)) = (Release::parse(a), Release::parse(b)) else {
        return false;
    };
    let optional_agree =
        |x: &BTreeSet<String>, y: &BTreeSet<String>| x.is_empty() || y.is_empty() || x == y;
    a.title == b.title
        && a.markers_beside(&b) == b.markers_beside(&a)
        && a.counts_languages_of(&b)
        && b.counts_languages_of(&a)
        && optional_agree(&a.regions, &b.regions)
        && optional_agree(&a.languages, &b.languages)
        && optional_agree(&a.video, &b.video)
        // Two names of the year-and-publisher convention must agree on both.
        && (a.year_publisher.is_none()
            || b.year_publisher.is_none()
            || a.year_publisher == b.year_publisher)
        && !video_contradicts(&a, &b)
        && !video_contradicts(&b, &a)
}

/// Which of `names` is the plain one, when the others only have a release
/// number in front of it: the name to show and to rename to, in whatever order
/// the catalogues come. `None` when they differ in anything else, or when none
/// of them is without a number.
pub fn plain_name(names: &[&str]) -> Option<usize> {
    names.iter().position(|plain| {
        names
            .iter()
            .all(|name| name == plain || numbered_form_of(name, plain))
    })
}

/// How authoritative a list's names are: 0 for the primary providers
/// (No-Intro, Redump), 1 for the others, 2 added when the list is a variant
/// (Flux, Bitstream, ...), 4 added for a list of a part of the system
/// ([`super::catalogue_recognition::lists_part_of_a_system`]), 8 for a list of unofficial releases
/// ([`lists_unofficial_releases`]): a part never goes before a game list, an
/// unofficial list never before an official one, a variant included. The
/// lower one names the game. A MAME software list only
/// supports: it never goes before a catalogue that names games.
pub fn naming_rank(ecosystem: super::model::DatEcosystem, list: &str) -> u8 {
    use super::model::DatEcosystem as E;
    if ecosystem == E::MAMESoftwareList {
        return u8::MAX;
    }
    let base = u8::from(!matches!(ecosystem, E::NoIntro | E::Redump));
    let weight = if lists_unofficial_releases(list) {
        UNOFFICIAL
    } else if ecosystem == E::Tosec && super::catalogue_recognition::lists_part_of_a_system(list) {
        PART
    } else {
        0
    };
    base + 2 * u8::from(list.contains('(')) + weight
}

/// What [`naming_rank`] adds for a list of a part of the system; more than any
/// game list can have.
const PART: u8 = 4;

/// What [`naming_rank`] adds for a list of unofficial releases; more than any
/// official list can have.
const UNOFFICIAL: u8 = 8;

/// What is added for what is left of an older revision: every list in its
/// newest form names a game before it.
/// Nothing [`naming_rank`] gives reaches it.
const OLDER: u8 = 16;

/// `rank` for what is left of an older revision.
pub(crate) fn rank_of_older_part(rank: u8) -> u8 {
    if rank == u8::MAX { rank } else { rank | OLDER }
}

/// Whether `rank` is that of what is left of an older revision.
pub(crate) fn ranks_as_older_part(rank: u8) -> bool {
    rank != u8::MAX && rank & OLDER != 0
}

/// How much a list with `rank` has to say against another: 0 a game list, 1 a
/// list of a part of the system, 2 one of unofficial releases. A match by a
/// lower one stands, whatever a higher one is unsure of. What is left of an
/// older revision weighs what its list does.
pub fn weight_of(rank: u8) -> u8 {
    ((rank & !OLDER) / PART).min(2)
}

/// Whether a list, by its own name, holds aftermarket, homebrew, translated or
/// otherwise unofficial releases, or discs collected outside Redump
/// ("Non-Redump"; No-Intro publishes those, so nothing else tells them apart).
pub fn lists_unofficial_releases(list: &str) -> bool {
    let list = list.to_ascii_lowercase();
    [
        "aftermarket",
        "homebrew",
        "translat",
        "unofficial",
        "unlicensed",
        "hacks",
        "non-redump",
    ]
    .iter()
    .any(|word| list.contains(word))
}

/// A name under which one catalogue verified a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedAs<'a> {
    pub name: &'a str,
    /// See [`naming_rank`].
    pub rank: u8,
    /// By SHA-1 or SHA-256.
    pub exact: bool,
}

/// Why no name is chosen from several.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoOneName {
    /// The names contradict each other, or not every match is exact.
    Differ,
    /// They name one release, but no list's names go before the others'.
    EqualRank,
}

/// The one name for a file that several catalogues verified: the only rule
/// for it, wherever a name is shown or offered. Names that differ by a
/// release number in front give the plain one; other names of one release
/// give the best-ranked list's. The order of `names` never matters.
pub fn one_name(names: &[VerifiedAs<'_>]) -> Result<usize, NoOneName> {
    let best = names.iter().map(|one| one.rank).min();
    let best = best.ok_or(NoOneName::Differ)?;
    let first = |name: &str| {
        let same = |one: &(usize, &VerifiedAs<'_>)| one.1.name == name;
        let all = names.iter().enumerate().filter(same);
        all.min_by_key(|(_, one)| one.rank).map(|(index, _)| index)
    };
    if names.iter().all(|one| one.name == names[0].name) {
        return first(names[0].name).ok_or(NoOneName::Differ);
    }
    let compatible = names.iter().enumerate().all(|(index, one)| {
        let rest = &names[index + 1..];
        one.exact
            && rest
                .iter()
                .all(|b| compatible_release_names(one.name, b.name))
    });
    let texts: Vec<&str> = names.iter().map(|one| one.name).collect();
    if let Some(plain) = plain_name(&texts).filter(|_| names.iter().all(|one| one.exact)) {
        return first(texts[plain]).ok_or(NoOneName::Differ);
    }
    if !compatible {
        return Err(NoOneName::Differ);
    }
    let leading = names.iter().filter(|one| one.rank == best);
    let leading: Vec<&str> = leading.map(|one| one.name).collect();
    let chosen = plain_name(&leading).ok_or(NoOneName::EqualRank)?;
    // A lower list may have the same name without its number.
    let plain = texts
        .iter()
        .find(|name| numbered_form_of(leading[chosen], name));
    first(plain.unwrap_or(&leading[chosen])).ok_or(NoOneName::Differ)
}

/// The name a file verified as `rom` of the entry `game` gets, without its
/// extension: the listed file name where it is the game's name, with whatever
/// else it says (a side, a track); else the game's name, as for an archive.
pub(crate) fn file_stem_for(game: &str, rom: Option<&str>) -> String {
    let Some(rom) = rom.filter(|rom| !rom.contains(['/', '\\'])) else {
        return game.to_string();
    };
    let stem = match rom.rsplit_once('.') {
        Some((stem, kind))
            if !stem.is_empty() && kind.bytes().all(|b| b.is_ascii_alphanumeric()) =>
        {
            stem
        }
        _ => rom,
    };
    let names_the_game = stem.to_lowercase().starts_with(&game.to_lowercase());
    if names_the_game || numbered_form_of(game, stem) {
        stem.to_string()
    } else {
        game.to_string()
    }
}

/// The stem a verified match proposes for its file. A disc image that was
/// verified as a whole by its tracks (a CHD, matched by `track-sha1`) is the
/// catalogue's game, so it takes the game's name: the ROM name saved for it is
/// only its first track file ("... (Track 01).bin"). The listed file name is
/// kept only for a file matched on its own (a single track, a side), and an
/// archive member or a loose disc takes the game's name as before.
pub(crate) fn proposed_stem(
    game: &str,
    rom: Option<&str>,
    whole_item: bool,
    matched_algorithm: Option<&str>,
) -> String {
    let whole_image =
        whole_item || matched_algorithm == Some(crate::dat::chd_track_audit::TRACK_SHA1);
    file_stem_for(game, rom.filter(|_| !whole_image))
}

/// `numbered` is exactly `plain` with a release number in front, as some
/// lists of the same catalogue publish it (`2921 - Game (USA)`). No-Intro uses
/// four forms, and only those count: `2921`, `x476`, `z002` and `xB14`.
fn numbered_form_of(numbered: &str, plain: &str) -> bool {
    let Some(prefix) = numbered
        .strip_suffix(plain)
        .and_then(|p| p.strip_suffix(" - "))
    else {
        return false;
    };
    let digits = prefix
        .strip_prefix("xB")
        .or_else(|| prefix.strip_prefix(['x', 'z']))
        .unwrap_or(prefix);
    !plain.is_empty() && prefix.len() == 4 && digits.bytes().all(|b| b.is_ascii_digit())
}

/// A European-only video standard against a release only for 60 Hz regions.
fn video_contradicts(video: &Release, regions: &Release) -> bool {
    let only = |codes: &[&str]| {
        !regions.regions.is_empty() && regions.regions.iter().all(|r| codes.contains(&r.as_str()))
    };
    (video.video.contains("pal") && only(&["us", "jp"]))
        || (video.video.contains("ntsc") && only(&["eu"]))
}

#[derive(Debug, Default)]
struct Release {
    title: String,
    regions: BTreeSet<String>,
    languages: BTreeSet<String>,
    /// How many languages, when only the number is given (`(M5)`).
    language_count: Option<usize>,
    video: BTreeSet<String>,
    /// Everything else that is said about the release.
    markers: BTreeSet<String>,
    year_publisher: Option<(String, String)>,
}

impl Release {
    /// The markers, without one that only repeats the publisher the other
    /// name gives in its own place.
    fn markers_beside(&self, other: &Self) -> BTreeSet<&str> {
        let publisher = other.year_publisher.as_ref().map(|(_, name)| name.as_str());
        self.markers
            .iter()
            .map(String::as_str)
            .filter(|marker| Some(*marker) != publisher)
            .collect()
    }

    fn counts_languages_of(&self, other: &Self) -> bool {
        self.language_count.is_none_or(|count| {
            (other.languages.is_empty() || other.languages.len() == count)
                && other.language_count.is_none_or(|also| also == count)
        })
    }

    fn parse(name: &str) -> Option<Self> {
        let start = name.find(['(', '[']).unwrap_or(name.len());
        let mut release = Self::default();
        let mut title = name[..start].trim();
        // A version written after the title is a marker, not part of it.
        if let Some((head, last)) = title.rsplit_once(' ') {
            let lower = last.to_ascii_lowercase();
            let version = lower.strip_prefix('v').is_some_and(|v| {
                v.starts_with(|c: char| c.is_ascii_digit())
                    && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '.')
            });
            if version {
                release.markers.insert(lower);
                title = head.trim_end();
            } else if let Some(head) = head
                .strip_suffix(" Rev")
                .filter(|_| lower.len() <= 2 && lower.chars().all(|c| c.is_ascii_alphanumeric()))
            {
                release.markers.insert(format!("rev {lower}"));
                title = head.trim_end();
            }
        }
        release.title = fold_title(title);
        if release.title.is_empty() {
            return None;
        }
        let groups = groups(&name[start..])?;
        // The year stands first, or after a `(demo ...)`. A date anywhere
        // else (`(Proto) (1994-08-12)`) is said about the release, and what
        // follows it is no publisher.
        let mut round = groups.iter().enumerate().filter(|(_, (round, _))| *round);
        let first = round
            .next()
            .filter(|(_, (_, text))| !text.to_ascii_lowercase().starts_with("demo"))
            .or_else(|| round.next());
        let year = first
            .filter(|(_, (_, text))| is_year(text))
            .map(|(at, _)| at);
        for (index, (round, text)) in groups.iter().enumerate() {
            let lower = text.to_ascii_lowercase();
            if !*round {
                if lower.starts_with("aka ") || lower == "!" || hardware_note(&lower) {
                    continue;
                }
                if is_dump_flag(&lower) || !lower.contains(' ') {
                    release.markers.insert(format!("[{lower}]"));
                } else {
                    // Words say the same in either kind of bracket.
                    release.markers.insert(lower);
                }
                continue;
            }
            match year {
                // The publisher always follows the year.
                Some(at) if index == at => {
                    let publisher = groups.get(at + 1).filter(|(round, _)| *round);
                    let (_, publisher) = publisher?;
                    // A date, not the year of a year-and-publisher name.
                    if !is_publisher(&publisher.to_ascii_lowercase()) {
                        return None;
                    }
                    release.year_publisher = Some((lower, publisher.to_ascii_lowercase()));
                }
                Some(at) if index == at + 1 => {}
                _ => release.note(&lower, text),
            }
        }
        // `(proto)[Proto 2]` says what `(Proto 2)` says.
        if release.markers.iter().any(|m| m.starts_with("proto ")) {
            release.markers.remove("proto");
        }
        Some(release)
    }

    fn note(&mut self, group: &str, written: &str) {
        if ["ntsc", "pal"].contains(&group) {
            self.video.insert(group.into());
            return;
        }
        let words: Vec<&str> = group.split(',').map(str::trim).collect();
        if let Some(found) = all(&words, region_word) {
            self.regions
                .extend(found.into_iter().flatten().map(|code| (*code).to_string()));
            return;
        }
        // Two-letter codes of the year-and-publisher names: capitals are
        // countries (`DE`), small letters languages (`de`).
        if self.year_publisher.is_some() && !written.contains(|c: char| c.is_ascii_lowercase()) {
            let codes: Vec<&str> = group.split('-').collect();
            if let Some(found) = all(&codes, country_code) {
                self.regions.extend(found.into_iter().map(String::from));
                return;
            }
            // A country not listed here is still a country, never a language.
            if codes
                .iter()
                .all(|code| code.len() == 2 && code.bytes().all(|b| b.is_ascii_lowercase()))
            {
                self.markers.insert(group.to_string());
                return;
            }
        }
        let langs: Vec<&str> = words.iter().flat_map(|w| w.split('-')).collect();
        if let Some(found) = all(&langs, language_code) {
            self.languages.extend(found.into_iter().map(String::from));
            return;
        }
        if hardware_note(group) {
            return;
        }
        if let Some(count) = group
            .strip_prefix('m')
            .and_then(|count| count.parse().ok())
            .filter(|count| (2..=20).contains(count))
        {
            self.language_count = Some(count);
            return;
        }
        self.markers.insert(group.to_string());
    }
}

/// Accessory support only some catalogues record; it names no edition.
fn hardware_note(text: &str) -> bool {
    [
        "sgb",
        "sgb enhanced",
        "gb compatible",
        "sgb enhanced, gb compatible",
    ]
    .contains(&text)
}

/// A dump flag of the year-and-publisher convention (`a`, `h2`, `f save`).
fn is_dump_flag(text: &str) -> bool {
    let flag = text.split(' ').next().unwrap_or("");
    let letters = flag.trim_end_matches(|c: char| c.is_ascii_digit());
    ["a", "b", "cr", "f", "h", "m", "o", "p", "t", "tr", "u", "v"].contains(&letters)
}

fn all<'a, T>(words: &[&'a str], read: impl Fn(&'a str) -> Option<T>) -> Option<Vec<T>> {
    words.iter().map(|word| read(word)).collect()
}

fn region_word(word: &str) -> Option<&'static [&'static str]> {
    Some(match word {
        "usa" => &["us"],
        "europe" => &["eu"],
        "japan" => &["jp"],
        "world" => &["us", "eu", "jp"],
        "asia" => &["as"],
        "australia" => &["au"],
        "brazil" => &["br"],
        "canada" => &["ca"],
        "china" => &["cn"],
        "france" => &["fr"],
        "germany" => &["de"],
        "italy" => &["it"],
        "korea" => &["kr"],
        "netherlands" => &["nl"],
        "spain" => &["es"],
        "sweden" => &["se"],
        "taiwan" => &["tw"],
        "united kingdom" | "uk" => &["gb"],
        "hong kong" => &["hk"],
        "russia" => &["ru"],
        _ => return None,
    })
}

fn country_code(code: &str) -> Option<&'static str> {
    const CODES: &[&str] = &[
        "us", "eu", "jp", "as", "au", "br", "ca", "cn", "fr", "de", "it", "kr", "nl", "es", "se",
        "tw", "gb", "hk", "ru",
    ];
    CODES.iter().copied().find(|known| *known == code)
}

fn language_code(code: &str) -> Option<&'static str> {
    const CODES: &[&str] = &[
        "en", "fr", "de", "es", "it", "nl", "pt", "sv", "no", "da", "fi", "ja", "zh", "ko", "pl",
        "ru",
    ];
    CODES.iter().copied().find(|known| *known == code)
}

/// Whether the group after a year can be a publisher, rather than a region,
/// a language or a marker of the release.
fn is_publisher(text: &str) -> bool {
    let words: Vec<&str> = text.split(',').map(str::trim).collect();
    let first = text.split(' ').next().unwrap_or("");
    let version = first
        .strip_prefix('v')
        .is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()));
    !version
        && all(&words, region_word).is_none()
        && all(&words, language_code).is_none()
        && ![
            "alt",
            "beta",
            "debug",
            "demo",
            "hack",
            "kiosk",
            "pirate",
            "preview",
            "program",
            "promo",
            "proto",
            "prototype",
            "rev",
            "sample",
            "test",
            "unl",
        ]
        .contains(&first)
}

fn is_year(text: &str) -> bool {
    let year = text.split('-').next().unwrap_or("");
    year.len() == 4
        && (year.starts_with("19") || year.starts_with("20"))
        && year[2..].chars().all(|c| c.is_ascii_digit() || c == 'x')
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || c == 'x' || c == '-')
}

/// The `(..)` and `[..]` groups of `tail`, or `None` when they are not plain
/// (nested, unclosed, or with other text between them).
fn groups(tail: &str) -> Option<Vec<(bool, String)>> {
    let mut found = Vec::new();
    let mut rest = tail.trim_start();
    while let Some(open) = rest.chars().next() {
        let close = match open {
            '(' => ')',
            '[' => ']',
            _ => return None,
        };
        let end = rest.find(close)?;
        let text = &rest[1..end];
        if text.is_empty() || text.contains(['(', '[']) {
            return None;
        }
        found.push((open == '(', text.trim().to_string()));
        rest = rest[end + 1..].trim_start();
    }
    Some(found)
}

/// Letters and digits only, lowercased, with a trailing article put back in
/// front (`Legend of Zelda, The - Oracle` and `The Legend of Zelda - Oracle`
/// fold alike). Letters of any script are kept.
fn fold_title(title: &str) -> String {
    // Accents on Latin letters only: marks of other scripts are letters.
    let mut plain = String::new();
    for c in title.nfd() {
        let accent = ('\u{300}'..='\u{36f}').contains(&c);
        if !(accent && plain.ends_with(|last: char| last.is_ascii_alphabetic())) {
            plain.push(c);
        }
    }
    let lower = plain.nfc().collect::<String>().to_lowercase();
    let lower = lower.replace('&', " and ").replace('+', " plus ");
    let (head, rest) = lower.split_once(" - ").unwrap_or((&lower, ""));
    let article = ["the", "a", "an"]
        .into_iter()
        .find_map(|word| Some((word, head.strip_suffix(&format!(", {word}"))?)));
    let joined = match article {
        Some((word, head)) => format!("{word} {head} {rest}"),
        None => format!("{head} {rest}"),
    };
    // Numbers stay apart (`1-10` is not `110`).
    let mut folded = String::new();
    let mut apart = false;
    for c in joined.chars() {
        if !c.is_alphanumeric() {
            apart = true;
            continue;
        }
        if apart && c.is_numeric() && folded.ends_with(char::is_numeric) {
            folded.push('-');
        }
        folded.push(c);
        apart = false;
    }
    folded
}

#[cfg(test)]
mod tests {
    use super::{compatible_release_names as same, file_stem_for, plain_name, proposed_stem};

    #[test]
    fn two_conventions_of_one_release_are_compatible() {
        for (a, b) in [
            (
                "Elevator Action (USA, Europe)",
                "Elevator Action (1991)(Taito)(EU-US)",
            ),
            (
                "Nekketsu Koukou Soccer-bu - World Cup Hen (Japan)",
                "Nekketsu Koukou Soccer-Bu - World Cup Hen (1991)(Technos)(JP)",
            ),
            (
                "Pocket Bomberman (USA, Europe) (SGB Enhanced)",
                "Pocket Bomber Man (1998)(Hudson)(EU-US)",
            ),
            (
                "Custer's Revenge (USA)",
                "Custer's Revenge (1982)(Mystique)(NTSC)",
            ),
            (
                "Legend of X, The - Y (USA)",
                "The Legend of X - Y (1993)(Z)(US)",
            ),
            (
                "Tetris (World) (v1.1)",
                "Tetris v1.1 (1989)(Nintendo)(JP-US-EU)",
            ),
            (
                "Advanced Music Player (USA) (Unl) [b]",
                "2921 - Advanced Music Player (USA) (Unl) [b]",
            ),
            (
                "Driv3r (Europe) (Beta 1) [b]",
                "x476 - Driv3r (Europe) (Beta 1) [b]",
            ),
            (
                "Zoids Saga II (Japan) (Rev 1) (Proto)",
                "z001 - Zoids Saga II (Japan) (Rev 1) (Proto)",
            ),
            (
                "[BIOS] Nintendo Game Boy Advance Boot ROM (World) (Beta)",
                "xB01 - [BIOS] Nintendo Game Boy Advance Boot ROM (World) (Beta)",
            ),
            ("Radar (USA)", "Radar (1987)(Froggo)[aka Cruise Missile]"),
            (
                "Addams Family, The (Europe) (En,Fr,De)",
                "Addams Family, The (1991)(Ocean)(EU)(M3)",
            ),
            (
                "Adventures of Lolo (Europe) (SGB Enhanced)",
                "Adventures of Lolo (1995)(HAL Laboratory)(EU)[SGB Enhanced]",
            ),
            (
                "Asterix & Obelix (Europe) (Fr,De) (SGB Enhanced)",
                "Astérix and Obélix (1995)(Infogrames)(EU)(de-fr)",
            ),
            (
                "Shanghai (Japan) (HAL Laboratory)",
                "Shanghai (1989)(HAL Laboratory)(JP)",
            ),
            (
                "Asterix (USA) (Proto 2)",
                "Astérix (1992)(Infogrames)(US)(proto)[Proto 2]",
            ),
            (
                "Operation C (World) (Contra Anniversary Collection)",
                "Operation C (2019)(Konami)[Contra Anniversary Collection]",
            ),
        ] {
            assert!(same(a, b) && same(b, a), "{a} / {b}");
        }
    }

    #[test]
    fn titles_editions_and_regions_that_differ_stay_a_disagreement() {
        for (a, b) in [
            // Another title.
            ("Radar (USA)", "Cruise Missile (1987)(Froggo)[aka Radar]"),
            ("Pokemon - Red (USA)", "Pokemon - Blue (USA)"),
            ("Sonic 2 (USA)", "Sonic (USA)"),
            // Another region.
            ("Game (USA)", "Game (1991)(Pub)(JP)"),
            (
                "Pocket Bomberman (Europe)",
                "Pocket Bomber Man (1998)(Hudson)(EU-US)",
            ),
            ("Game (Japan)", "Game (USA)"),
            // A country this list does not know is not a language.
            ("Game (USA)", "Game (1991)(Pub)(PL)"),
            ("Game (Japan)", "Game (1991)(Pub)(NO)"),
            ("Game (USA)", "Game (1991)(Pub)(PT)"),
            ("Game (USA)", "Game (1991)(Pub)(EU-FI)"),
            // A date that is not the year-and-publisher form hides nothing.
            ("Game (USA) (1994-08-12) (Beta)", "Game (USA)"),
            ("Game (USA) (1995) (Rev 1)", "Game (USA)"),
            ("Game (Proto) (1994-08-12) (Unl)", "Game (Proto)"),
            (
                "Game (USA) (Proto) (1994-08-12)",
                "Game (USA) (Proto) (1994-09-01)",
            ),
            // Symbols and numbers that tell titles apart.
            ("Game + (USA)", "Game (USA)"),
            ("Game 1-10 (USA)", "Game 110 (USA)"),
            // Another edition.
            ("Game (USA) (Rev 1)", "Game (1991)(Pub)(US)"),
            ("Game (USA) (Rev 1)", "Game (USA) (Rev 2)"),
            ("Game (USA) (Beta)", "Game (1991)(Pub)(US)"),
            ("Game (USA)", "Game (demo) (1991)(Pub)(US)"),
            ("Game (USA) (Virtual Console)", "Game (1991)(Pub)(US)"),
            ("Game (USA)", "Game v1.1 (1991)(Pub)(US)"),
            ("Game (USA)", "Game Rev A (1991)(Pub)(US)"),
            // Hacks, bad and alternate dumps, pirates, disc numbers.
            ("Game (USA)", "Game (1991)(Pub)(US)[h]"),
            ("Game (USA)", "Game (1991)(Pub)(US)[b]"),
            ("Game (USA)", "Game (1991)(Pub)(US)[a]"),
            (
                "Asteroids (USA)",
                "Asteroids (198x)(Atari - Sears)(NTSC)[p][no copyright]",
            ),
            ("Game (USA) (Disc 1)", "Game (USA) (Disc 2)"),
            // Languages and video standards that contradict.
            ("Game (Europe) (En,Fr)", "Game (1991)(Pub)(EU)(en-de)"),
            ("Game (USA)", "Game (1991)(Pub)(PAL)"),
            // One convention, another publisher or year.
            ("Game (1991)(Pub)(US)", "Game (1991)(Other)(US)"),
            ("Game (1991)(Pub)(US)", "Game (1992)(Pub)(US)"),
            ("Game (Europe)", "Game (1991)(Pub)(DE-FR)"),
            (
                "Schiffe Versenken (Europe) (En,Fr)",
                "Schiffe Versenken (1998)(Infogrames)(EU)(M4)",
            ),
            ("Game (Europe) (M3)", "Game (1991)(Pub)(EU)(M5)"),
            ("Game (Europe) (De)", "Game (1991)(Pub)(EU)(fr)"),
            // The new notations never reach past a region or a revision.
            (
                "Game (USA) (SGB Enhanced)",
                "Game (1991)(Pub)(JP)[SGB Enhanced]",
            ),
            (
                "Game (Europe) (En,Fr,De) (Rev 1)",
                "Game (1991)(Pub)(EU)(M3)",
            ),
            ("Game (USA) (Pub) (Rev 1)", "Game (1991)(Pub)(US)"),
            // A publisher, prototype or collection the other does not name.
            ("Centipede (USA) (Majesco)", "Centipede (1995)(Accolade)"),
            (
                "Asterix (USA) (Proto 1)",
                "Asterix (1992)(Infogrames)(US)(proto)[Proto 2]",
            ),
            ("Game (USA) (Beta)", "Game (1991)(Pub)(US)(proto)"),
            (
                "Operation C (World) (Contra Anniversary Collection)",
                "Operation C (1991)(Konami)",
            ),
            (
                "Castlevania (USA)",
                "Castlevania (1989)(Konami)(US)[h Some Group]",
            ),
            (
                "Bases Loaded (USA) (Test Program)",
                "Bases Loaded (1992)(Jaleco)(US)[f emulator fix]",
            ),
            // A mark that makes another letter.
            ("か (Japan)", "が (Japan)"),
            // Unparseable.
            ("Game (USA", "Game (1991)(Pub)(US)"),
            ("", "Game"),
            ("(USA)", "(Japan)"),
            ("2921 - Game (USA)", "Other (USA)"),
            ("1942 - Game", "Game 2"),
            ("z002 - Game (USA)", "Game (USA) (Rev 1)"),
            ("xB14 - Game (USA)", "Game (Europe)"),
            // Not a release number of No-Intro.
            ("zB14 - Game (USA)", "Game (USA)"),
            ("y002 - Game (USA)", "Game (USA)"),
            ("xC14 - Game (USA)", "Game (USA)"),
            ("z02 - Game (USA)", "Game (USA)"),
            ("z0021 - Game (USA)", "Game (USA)"),
            ("Z002 - Game (USA)", "Game (USA)"),
            ("z002 Game (USA)", "Game (USA)"),
            ("The z002 - Game (USA)", "Game (USA)"),
            ("Zoids - Legacy (USA)", "Legacy (USA)"),
        ] {
            assert!(!same(a, b) && !same(b, a), "{a} / {b}");
        }
    }

    #[test]
    fn the_plain_name_is_found_in_any_order_and_only_beside_numbered_ones() {
        for numbered in ["2921 - Game", "x476 - Game", "z002 - Game", "xB14 - Game"] {
            assert_eq!(plain_name(&["Game", numbered]), Some(0));
            assert_eq!(plain_name(&[numbered, "Game"]), Some(1));
            assert_eq!(plain_name(&[numbered, "Game", "Other"]), None);
            assert_eq!(plain_name(&[numbered, "Game (Rev 1)"]), None);
        }
        assert_eq!(plain_name(&["z002 - Game", "2921 - Game"]), None);
        assert_eq!(plain_name(&["Game"]), Some(0));
        assert_eq!(plain_name(&[]), None);
        // The number does not hide that two conventions name one release.
        assert!(same("2921 - Racer (USA)", "Racer (1991)(Pub)(US)"));
        assert!(!same("2921 - Racer (USA)", "Racer (1991)(Pub)(JP)"));
        assert!(!same("2921 - Racer", "z002 - Racer"));
    }

    #[test]
    fn hostile_names_never_panic() {
        for name in [
            "",
            "(",
            "[",
            ")",
            "é(",
            "ﬁ[é](é)",
            "( )(1991)",
            "v",
            " v1",
            "x0000 - ",
        ] {
            same(name, "Game (USA)");
            same("Game (USA)", name);
        }
    }

    #[test]
    fn a_date_written_first_hides_no_marker() {
        for (a, b) in [
            ("Game (1994-08-12) (Beta)", "Game (USA)"),
            ("Game (Demo) (1995) (Rev 1)", "Game (Demo)"),
            ("Game (1994) (Japan)", "Game (USA)"),
            ("Game (1994) (v1.1)", "Game (USA)"),
        ] {
            assert!(!same(a, b), "{a} | {b}");
        }
    }
    /// A CHD verified by all its tracks proposes the game's name, not the
    /// first track's file name; a file matched on its own keeps its track.
    #[test]
    fn a_verified_chd_takes_the_game_name_and_a_single_track_keeps_its_number() {
        let game = "Space Game (Europe) (Disc 2) (En,Fr,De) (Rev 1)";
        let first_track = format!("{game} (Track 01).bin");
        // The old rule kept the track in the name.
        assert_eq!(
            file_stem_for(game, Some(&first_track)),
            format!("{game} (Track 01)")
        );
        // A whole-image CHD match no longer does; disc, region, languages and
        // revision are all in the game's name and stay.
        assert_eq!(
            proposed_stem(game, Some(&first_track), false, Some("track-sha1")),
            game
        );
        // A genuine individually matched track file keeps its track number.
        let second_track = format!("{game} (Track 02).bin");
        assert_eq!(
            proposed_stem(game, Some(&second_track), false, Some("SHA-1")),
            format!("{game} (Track 02)")
        );
        // A single-file entry is unchanged either way.
        let single = format!("{game}.iso");
        assert_eq!(
            proposed_stem(game, Some(&single), false, Some("track-sha1")),
            game
        );
        assert_eq!(
            proposed_stem(game, Some(&single), false, Some("SHA-1")),
            game
        );
        // An archive member or a loose disc still takes the game's name.
        assert_eq!(
            proposed_stem(game, Some(&first_track), true, Some("SHA-1")),
            game
        );
    }
}

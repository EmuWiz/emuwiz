//! Edition facts read from one release name.
//!
//! Builds on the strict vocabulary the Playing Library already trusts
//! ([`crate::playing_library::evidence`]) and adds what One per Game needs:
//! disc tokens in every form the library holds, translations, hacks, pirates,
//! pre-releases, re-releases and TOSEC / GoodTools dump flags.
//!
//! Only complete delimited tokens are evidence, and an absent fact stays
//! absent: a name that states no language has no language here, whatever its
//! region. A name read from a local file is a hint; only a name published by
//! a catalogue for a verified file is catalogue evidence. The caller knows
//! which one it passed in.

use crate::playing_library::RevisionNumber;
use crate::playing_library::evidence::{
    parse_revision_token, recognized_language, recognized_region,
};

/// What kind of release an edition is. The order is the default preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum EditionClass {
    /// Nothing in the name says otherwise.
    #[default]
    Official,
    /// Unlicensed, aftermarket or homebrew.
    Unlicensed,
    /// Beta, prototype, demo, sample, kiosk.
    PreRelease,
    /// A fan translation.
    Translation,
    /// A hack, crack, trainer or other modification.
    Hack,
    Pirate,
    /// Manuals, scans or music that come with a game.
    Extras,
}

impl EditionClass {
    pub fn label(self) -> &'static str {
        match self {
            Self::Official => "Original release",
            Self::Unlicensed => "Unlicensed release",
            Self::PreRelease => "Pre-release (beta, prototype or demo)",
            Self::Translation => "Fan translation",
            Self::Hack => "Hack or modified copy",
            Self::Pirate => "Pirate release",
            Self::Extras => "Extras, not the game itself",
        }
    }
}

/// A `(Disc N …)` / `(Disk N …)` token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscToken {
    pub number: u32,
    /// Only when the name states it (`of M`).
    pub total: Option<u32>,
    pub side: Option<char>,
    /// Anything else the token says. Kept for display, never part of the key.
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EditionTokens {
    /// The title before the first token.
    pub title: String,
    /// The whole name without its disc token (and without the bytes that only
    /// say which disc it is): the same for every disc of one edition.
    pub edition_key: String,
    pub regions: Vec<String>,
    /// Languages the name states. Empty means not stated.
    pub languages: Vec<String>,
    pub revision: Option<RevisionNumber>,
    pub contradictory_revision: bool,
    pub class: EditionClass,
    /// The language a translation tag names, lower case.
    pub translation_language: Option<String>,
    pub rerelease: bool,
    pub alternate: bool,
    pub bad_dump: bool,
    pub good_dump: bool,
    pub disc: Option<DiscToken>,
}

/// Regions whose releases are ranked with stated English when the name states
/// no language at all. A ranking rule only: the language stays "not stated".
const USUALLY_ENGLISH: &[&str] = &[
    "Europe",
    "World",
    "USA",
    "North America",
    "United Kingdom",
    "Australia",
    "Canada",
    "New Zealand",
];

impl EditionTokens {
    pub fn states_language(&self, code: &str) -> bool {
        self.languages.iter().any(|language| {
            language
                .split('-')
                .next()
                .is_some_and(|base| base.eq_ignore_ascii_case(code))
        })
    }

    /// No language is stated and the region usually means English.
    pub fn usually_english(&self) -> bool {
        self.languages.is_empty()
            && self
                .regions
                .iter()
                .any(|region| USUALLY_ENGLISH.contains(&region.as_str()))
    }
}

/// Top-level `(…)` and `[…]` groups as (start, end, inner text, bracketed).
pub(crate) fn groups(name: &str) -> Vec<(usize, usize, &str, bool)> {
    let mut found = Vec::new();
    let mut open: Option<(usize, u8, u8, usize)> = None;
    for (at, byte) in name.bytes().enumerate() {
        match open {
            None => match byte {
                b'(' => open = Some((at, b'(', b')', 1)),
                b'[' => open = Some((at, b'[', b']', 1)),
                _ => {}
            },
            Some((start, opening, closing, depth)) => {
                if byte == opening {
                    open = Some((start, opening, closing, depth + 1));
                } else if byte == closing {
                    if depth == 1 {
                        found.push((start, at + 1, &name[start + 1..at], opening == b'['));
                        open = None;
                    } else {
                        open = Some((start, opening, closing, depth - 1));
                    }
                }
            }
        }
    }
    found
}

struct ParsedDisc {
    token: DiscToken,
    region: Option<&'static str>,
    /// "English Translated by X": a derived edition with its translator.
    translated_by: Option<String>,
}

fn parse_disc(inner: &str) -> Option<ParsedDisc> {
    let lower = inner.to_ascii_lowercase();
    let rest = ["disc ", "disk ", "cd "]
        .iter()
        .find_map(|prefix| lower.starts_with(prefix).then(|| &inner[prefix.len()..]))?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 3 {
        return None;
    }
    let number: u32 = rest[..digits].parse().ok()?;
    let mut rest = &rest[digits..];
    if !rest.is_empty() && !rest.starts_with([' ', ',', '-']) {
        return None; // "Disk 1a" is not a disc number this grammar knows.
    }
    let mut total = None;
    if let Some(after) = rest.to_ascii_lowercase().strip_prefix(" of ") {
        let count = after.bytes().take_while(u8::is_ascii_digit).count();
        if count == 0 || count > 3 {
            return None;
        }
        total = Some(after[..count].parse().ok()?);
        rest = &rest[" of ".len() + count..];
    }
    if number == 0 || total.is_some_and(|total: u32| total < number) {
        return None;
    }
    let mut side = None;
    let trimmed = rest.trim_start();
    if trimmed.len() >= 6
        && trimmed.is_char_boundary(5)
        && trimmed[..5].eq_ignore_ascii_case("side ")
        && trimmed.as_bytes()[5].is_ascii_alphabetic()
        && trimmed
            .as_bytes()
            .get(6)
            .is_none_or(|next| !next.is_ascii_alphanumeric())
    {
        side = Some(trimmed.as_bytes()[5].to_ascii_uppercase() as char);
        rest = &trimmed[6..];
    }
    let label = rest
        .trim()
        .trim_start_matches([',', '-'])
        .trim()
        .to_string();
    let region = match label.as_str() {
        "EU" => Some("Europe"),
        "US" => Some("USA"),
        "UK" => Some("United Kingdom"),
        "JP" => Some("Japan"),
        _ => None,
    };
    let translated_by = label
        .strip_prefix("English Translated by ")
        .map(|who| who.trim().to_string())
        .filter(|who| !who.is_empty());
    Some(ParsedDisc {
        token: DiscToken {
            number,
            total,
            side,
            label: (!label.is_empty()).then_some(label),
        },
        region,
        translated_by,
    })
}

/// `flag`, optionally numbered (`a2`), optionally followed by words (`h Foo`).
fn is_flag(inner: &str, flag: &str) -> bool {
    let Some(rest) = inner.strip_prefix(flag) else {
        return false;
    };
    let rest = rest.trim_start_matches(|ch: char| ch.is_ascii_digit());
    rest.is_empty() || rest.starts_with(' ')
}

/// A dump flag that is still the same release: `[!]`, `[a]`, `[b2]`, `[o1]`.
pub(crate) fn is_dump_flag(inner: &str) -> bool {
    inner == "!"
        || ["a", "b", "f", "o", "u", "v"]
            .iter()
            .any(|flag| is_flag(inner, flag))
}

fn read_bracket(inner: &str, tokens: &mut EditionTokens) {
    let translation = inner
        .strip_prefix("tr ")
        .or_else(|| inner.strip_prefix("T+"))
        .or_else(|| inner.strip_prefix("T-"));
    if let Some(rest) = translation {
        let code: String = rest
            .chars()
            .take_while(char::is_ascii_alphabetic)
            .collect::<String>()
            .to_ascii_lowercase();
        if (2..=4).contains(&code.len()) {
            tokens.class = tokens.class.max(EditionClass::Translation);
            let code = match code.as_str() {
                "eng" => "en".to_string(),
                _ => code,
            };
            tokens.translation_language = Some(code);
            return;
        }
    }
    if inner.eq_ignore_ascii_case("extras") {
        tokens.class = EditionClass::Extras;
    } else if inner
        .strip_prefix("Set ")
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
    {
        tokens.alternate = true;
    } else if inner == "!" {
        tokens.good_dump = true;
    } else if ["cr", "h", "t", "m"]
        .iter()
        .any(|flag| is_flag(inner, flag))
        || inner.eq_ignore_ascii_case("hack")
    {
        tokens.class = tokens.class.max(EditionClass::Hack);
    } else if is_flag(inner, "p") {
        tokens.class = tokens.class.max(EditionClass::Pirate);
    } else if ["b", "u", "v"].iter().any(|flag| is_flag(inner, flag)) {
        tokens.bad_dump = true;
    } else if ["a", "f", "o"].iter().any(|flag| is_flag(inner, flag)) {
        tokens.alternate = true;
    }
}

fn tosec_country(code: &str) -> Option<&'static str> {
    Some(match code {
        "EU" => "Europe",
        "GB" | "UK" => "United Kingdom",
        "US" => "USA",
        "JP" => "Japan",
        "AU" => "Australia",
        "NZ" => "New Zealand",
        "CA" => "Canada",
        "DE" => "Germany",
        "FR" => "France",
        "ES" => "Spain",
        "IT" => "Italy",
        "NL" => "Netherlands",
        "SE" => "Sweden",
        "PL" => "Poland",
        "RU" => "Russia",
        "BR" => "Brazil",
        "PT" => "Portugal",
        "CZ" => "Czech",
        "SK" => "Slovakia",
        "HU" => "Hungary",
        "KR" => "Korea",
        "CN" => "China",
        "TW" => "Taiwan",
        _ => return None,
    })
}

/// Short region codes: `(NA)`, and the GoodTools letters and their pairs.
fn short_regions(token: &str) -> Option<&'static [&'static str]> {
    Some(match token {
        "NA" => &["North America"],
        "U" => &["USA"],
        "E" => &["Europe"],
        "J" => &["Japan"],
        "W" => &["World"],
        "UE" => &["USA", "Europe"],
        "JU" => &["Japan", "USA"],
        "JE" => &["Japan", "Europe"],
        "JUE" => &["Japan", "USA", "Europe"],
        _ => return None,
    })
}

pub(super) fn note(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|seen| seen.eq_ignore_ascii_case(value)) {
        list.push(value.to_string());
    }
}

/// `(v1.2)` in the same value the Playing Library uses for `(Rev 1.2)`, and
/// `(Rev A)` as its place in the alphabet.
pub(super) fn revision(token: &str) -> Option<RevisionNumber> {
    if let Some(parsed) = parse_revision_token(token) {
        return Some(parsed);
    }
    if let Some(letter) = token.strip_prefix("Rev ")
        && letter.len() == 1
        && letter.as_bytes()[0].is_ascii_uppercase()
    {
        return Some(RevisionNumber {
            major: u16::from(letter.as_bytes()[0] - b'A') + 1,
            ..RevisionNumber::default()
        });
    }
    let version = token.strip_prefix('v')?;
    parse_revision_token(&format!("Rev {version}"))
}

fn read_word(token: &str, tokens: &mut EditionTokens) {
    let lower = token.to_ascii_lowercase();
    let first = lower
        .split([' ', '-'])
        .next()
        .unwrap_or_default()
        .to_string();
    if matches!(
        first.as_str(),
        "beta" | "proto" | "prototype" | "demo" | "sample" | "alpha" | "kiosk" | "preview"
    ) || lower.starts_with("possible proto")
        || lower.starts_with("pre-release")
    {
        tokens.class = tokens.class.max(EditionClass::PreRelease);
    } else if matches!(lower.as_str(), "unl" | "aftermarket" | "homebrew") {
        tokens.class = tokens.class.max(EditionClass::Unlicensed);
    } else if lower == "pirate" {
        tokens.class = tokens.class.max(EditionClass::Pirate);
    } else if lower == "hack" {
        tokens.class = tokens.class.max(EditionClass::Hack);
    } else if lower == "english translated" {
        tokens.class = tokens.class.max(EditionClass::Translation);
        tokens.translation_language = Some("en".into());
    } else if lower == "alt" || lower.starts_with("alt ") {
        tokens.alternate = true;
    } else if lower.contains("virtual console")
        || lower.contains("switch online")
        || lower.contains("classic mini")
        || lower.ends_with("collection")
        || lower == "rerelease"
        || lower == "re-release"
        || lower == "reprint"
    {
        tokens.rerelease = true;
    }
}

/// Reads one release name (no file extension).
pub fn edition_tokens(name: &str) -> EditionTokens {
    let found = groups(name);
    let mut tokens = EditionTokens::default();
    let title_end = found.first().map_or(name.len(), |group| group.0);
    tokens.title = name[..title_end].trim().to_string();
    let mut key = String::with_capacity(name.len());
    let mut copied = 0;
    let mut key_suffix = String::new();
    for (start, end, inner, bracketed) in found {
        if bracketed {
            read_bracket(inner, &mut tokens);
            continue;
        }
        if tokens.disc.is_none()
            && let Some(disc) = parse_disc(inner)
        {
            key.push_str(name[copied..start].trim_end());
            copied = end;
            if let Some(region) = disc.region {
                note(&mut tokens.regions, region);
                key_suffix.push_str(&format!(" ({region})"));
            }
            if let Some(who) = &disc.translated_by {
                tokens.class = tokens.class.max(EditionClass::Translation);
                tokens.translation_language = Some("en".into());
                key_suffix.push_str(&format!(" (English translation: {who})"));
            }
            tokens.disc = Some(disc.token);
            continue;
        }
        for token in inner.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            if matches!(token, "UK" | "United Kingdom") {
                note(&mut tokens.regions, "United Kingdom");
            } else if let Some(regions) = short_regions(token) {
                for region in regions {
                    note(&mut tokens.regions, region);
                }
            } else if let Some(region) = recognized_region(token) {
                note(&mut tokens.regions, region);
            } else if let Some(parsed) = revision(token) {
                match tokens.revision {
                    Some(previous) if previous != parsed => tokens.contradictory_revision = true,
                    None => tokens.revision = Some(parsed),
                    _ => {}
                }
            } else if !token.is_empty()
                && token
                    .split('-')
                    .all(|code| code.len() == 2 && code.bytes().all(|b| b.is_ascii_uppercase()))
            {
                // TOSEC writes countries in capitals and languages in lower
                // case: `(DE)` is Germany, `(de)` is German.
                for code in token.split('-') {
                    if let Some(region) = tosec_country(code) {
                        note(&mut tokens.regions, region);
                    }
                }
            } else if token.len() > 2
                && token
                    .split('-')
                    .all(|code| code.len() == 2 && code.bytes().all(|b| b.is_ascii_lowercase()))
            {
                for code in token.split('-') {
                    if let Some(language) = recognized_language(code) {
                        note(&mut tokens.languages, &language);
                    }
                }
            } else if let Some(language) = recognized_language(token) {
                note(&mut tokens.languages, &language);
            } else {
                read_word(token, &mut tokens);
            }
        }
    }
    key.push_str(&name[copied..]);
    tokens.edition_key = format!("{}{key_suffix}", key.trim());
    tokens
}

/// The game a TOSEC-style name (`Title (date)(publisher)…`) says it is: its
/// title, publisher, and every other fact that is not a disc, a country, a
/// language or a dump flag. A date with a month is an issue, not a year, so
/// it stays part of the key and dated issues are never put together.
pub(crate) fn tosec_key(name: &str) -> Option<String> {
    let found = groups(name);
    let mut plain = found.iter().filter(|group| !group.3).map(|group| group.2);
    let (date, publisher) = (plain.next()?, plain.next()?);
    let year = date.get(..4)?;
    let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit() || b == b'x');
    if !digits(year) || !(year.starts_with("19") || year.starts_with("20")) {
        return None;
    }
    if date.len() > 4 && !(date.as_bytes()[4] == b'-' && digits(&date[5..].replace('-', ""))) {
        return None;
    }
    if publisher.trim().is_empty() || publisher == "-" {
        return None;
    }
    let mut key = format!(
        "{}\u{0}{}",
        name[..found[0].0].trim().to_lowercase(),
        publisher.to_lowercase()
    );
    if date.len() > 4 {
        key.push('\u{0}');
        key.push_str(date);
    }
    for rest in plain {
        let language_or_country = rest
            .split('-')
            .all(|code| code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic()));
        if !language_or_country && parse_disc(rest).is_none() {
            key.push('\u{0}');
            key.push_str(&rest.to_lowercase());
        }
    }
    Some(key)
}

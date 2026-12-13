//! What an unverified file's own name suggests. Hints only: nothing here is
//! identity, and nothing here compares contents.

use std::path::Path;

use super::tokens::{self, EditionTokens, edition_tokens};
use super::{GameInput, fold};

/// What one file name suggests.
pub(super) struct NameHint {
    pub tokens: EditionTokens,
    /// The whole name: files that share it are copies by name.
    pub copy: String,
    /// The game, when the name says enough.
    pub game: Option<String>,
}

impl NameHint {
    pub fn is_whdload(&self) -> bool {
        self.game
            .as_deref()
            .is_some_and(|game| game.starts_with("w\u{0}"))
    }
}

pub(super) fn name_hint(game: &GameInput, platform: &str) -> NameHint {
    let stem = without_copy_number(&game.file_stem);
    let mut tokens = edition_tokens(stem);
    let game_key = if is_one_of(platform, &["Amiga", "AmigaCD32"]) && !stem.contains('(') {
        whdload(stem).map(|found| {
            tokens.title = found.title.to_string();
            tokens.revision = tokens::revision(&found.version);
            format!("w\u{0}{}\u{0}{}", fold(found.title), found.rest)
        })
    } else if is_one_of(platform, &["Sharp X68000", "NEC PC-8801"]) {
        in_game_folder(&game.path, stem)
    } else {
        None
    };
    NameHint {
        game: game_key.or_else(|| title_key(stem, &tokens)),
        copy: fold(stem),
        tokens,
    }
}

/// The game a release name says it is: a TOSEC-style name, or a title with a
/// stated region.
pub(super) fn title_key(stem: &str, tokens: &EditionTokens) -> Option<String> {
    if tokens.title.is_empty() {
        return None;
    }
    if let Some(key) = tokens::tosec_key(stem) {
        return Some(format!("t\u{0}{key}"));
    }
    (!tokens.regions.is_empty()).then(|| format!("c\u{0}{}", fold(&tokens.title)))
}

fn is_one_of(platform: &str, names: &[&str]) -> bool {
    names.iter().any(|name| name.eq_ignore_ascii_case(platform))
}

/// `Name (copy 1)`: a file manager's word for another copy of `Name`.
pub(crate) fn without_copy_number(stem: &str) -> &str {
    let Some((name, rest)) = stem.rsplit_once(" (copy ") else {
        return stem;
    };
    match rest.strip_suffix(')') {
        Some(number) if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => stem,
    }
}

pub(crate) struct WhdLoad<'a> {
    pub title: &'a str,
    /// `v1.2`
    pub version: String,
    /// Words that are not known to be only a variant of the same game.
    pub rest: String,
}

/// `Title_v1.2_AGA_0146`: the WHDLoad archive convention. Known words for the
/// machine, memory, language and install number do not make another game.
pub(crate) fn whdload(stem: &str) -> Option<WhdLoad<'_>> {
    const VARIANTS: &[&str] = &[
        "AGA", "ECS", "OCS", "CD32", "CDTV", "NTSC", "PAL", "Fast", "Chip", "LowMem", "Files",
        "Image", "NoIntro", "NoMusic", "NoVoice", "En", "De", "Fr", "It", "Es", "Pl", "Dk", "Nl",
        "Se", "Fi", "Cz", "Gr", "Hu", "Us",
    ];
    let mut at = 0;
    let (title, after) = loop {
        let found = at + stem[at..].find("_v")?;
        let after = &stem[found + 2..];
        if found > 0 && after.starts_with(|ch: char| ch.is_ascii_digit()) {
            break (&stem[..found], after);
        }
        at = found + 2;
    };
    let mut words = after.split('_');
    let version = words.next()?;
    if !version
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.')
    {
        return None;
    }
    let rest: Vec<String> = words
        .filter(|word| {
            let number = |text: &str| {
                !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit() || b == b'&')
            };
            let memory = ["MB", "KB"].iter().any(|unit| {
                word.strip_suffix(unit)
                    .is_some_and(|n| number(&n.replace('.', "")))
            });
            !(number(word) || memory || VARIANTS.contains(word))
        })
        .map(str::to_lowercase)
        .collect();
    Some(WhdLoad {
        title,
        version: format!("v{version}"),
        rest: rest.join("_"),
    })
}

/// `Title (Publisher)/Title [FD] [Set 1].zip`: the folder is the game. The
/// name must say the same title, and every other word of it (a volume, a
/// course, a subtitle) keeps it apart.
fn in_game_folder(path: &Path, stem: &str) -> Option<String> {
    let folder = path.parent()?.file_name()?.to_str()?;
    let (title, publisher) = folder.strip_suffix(')')?.rsplit_once(" (")?;
    if title.is_empty() || publisher.is_empty() {
        return None;
    }
    let mut rest = String::new();
    let mut copied = 0;
    for (start, end, inner, bracketed) in tokens::groups(stem) {
        let drop = if bracketed {
            is_medium(inner) || is_set(inner) || tokens::is_dump_flag(inner)
        } else {
            inner.eq_ignore_ascii_case("demo") || tokens::revision(inner).is_some()
        };
        if drop {
            rest.push_str(&stem[copied..start]);
            copied = end;
        }
    }
    rest.push_str(&stem[copied..]);
    Some(format!("f\u{0}{}\u{0}{}", fold(folder), fold(&rest)))
}

fn is_medium(inner: &str) -> bool {
    ["FD", "HD", "HDD", "MO", "CD", "CT", "extras"]
        .iter()
        .any(|medium| medium.eq_ignore_ascii_case(inner))
}

fn is_set(inner: &str) -> bool {
    inner
        .strip_prefix("Set ")
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

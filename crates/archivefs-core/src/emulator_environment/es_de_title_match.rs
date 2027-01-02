//! Pictures from an ES-DE collection for games whose file name differs from
//! the one ES-DE scraped, such as WHDLoad's `BubbleDizzy_v1.1_1644.hdf`
//! beside ES-DE's `Bubble Dizzy (v1.1).hdf`.
//!
//! An exact path match ([`EsDeProviderIndex::lookup_path`]) always comes
//! first; this is only for a game without one. Within one system, titles are
//! compared without case, spaces and release tags. Several different
//! pictures are settled only by the same edition tags, otherwise the answer
//! is [`TitleMatch::Ambiguous`] and nothing is chosen. A match lends a
//! picture; it never says which game a file is. Nothing is written.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use super::es_de_metadata::{EsDeProviderIndex, EsDeResolvedEntry};

/// More different files than this for one title are not compared.
const MAX_CANDIDATES: usize = 24;
const MAX_PICTURE_BYTES: u64 = 16 * 1024 * 1024;
/// Shorter titles say too little to compare.
const MIN_TITLE: usize = 3;

/// A file name's title and edition, for comparison only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleParts {
    /// Lower-case letters and digits of the title. Numbers stay: a sequel is
    /// another game.
    pub title: String,
    /// Edition tags such as `aga`, `de` or `usa`; versions are left out.
    pub edition: BTreeSet<String>,
    pub year: Option<String>,
}

/// Splits a file stem or a gamelist name into title and edition.
pub fn title_parts(name: &str) -> TitleParts {
    let mut plain = String::with_capacity(name.len());
    let mut tags: Vec<String> = Vec::new();
    let mut tag: Option<String> = None;
    for letter in name.chars() {
        match (letter, &mut tag) {
            ('(' | '[', None) => tag = Some(String::new()),
            (')' | ']', Some(_)) => tags.extend(tag.take()),
            (_, Some(text)) => text.push(letter),
            (_, None) => plain.push(letter),
        }
    }
    // An unclosed bracket is part of the name, not a tag.
    if let Some(rest) = tag {
        plain.push_str(&rest);
    }
    let mut title = plain.trim();
    // WHDLoad: `Name_v1.1_AGA_1644`.
    if let Some((stem, rest)) = title.split_once("_v")
        && !stem.is_empty()
        && !stem.contains(' ')
        && rest.starts_with(|letter: char| letter.is_ascii_digit())
    {
        title = stem;
        tags.extend(rest.split('_').skip(1).map(str::to_owned));
    }
    // "Title, The" and "The Title" are one title.
    let moved = ["The", "An", "A"].iter().find_map(|article| {
        let (front, back) = title.split_once(&format!(", {article}"))?;
        (back.is_empty() || back.starts_with(' ')).then(|| format!("{article} {front}{back}"))
    });
    let title = moved
        .as_deref()
        .unwrap_or(title)
        .replace('&', " and ")
        .chars()
        .filter(|letter| letter.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    let mut edition = BTreeSet::new();
    let mut year = None;
    for tag in tags.iter().flat_map(|tag| tag.split(',')) {
        let tag = tag.trim().to_lowercase();
        let digits = tag.chars().filter(char::is_ascii_digit).count();
        if tag.len() == 4 && digits == 4 && (tag.starts_with("19") || tag.starts_with("20")) {
            year = Some(tag);
        } else if !tag.is_empty() && !is_version(&tag) {
            edition.insert(tag);
        }
    }
    TitleParts {
        title,
        edition,
        year,
    }
}

/// `v1.1`, `1.0`, `0212`: which release of the same edition.
fn is_version(tag: &str) -> bool {
    let number = tag.strip_prefix('v').unwrap_or(tag);
    number.starts_with(|letter: char| letter.is_ascii_digit())
        && number
            .chars()
            .all(|letter| letter.is_ascii_digit() || letter == '.')
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitleMatch {
    /// No entry of this system has the title.
    None,
    /// Different pictures fit and nothing settles which.
    Ambiguous,
    One(Box<EsDeResolvedEntry>),
}

struct Candidate {
    parts: TitleParts,
    entry: EsDeResolvedEntry,
}

/// The entries of one system that have a readable cover, by title.
#[derive(Default)]
pub struct TitleIndex {
    candidates: Vec<Candidate>,
    /// By the scraped file's own name.
    by_file: BTreeMap<String, Vec<usize>>,
    /// By the name in the gamelist, used only where no file name fits.
    by_name: BTreeMap<String, Vec<usize>>,
}

impl TitleIndex {
    pub fn new(platform: &str, indexes: &[&EsDeProviderIndex]) -> Self {
        let mut titles = Self::default();
        for index in indexes {
            for listed in &index.entries {
                if listed.canonical_platform.as_deref() != Some(platform) {
                    continue;
                }
                let path = listed.canonical_path.as_deref().unwrap_or(&listed.path);
                // The exact lookup already refuses conflicting entries.
                let Some(entry) = index.lookup_path(platform, path) else {
                    continue;
                };
                if !entry
                    .media
                    .cover
                    .is_some_and(|media| media.exists && media.readable)
                {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                let parts = title_parts(stem);
                let position = titles.candidates.len();
                let name = listed.name.as_deref().map(|name| title_parts(name).title);
                titles
                    .by_file
                    .entry(parts.title.clone())
                    .or_default()
                    .push(position);
                if let Some(name) = name.filter(|name| *name != parts.title) {
                    titles.by_name.entry(name).or_default().push(position);
                }
                titles.candidates.push(Candidate { parts, entry });
            }
        }
        titles
    }

    /// The entry whose picture fits the game stored as `source`.
    pub fn lookup(&self, source: &Path) -> TitleMatch {
        let Some(stem) = source.file_stem().and_then(|stem| stem.to_str()) else {
            return TitleMatch::None;
        };
        self.lookup_title(stem)
    }

    /// The entry whose picture fits `title`, a game's known title rather than
    /// its file's name, by the same rules.
    pub fn lookup_title(&self, title: &str) -> TitleMatch {
        let wanted = title_parts(title);
        if wanted.title.chars().count() < MIN_TITLE {
            return TitleMatch::None;
        }
        let Some(found) = self
            .by_file
            .get(&wanted.title)
            .or_else(|| self.by_name.get(&wanted.title))
        else {
            return TitleMatch::None;
        };
        // Two different years are two different games with one name.
        let fitting: Vec<&Candidate> = found
            .iter()
            .map(|position| &self.candidates[*position])
            .filter(|candidate| match (&candidate.parts.year, &wanted.year) {
                (Some(theirs), Some(ours)) => theirs == ours,
                _ => true,
            })
            .collect();
        if fitting.is_empty() {
            return TitleMatch::None;
        }
        if let Some(entry) = one_picture(&fitting) {
            return TitleMatch::One(Box::new(entry.clone()));
        }
        let same_edition: Vec<&Candidate> = fitting
            .into_iter()
            .filter(|candidate| candidate.parts.edition == wanted.edition)
            .collect();
        match one_picture(&same_edition) {
            Some(entry) => TitleMatch::One(Box::new(entry.clone())),
            None => TitleMatch::Ambiguous,
        }
    }
}

/// The first entry, when every candidate has the very same picture.
fn one_picture<'a>(candidates: &[&'a Candidate]) -> Option<&'a EsDeResolvedEntry> {
    let (first, others) = candidates.split_first()?;
    let cover = |candidate: &'a Candidate| candidate.entry.entry.media.cover.as_deref();
    let picture = cover(first)?;
    if others.iter().all(|other| cover(other) == Some(picture)) {
        return Some(&first.entry);
    }
    if candidates.len() > MAX_CANDIDATES {
        return None;
    }
    let bytes = read_picture(picture)?;
    others
        .iter()
        .all(|other| {
            cover(other).is_some_and(|path| {
                path == picture
                    || fs::metadata(path).is_ok_and(|facts| facts.len() == bytes.len() as u64)
                        && read_picture(path).as_ref() == Some(&bytes)
            })
        })
        .then_some(&first.entry)
}

fn read_picture(path: &Path) -> Option<Vec<u8>> {
    let facts = fs::symlink_metadata(path).ok()?;
    (facts.is_file() && facts.len() <= MAX_PICTURE_BYTES)
        .then(|| fs::read(path).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::super::es_de_metadata::parse_and_index_gamelist_with_roots;
    use super::*;

    /// An Amiga collection of `(file stem, gamelist name, picture bytes)`.
    fn lookup(games: &[(&str, &str, &str)], file: &str) -> Option<String> {
        let directory = tempfile::tempdir().unwrap();
        let covers = directory.path().join("amiga/covers");
        fs::create_dir_all(&covers).unwrap();
        let mut xml = String::from("<gameList>");
        for (stem, name, picture) in games {
            fs::write(covers.join(format!("{stem}.png")), picture).unwrap();
            xml.push_str(&format!(
                "<game><path>./{stem}.hdf</path><name>{name}</name></game>"
            ));
        }
        xml.push_str("</gameList>");
        let index = parse_and_index_gamelist_with_roots(
            Path::new("/es/gamelists/amiga/gamelist.xml"),
            xml.as_bytes(),
            "amiga",
            1,
            directory.path(),
            Some(Path::new("/roms")),
        );
        let source = Path::new("/roms/amiga").join(file);
        match TitleIndex::new("Amiga", &[&index]).lookup(&source) {
            TitleMatch::None => None,
            TitleMatch::Ambiguous => Some("ambiguous".into()),
            TitleMatch::One(entry) => {
                let cover = entry.entry.media.cover.unwrap();
                Some(cover.file_stem().unwrap().to_str().unwrap().into())
            }
        }
    }

    #[test]
    fn a_whdload_name_finds_the_same_title_under_another_file_name() {
        let games = [("Cloud Racers (v1.1)", "Cloud Racers", "a")];
        for file in [
            "CloudRacers_v1.1_1644.hdf",
            "CloudRacers_v2.0_AGA.lha",
            "cloud racers.adf",
        ] {
            assert_eq!(
                lookup(&games, file).as_deref(),
                Some("Cloud Racers (v1.1)"),
                "{file}"
            );
        }
    }

    #[test]
    fn a_sequel_or_another_year_is_another_game() {
        let games = [
            ("Cloud Racers 2 (v1.0)", "Cloud Racers 2", "a"),
            ("Moon Courier (1994)", "Moon Courier", "b"),
        ];
        assert_eq!(lookup(&games, "CloudRacers_v1.0.hdf"), None);
        assert_eq!(lookup(&games, "Moon Courier (1987).adf"), None);
        assert!(lookup(&games, "Moon Courier.adf").is_some());
    }

    #[test]
    fn the_file_name_outranks_a_gamelist_name_scraped_for_another_game() {
        let games = [
            ("Cloud Racers 2 (v1.0)", "Cloud Racers", "two"),
            ("Cloud Racers (v1.0)", "Cloud Racers", "one"),
        ];
        assert_eq!(
            lookup(&games, "CloudRacers_v1.0_99.hdf").as_deref(),
            Some("Cloud Racers (v1.0)")
        );
    }

    #[test]
    fn different_pictures_are_settled_by_the_edition_or_not_at_all() {
        let games = [
            ("Moss Kingdom (v2.0)", "Moss Kingdom", "en"),
            ("Moss Kingdom (v2.0) (De)", "Moss Kingdom", "de"),
        ];
        assert_eq!(
            lookup(&games, "MossKingdom_v2.0_De_12.hdf").as_deref(),
            Some("Moss Kingdom (v2.0) (De)")
        );
        assert_eq!(
            lookup(&games, "MossKingdom_v2.1.hdf").as_deref(),
            Some("Moss Kingdom (v2.0)")
        );
        assert_eq!(
            lookup(&games, "MossKingdom_v2.0_Fr.hdf").as_deref(),
            Some("ambiguous")
        );
        // The same picture twice leaves nothing to choose.
        let same = [
            ("Moss Kingdom (v1.0)", "Moss Kingdom", "x"),
            ("Moss Kingdom (v2.0) (De)", "Moss Kingdom", "x"),
        ];
        assert!(lookup(&same, "MossKingdom_v2.0_Fr.hdf").is_some_and(|name| name != "ambiguous"));
    }

    #[test]
    fn titles_compare_without_spaces_articles_and_case_but_keep_numbers() {
        let title = |name: &str| title_parts(name).title;
        assert_eq!(title("Robot Garden, The (USA)"), title("TheRobotGarden_v1"));
        assert_eq!(title("Star & Moon"), title("Star and Moon"));
        assert_ne!(title("Robot Garden"), title("Robot Garden II"));
        assert_ne!(title("Robot Garden"), title("Robot Garden 2"));
    }
}

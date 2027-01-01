//! Which discoveries belong to one library game, and how sure that is.
//!
//! Asked in this order, from what EmuWiz has already saved about the game
//! (nothing here opens or hashes a file):
//!
//! 1. the checksum of the game itself (also when it sits inside an archive);
//! 2. the name of the catalogue entry it is verified against;
//! 3. the serial read from its disc;
//! 4. its file name.
//!
//! Only 1 makes a *verified* match. Everything else is a *possible* match that
//! says what is missing ([`MatchGap`]); it never changes an entry's tier and is
//! never identity evidence. Names are read with the parsers One per Game and
//! the metadata engine already use. Two names are the same game only when the
//! title agrees and neither carries a word the other lacks, so a demo, video,
//! prototype, hack or translation never stands in for the retail game.

use std::collections::{BTreeMap, HashMap};

use super::{Fit, KnownDiscoveries, KnownDiscovery, normalise, without_game_extension};
use crate::editions::names::{whdload, without_copy_number};
use crate::editions::tokens::{EditionClass, edition_tokens, groups, is_dump_flag, tosec_key};
use crate::metadata_engine::evidence::title_key;
use crate::playing_library::{RevisionNumber, format_revision};

/// What EmuWiz has already saved about one library game.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownGame {
    pub platform: String,
    /// The system it was made for, where it is a package of another
    /// PlayStation's game. What is known of that game is shown, never as
    /// confirmed for the package.
    pub made_for: Option<String>,
    /// The library's name for it. Only a hint, and not used once a catalogue
    /// entry is known: the file may be misnamed.
    pub file_name: String,
    /// The catalogue entries it is verified against.
    pub catalogue_names: Vec<String>,
    /// Saved SHA-1s of the game or its file. Any of them may prove a match.
    pub sha1s: Vec<String>,
    /// `sha1s` holds the checksum of the game itself, not only that of the
    /// archive or disc container around it, so a different one means something.
    pub content_hashed: bool,
    /// Serials read from the disc itself, never from the file name.
    pub serials: Vec<String>,
}

/// What keeps a possible match from being a verified one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchGap {
    /// The list gives only the start of the checksum, and it agrees.
    PartialChecksum,
    /// The disc's serial is the entry's; a serial is shared by revisions.
    SerialOnly(String),
    /// The entry has a complete checksum, the game has none saved yet.
    NotIdentified,
    /// The same NES edition by name with another checksum: the list counts some
    /// games without the file's header, which a saved checksum includes.
    NesHeader,
    /// The same edition by name, and the entry has no checksum to compare.
    NoChecksum,
    /// The entry or the game does not say which edition it is.
    EditionNotStated,
    /// The list has only the shortened name in an N64 cartridge's header.
    ShortName,
    /// The same edition by name with a different checksum.
    OtherChecksum,
    /// Made for the original game; yours is a package of it for another system.
    Package {
        made_for: String,
        yours: String,
    },
    OtherRevision {
        made_for: String,
        yours: String,
    },
    OtherRegion {
        made_for: String,
        yours: String,
    },
    OtherSerial {
        made_for: String,
        yours: String,
    },
}

impl MatchGap {
    /// The game is known to be another version than the entry was made for.
    pub fn other_version(&self) -> bool {
        matches!(
            self,
            Self::OtherChecksum
                | Self::Package { .. }
                | Self::OtherRevision { .. }
                | Self::OtherRegion { .. }
                | Self::OtherSerial { .. }
        )
    }

    /// The sentence shown to the player.
    pub fn explain(&self) -> String {
        let why = match self {
            Self::PartialChecksum => {
                "the list gives only the start of the checksum, and yours agrees with it".into()
            }
            Self::SerialOnly(serial) => {
                format!("your disc has the same serial ({serial}), which revisions can share")
            }
            Self::NotIdentified => "EmuWiz has no checksum of your game yet. Identify it and this \
                                    can be confirmed without importing the list again"
                .into(),
            Self::NesHeader => "the list may count this game's checksum without the file's \
                                header. EmuWiz checks your exact file before it uses this"
                .into(),
            Self::NoChecksum => {
                "the name says the same edition, but the list gives no checksum to confirm it"
                    .into()
            }
            Self::EditionNotStated => {
                "the title is the same, but the region or revision is not stated".into()
            }
            Self::ShortName => {
                "the list has only a shortened N64 header name that begins this title".into()
            }
            Self::OtherChecksum => "your file's checksum is not the one this was made for".into(),
            Self::Package { made_for, yours } => format!(
                "made for the original {made_for} game; yours is a package of it for {yours}, and \
                 codes of one need not work in the other"
            ),
            Self::OtherRevision { made_for, yours } => {
                format!("made for another revision ({made_for}; yours is {yours})")
            }
            Self::OtherRegion { made_for, yours } => {
                format!("made for another region ({made_for}; yours is {yours})")
            }
            Self::OtherSerial { made_for, yours } => {
                format!("made for another release ({made_for}; yours is {yours})")
            }
        };
        if self.other_version() {
            format!("Possible match, for another version of your game: {why}.")
        } else {
            format!("Possible match, your game's revision is not confirmed: {why}.")
        }
    }

    fn rank(&self) -> u8 {
        match self {
            Self::PartialChecksum => 1,
            Self::SerialOnly(_) => 2,
            Self::NotIdentified => 3,
            Self::NesHeader => 4,
            Self::NoChecksum => 5,
            Self::EditionNotStated => 6,
            Self::ShortName => 7,
            Self::OtherChecksum => 8,
            Self::Package { .. } => 9,
            Self::OtherRevision { .. } => 10,
            Self::OtherRegion { .. } => 11,
            Self::OtherSerial { .. } => 12,
        }
    }
}

/// One entry found for a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryMatch<'a> {
    pub entry: &'a KnownDiscovery,
    /// `None` only when a complete SHA-1 of the game is the entry's.
    pub gap: Option<MatchGap>,
}

impl DiscoveryMatch<'_> {
    pub fn verified(&self) -> bool {
        self.gap.is_none()
    }

    /// The same answer in the terms Explore and Copy code are guarded by.
    pub fn fit(&self) -> Fit {
        match &self.gap {
            None => Fit::Exact,
            Some(MatchGap::PartialChecksum) => Fit::Partial,
            Some(gap) if gap.other_version() => Fit::Other,
            Some(_) => Fit::Unchecked,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Revision {
    #[default]
    NotStated,
    /// `Rev 0`, `v1.0`: the first release, which catalogues usually leave out.
    First,
    Rev(RevisionNumber),
    Version(RevisionNumber),
}

impl Revision {
    fn read(token: &str) -> Option<Self> {
        let lower = token.to_ascii_lowercase();
        let bare = |text: &str| {
            text.split_once('.').is_some_and(|(major, minor)| {
                !major.is_empty()
                    && !minor.is_empty()
                    && (major.bytes().chain(minor.bytes())).all(|b| b.is_ascii_digit())
            })
        };
        let versioned = lower.starts_with('v') || bare(&lower);
        let text = if versioned && !lower.starts_with('v') {
            format!("x (v{lower})")
        } else if versioned {
            format!("x ({lower})")
        } else {
            format!("x ({token})")
        };
        let number = edition_tokens(&text).revision?;
        let first = RevisionNumber {
            major: u16::from(versioned),
            ..RevisionNumber::default()
        };
        Some(match (number == first, versioned) {
            (true, _) => Self::First,
            (false, true) => Self::Version(number),
            (false, false) => Self::Rev(number),
        })
    }

    fn same(self, other: Self) -> bool {
        let first = |r| matches!(r, Self::NotStated | Self::First);
        self == other || (first(self) && first(other))
    }

    fn label(self) -> String {
        match self {
            Self::NotStated => "no revision stated".into(),
            Self::First => "the first release".into(),
            Self::Rev(number) => format!("Rev {}", format_revision(&number)),
            Self::Version(number) => format!("v{}", format_revision(&number)),
        }
    }
}

/// Words in a release name that do not make it another game: which cheat
/// device a code is for, and hardware notes catalogues add or leave out.
const NOT_EDITION_WORDS: &[&str] = &[
    "gameshark",
    "game shark",
    "game genie",
    "gamegenie",
    "game buster",
    "action replay",
    "code breaker",
    "codebreaker",
    "xploder",
    "duckstation",
    "rumble",
    "rumbles",
    "rumble version",
    "sgb enhanced",
    "gb compatible",
    "ndsi enhanced",
    "ntsc",
    "pal",
    "playstation store",
];

/// Systems whose lists are also published with release numbers.
const NUMBERED: &[&str] = &["Nintendo DS", "PSP", "Game Boy Advance"];

/// What one name says about a release.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Release {
    /// Every title it goes by.
    titles: Vec<String>,
    /// The whole name, letters and digits only.
    whole: String,
    regions: Vec<String>,
    revision: Revision,
    disc: Option<u32>,
    /// Everything else the name says (demo, hack, side, publisher's note).
    words: Vec<String>,
    /// A TOSEC-style name's date and publisher.
    issue: Option<(String, String)>,
    serials: Vec<String>,
}

/// `ULUS-10160`, `NPUH10010` and `SLUS_123.45`, in one form.
fn serial(text: &str) -> Option<String> {
    let plain: String = text
        .trim()
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | '.' | ' '))
        .collect();
    (plain.len() == 9
        && plain.is_ascii()
        && plain[..4].bytes().all(|b| b.is_ascii_uppercase())
        && plain[4..].bytes().all(|b| b.is_ascii_digit()))
    .then(|| format!("{}-{}", &plain[..4], &plain[4..]))
}

fn push(list: &mut Vec<String>, value: String) {
    if !value.is_empty() && !list.contains(&value) {
        list.push(value);
    }
}

impl Release {
    fn read(name: &str, platform: &str) -> Self {
        let name = without_copy_number(without_game_extension(name.trim()));
        let mut release = Self {
            whole: normalise(name),
            ..Self::default()
        };
        if matches!(platform, "Amiga" | "AmigaCD32")
            && !name.contains('(')
            && let Some(slave) = whdload(name)
        {
            release.add_titles(slave.title);
            release.revision = Revision::read(&slave.version).unwrap_or_default();
            push(&mut release.words, slave.rest);
            return release;
        }
        // `2921 - Game (USA)`: some lists put the release number in front.
        if let Some((number, rest)) = name.split_once(" - ")
            && NUMBERED.contains(&platform)
            && number.len() == 4
            && number.bytes().all(|b| b.is_ascii_digit())
        {
            return Self {
                whole: release.whole,
                ..Self::read(rest, platform)
            };
        }
        let found = groups(name);
        let title_end = found.first().map_or(name.len(), |group| group.0);
        release.add_titles(&name[..title_end]);
        let dated = tosec_key(name).is_some();
        let mut plain = 0;
        for (_, _, inner, bracketed) in found {
            if bracketed {
                release.read_bracket(inner);
                continue;
            }
            plain += 1;
            if dated && plain == 1 {
                release.issue = Some((inner.to_lowercase(), String::new()));
            } else if dated && plain == 2 {
                if let Some(issue) = &mut release.issue {
                    issue.1 = normalise(inner);
                }
            } else {
                for part in inner.split(',').flat_map(|part| part.split(" - ")) {
                    release.read_word(part.trim());
                }
            }
        }
        release.words.sort();
        release
    }

    fn add_titles(&mut self, title: &str) {
        let title = title.trim();
        push(&mut self.titles, title_key(title));
        // RetroArch's cheat file names write `&` and `~` as `_`.
        if title.contains(" _ ") {
            push(&mut self.titles, title_key(&title.replace(" _ ", " & ")));
        }
        for other in title.split(" ~ ").flat_map(|part| part.split(" / ")) {
            push(&mut self.titles, title_key(other));
        }
    }

    fn read_bracket(&mut self, inner: &str) {
        if let Some(found) = serial(inner) {
            push(&mut self.serials, found);
        } else if inner.len() == 2 && inner.bytes().all(|b| b.is_ascii_uppercase()) {
            self.read_word(inner); // `[US]`, as PSP cheat lists write it.
        } else if let Some(other) = inner.to_lowercase().strip_prefix("aka ") {
            push(&mut self.titles, title_key(other));
        } else if !is_dump_flag(inner) {
            push(&mut self.words, normalise(inner));
        }
    }

    fn read_word(&mut self, word: &str) {
        if word.is_empty() {
            return;
        }
        if let Some(found) = serial(word) {
            push(&mut self.serials, found);
            return;
        }
        if let Some(revision) = Revision::read(word) {
            self.revision = revision;
            return;
        }
        // `(NA - Disc 1)`: two facts in one pair of brackets.
        if let Some((one, other)) = word.split_once(" - ") {
            self.read_word(one.trim());
            return self.read_word(other.trim());
        }
        let mut read = edition_tokens(&format!("x ({word})"));
        // `(USA Australia)`, when every word is a region.
        if read.regions.is_empty() && word.contains(' ') {
            read.regions = word
                .split(' ')
                .map(|part| edition_tokens(&format!("x ({part})")).regions)
                .take_while(|regions| !regions.is_empty())
                .flatten()
                .collect();
            if read.regions.len() < word.split(' ').count() {
                read.regions.clear();
            }
        }
        if let Some(disc) = &read.disc {
            self.disc = Some(disc.number);
        }
        for region in &read.regions {
            push(&mut self.regions, region.clone());
        }
        let known = !read.regions.is_empty() || !read.languages.is_empty() || read.disc.is_some();
        let word_lower = word.to_lowercase();
        // `(M4)`: TOSEC's count of languages.
        let languages = word_lower
            .strip_prefix('m')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if !known && !languages && !NOT_EDITION_WORDS.contains(&word_lower.as_str()) {
            push(&mut self.words, normalise(word));
        }
    }

    /// The same title, and nothing that says it is another thing under it.
    fn same_game(&self, other: &Self) -> bool {
        self.titles.iter().any(|title| other.titles.contains(title))
            && self.words == other.words
            && match (&self.issue, &other.issue) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
            && match (self.disc, other.disc) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
    }

    fn regions_agree(&self, other: &Self) -> bool {
        let group = |region: &str| match region {
            "North America" => "USA".to_string(),
            "United Kingdom" => "Europe".to_string(),
            other => other.to_string(),
        };
        let world = |regions: &[String]| regions.iter().any(|region| region == "World");
        world(&self.regions)
            || world(&other.regions)
            || self
                .regions
                .iter()
                .any(|a| other.regions.iter().any(|b| group(a) == group(b)))
    }
}

/// Where each entry is found. Built once, when the list is read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct MatchIndex {
    releases: Vec<Release>,
    platforms: Vec<Option<&'static str>>,
    sha1: HashMap<String, Vec<u32>>,
    /// Entries with only the start of a checksum, by its first eight digits.
    sha1_start: HashMap<String, Vec<u32>>,
    title: HashMap<(&'static str, String), Vec<u32>>,
    serial: HashMap<(&'static str, String), Vec<u32>>,
    /// Cut-off N64 header names, and whether the name fills the header.
    short: HashMap<String, Vec<(u32, bool)>>,
}

const N64: &str = "Nintendo 64";
const NES: &str = "Nintendo Entertainment System";
/// An N64 header holds 20 characters; a name cut at a space has one fewer.
const HEADER_NAME: usize = 20;
const SHORTEST_CUT_NAME: usize = 12;
const SHA1_START: usize = 8;

fn complete_sha1(text: &str) -> Option<String> {
    let text = text.trim().to_ascii_lowercase();
    (text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit())).then_some(text)
}

/// One name for a system and the systems EmuWiz treats as the same.
fn system(name: &str) -> Option<&'static str> {
    let id = crate::canonical_platform_for_alias(name)?;
    crate::platform::equivalent_platform_ids(id)
        .into_iter()
        .chain([id])
        .min()
}

fn entry_release(entry: &KnownDiscovery, platform: &str) -> Release {
    let full = if entry.file_name.is_empty() {
        &entry.game
    } else {
        &entry.file_name
    };
    let mut release = Release::read(full, platform);
    for title in Release::read(&entry.game, platform).titles {
        push(&mut release.titles, title);
    }
    // The revision field is prose: read only whole region names, serials and
    // the words that say it is not the retail game. Arcade sets are named
    // exactly by their short name, whatever the prose adds.
    if platform != "Arcade" {
        let note = entry.revision.split([',', ';', '(', ')']).map(str::trim);
        if release.regions.is_empty() {
            for part in note {
                for region in edition_tokens(&format!("x ({part})")).regions {
                    push(&mut release.regions, region);
                }
            }
        }
        for word in entry.revision.split_whitespace() {
            let word = word.trim_matches(|c: char| !c.is_alphanumeric());
            if let Some(found) = serial(word) {
                push(&mut release.serials, found);
            }
            if edition_tokens(&format!("x ({word})")).class == EditionClass::PreRelease
                && !release.pre_release()
            {
                push(&mut release.words, normalise(word));
                release.words.sort();
            }
        }
    }
    release
}

impl Release {
    fn pre_release(&self) -> bool {
        self.words.iter().any(|word| {
            ["beta", "proto", "demo", "sample", "alpha", "kiosk"]
                .iter()
                .any(|early| word.starts_with(early))
        })
    }
}

impl MatchIndex {
    pub(super) fn build(entries: &[KnownDiscovery]) -> Self {
        let mut index = Self::default();
        let mut systems: HashMap<&str, Option<&'static str>> = HashMap::new();
        let n64 = system(N64);
        for (at, entry) in entries.iter().enumerate() {
            let at = at as u32;
            let platform = *systems
                .entry(entry.system.as_str())
                .or_insert_with(|| system(&entry.system));
            index.platforms.push(platform);
            let Some(platform) = platform else {
                index.releases.push(Release::default());
                continue;
            };
            let release = entry_release(entry, platform);
            if let Some(sha1) = complete_sha1(&entry.sha1) {
                index.sha1.entry(sha1).or_default().push(at);
            } else if let Some(start) = entry.sha1.trim().get(..SHA1_START) {
                let start = start.to_ascii_lowercase();
                index.sha1_start.entry(start).or_default().push(at);
            }
            for title in &release.titles {
                let key = (platform, title.clone());
                index.title.entry(key).or_default().push(at);
            }
            for serial in &release.serials {
                let key = (platform, serial.clone());
                index.serial.entry(key).or_default().push(at);
            }
            let name = entry.game.trim();
            if Some(platform) == n64
                && name.chars().count() <= HEADER_NAME
                && !name.contains('(')
                && normalise(name).chars().count() >= SHORTEST_CUT_NAME
            {
                let full = name.chars().count() + 1 >= HEADER_NAME;
                let key = normalise(name);
                index.short.entry(key).or_default().push((at, full));
            }
            index.releases.push(release);
        }
        index
    }
}

/// The game's own checksum is known and is not the entry's.
fn other_content(entry: &KnownDiscovery, game: &KnownGame) -> bool {
    let fits = |fit| (game.sha1s.iter()).any(|sha1| entry.fit(Some(sha1)) == fit);
    game.content_hashed && fits(Fit::Other) && !fits(Fit::Partial)
}

/// Why `entry`, the same game as `yours`, is not a verified match.
fn gap(entry: &KnownDiscovery, made_for: &Release, yours: &Release, game: &KnownGame) -> MatchGap {
    let list = |regions: &[String]| regions.join(", ");
    // A shared serial settles the region, not the revision or the content.
    let shared = made_for.serials.iter().find(|s| game.serials.contains(s));
    if shared.is_none()
        && let ([theirs, ..], [mine, ..]) = (&made_for.serials[..], &game.serials[..])
    {
        return MatchGap::OtherSerial {
            made_for: theirs.clone(),
            yours: mine.clone(),
        };
    }
    let stated = |release: &Release| {
        !release.regions.is_empty()
            || release.issue.is_some()
            || !matches!(release.revision, Revision::NotStated)
    };
    if shared.is_none()
        && !made_for.regions.is_empty()
        && !yours.regions.is_empty()
        && !made_for.regions_agree(yours)
    {
        return MatchGap::OtherRegion {
            made_for: list(&made_for.regions),
            yours: list(&yours.regions),
        };
    }
    // Lists keyed by serial seldom name a revision; silence there says nothing.
    let silent = shared.is_some() && made_for.revision == Revision::NotStated;
    if !silent && stated(made_for) && stated(yours) && !made_for.revision.same(yours.revision) {
        return MatchGap::OtherRevision {
            made_for: made_for.revision.label(),
            yours: yours.revision.label(),
        };
    }
    let fits: Vec<Fit> = game
        .sha1s
        .iter()
        .map(|sha1| entry.fit(Some(sha1)))
        .collect();
    if fits.contains(&Fit::Partial) {
        return MatchGap::PartialChecksum;
    }
    if other_content(entry, game) {
        return if system(&game.platform) == system(NES) {
            MatchGap::NesHeader
        } else {
            MatchGap::OtherChecksum
        };
    }
    if let Some(serial) = shared {
        return MatchGap::SerialOnly(serial.clone());
    }
    if complete_sha1(&entry.sha1).is_some() {
        return MatchGap::NotIdentified;
    }
    if made_for.whole == yours.whole || (stated(made_for) && stated(yours)) {
        MatchGap::NoChecksum
    } else {
        MatchGap::EditionNotStated
    }
}

impl KnownDiscoveries {
    /// The entries for one library game: verified ones first, then possible
    /// ones from nearest to furthest, best tier first within each.
    ///
    /// For a package, those of the original game follow. None of them counts
    /// as verified: the package is other content than the game it holds.
    pub fn for_game(&self, game: &KnownGame) -> Vec<DiscoveryMatch<'_>> {
        let mut found = self.on_its_system(game);
        let Some(made_for) = &game.made_for else {
            return found;
        };
        let original = KnownGame {
            platform: made_for.clone(),
            made_for: None,
            sha1s: Vec::new(),
            content_hashed: false,
            ..game.clone()
        };
        found.extend(self.on_its_system(&original).into_iter().map(|mut found| {
            if !found.gap.as_ref().is_some_and(MatchGap::other_version) {
                found.gap = Some(MatchGap::Package {
                    made_for: made_for.clone(),
                    yours: game.platform.clone(),
                });
            }
            found
        }));
        found
    }

    fn on_its_system(&self, game: &KnownGame) -> Vec<DiscoveryMatch<'_>> {
        let Some(platform) = system(&game.platform) else {
            return Vec::new();
        };
        let index = &self.index;
        let n64 = system(N64);
        let mut found: BTreeMap<u32, Option<MatchGap>> = BTreeMap::new();
        for sha1 in game.sha1s.iter().filter_map(|sha1| complete_sha1(sha1)) {
            for at in index.sha1.get(&sha1).into_iter().flatten() {
                if index.platforms[*at as usize] == Some(platform) {
                    found.insert(*at, None);
                }
            }
            for at in index
                .sha1_start
                .get(&sha1[..SHA1_START])
                .into_iter()
                .flatten()
            {
                if index.platforms[*at as usize] == Some(platform)
                    && self.entries[*at as usize].fit(Some(&sha1)) == Fit::Partial
                {
                    found.insert(*at, Some(MatchGap::PartialChecksum));
                }
            }
        }
        let names: Vec<Release> = if game.catalogue_names.is_empty() {
            vec![Release::read(&game.file_name, platform)]
        } else {
            let read = |name: &String| Release::read(name, platform);
            game.catalogue_names.iter().map(read).collect()
        };
        let mut offer = |at: u32, gap: MatchGap| {
            let slot = found.entry(at).or_insert_with(|| Some(gap.clone()));
            if slot.as_ref().is_some_and(|old| old.rank() > gap.rank()) {
                *slot = Some(gap);
            }
        };
        for yours in &names {
            for title in &yours.titles {
                let key = (platform, title.clone());
                for at in index.title.get(&key).into_iter().flatten() {
                    let made_for = &index.releases[*at as usize];
                    if made_for.same_game(yours) {
                        offer(*at, gap(&self.entries[*at as usize], made_for, yours, game));
                    }
                }
                // The header never says demo or hack, so only a plain game.
                if Some(platform) == n64 && yours.words.is_empty() {
                    for end in SHORTEST_CUT_NAME..=HEADER_NAME {
                        let cut = title.get(..end).filter(|_| end < title.len());
                        // `Pokemon Stadium` is whole, not a cut `… Stadium 2`.
                        let sequel = title.as_bytes().get(end).is_some_and(u8::is_ascii_digit);
                        for (at, full) in cut
                            .and_then(|cut| index.short.get(cut))
                            .into_iter()
                            .flatten()
                        {
                            if sequel && !full {
                                continue;
                            }
                            let entry = &self.entries[*at as usize];
                            let gap = if other_content(entry, game) {
                                MatchGap::OtherChecksum
                            } else {
                                MatchGap::ShortName
                            };
                            offer(*at, gap);
                        }
                    }
                }
            }
        }
        // A disc's own serial finds its entries under any title.
        for serial in &game.serials {
            let key = (platform, serial.clone());
            for at in index.serial.get(&key).into_iter().flatten() {
                let made_for = &index.releases[*at as usize];
                for yours in &names {
                    if made_for.words.is_empty() || made_for.words == yours.words {
                        offer(*at, gap(&self.entries[*at as usize], made_for, yours, game));
                    }
                }
            }
        }
        let mut found: Vec<DiscoveryMatch<'_>> = found
            .into_iter()
            .map(|(at, gap)| DiscoveryMatch {
                entry: &self.entries[at as usize],
                gap,
            })
            .collect();
        found.sort_by_key(|found| {
            (
                found.gap.as_ref().map_or(0, MatchGap::rank),
                found.entry.tier(),
                std::cmp::Reverse(found.entry.rank),
            )
        });
        found
    }
}

/// A serial as this module compares them, from one EmuWiz read off a disc.
pub fn discovery_serial(text: &str) -> Option<String> {
    serial(&text.to_ascii_uppercase())
}

#[cfg(test)]
mod tests;

//! Titles EmuWiz gives by itself (owner, 2027-01-02: "Automatically use
//! reliable, unambiguous arcade catalogue titles as display names while
//! preserving the original set filenames."; "Keep genuinely ambiguous or
//! conflicting results in a separate review queue.").
//!
//! It is the ordinary title change ([`super::library_titles`]) with its
//! receipt, History entry and Undo; the receipt says that nobody asked for
//! it. Only the title shown changes: no file is renamed and nothing counts
//! as verified by it. What was undone is remembered by the receipt itself,
//! in its state, which earlier versions write too: nothing else is kept.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use super::Database;
use super::library_titles::{
    TitleApplied, TitleOrigin, TitleReceipt, TitleRequest, TitleState, TitlesSettled,
    all_title_receipts,
};

/// The purpose of the library backup made before the first automatic titles.
pub const AUTOMATIC_TITLES_BACKUP_PURPOSE: &str = "before-automatic-titles";

/// Why a title is not used by itself. The person decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TitleDoubt {
    /// The file name and the title inside name different things.
    Differs,
    /// They agree, but not on the number ("2" and "3").
    Numbers,
    /// Only one of them says it is a demo or a preview.
    Demo,
    /// Files with other names give the very same title.
    Shared,
    /// Written letter by letter, or made for the installer.
    Written,
    /// A check found the file to be another arcade set.
    OtherSet,
    /// The person put the old title back.
    Undone,
    /// What was undone earlier cannot be read.
    Unread,
    /// The lists that have this very game call it different things.
    Several,
    /// The file name says something the listed name leaves out.
    More,
}

impl TitleDoubt {
    pub fn words(self) -> &'static str {
        match self {
            Self::Differs => "The file name and the title inside the file do not agree.",
            Self::Numbers => "The number in the title is not the one in the file name.",
            Self::Demo => "Only one of title and file name says it is a demo.",
            Self::Shared => "Files with other names give the same title.",
            Self::Written => "The title inside is not written as a normal title.",
            Self::OtherSet => "The last check found this file to be another arcade set.",
            Self::Undone => "You put the old title back.",
            Self::Several => "The lists that have this game give it different names.",
            Self::More => {
                "The file name says more than the list, such as a version, a disk or a subtitle."
            }
            Self::Unread => "A record of earlier title changes could not be read.",
        }
    }
}

/// A name as it is compared: its words without spelling differences that say
/// nothing, its numbers, and whether it says it is a demo.
#[derive(Debug, PartialEq, Eq)]
struct Compared {
    letters: String,
    numbers: Vec<String>,
    demo: bool,
}

/// `text` in words: split at anything that is no letter or digit, before a
/// capital after a small letter, and between letters and digits.
fn words_of(text: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut last = ' ';
    for c in text.chars() {
        let splits = (last.is_lowercase() && c.is_uppercase())
            || (last.is_alphabetic() && c.is_ascii_digit())
            || (last.is_ascii_digit() && c.is_alphabetic());
        if (splits || !c.is_alphanumeric()) && words.last().is_some_and(|word| !word.is_empty()) {
            words.push(String::new());
        }
        // An apostrophe joins: "Maclean's" is one word.
        if c == '\'' && last.is_alphabetic() {
            if let Some(whole) = words.len().checked_sub(2) {
                words.truncate(whole + 1);
            }
            continue;
        }
        if c.is_alphanumeric()
            && let Some(word) = words.last_mut()
        {
            word.extend(c.to_lowercase());
        }
        last = c;
    }
    words.retain(|word| !word.is_empty());
    words
}

fn roman(word: &str) -> Option<&'static str> {
    Some(match word {
        "ii" => "2",
        "iii" => "3",
        "iv" => "4",
        "v" => "5",
        "vi" => "6",
        "vii" => "7",
        "viii" => "8",
        "ix" => "9",
        _ => return None,
    })
}

/// `text` without what stands in brackets.
fn outside_brackets(text: &str) -> String {
    let mut depth = 0_u32;
    text.chars()
        .filter(|c| match c {
            '(' | '[' => {
                depth += 1;
                false
            }
            ')' | ']' => {
                depth = depth.saturating_sub(1);
                false
            }
            _ => depth == 0,
        })
        .collect()
}

impl Compared {
    fn of(text: &str) -> Self {
        let demo = words_of(text)
            .iter()
            .any(|word| matches!(word.as_str(), "demo" | "preview"));
        // The edition and the machine it is for are no part of the title.
        let mut text = outside_brackets(text).replace("CD\u{b3}\u{b2}", " ");
        for edition in ["CD32", "AGA", "ECS", "OCS", "NTSC", "PAL", "CDTV"] {
            text = text.replace(edition, " ");
        }
        let mut compared = Self {
            letters: String::new(),
            numbers: Vec::new(),
            demo,
        };
        for word in words_of(&text) {
            if matches!(
                word.as_str(),
                "the" | "a" | "an" | "and" | "of" | "n" | "demo" | "preview"
            ) {
                continue;
            }
            let word = roman(&word).map_or(word, str::to_owned);
            if word.bytes().all(|byte| byte.is_ascii_digit()) {
                compared.numbers.push(word.clone());
            }
            compared.letters.push_str(&word);
        }
        compared
    }
}

/// How many letters have to change to make `one` into `other`, up to `most`.
fn letters_apart(one: &str, other: &str, most: usize) -> bool {
    let (one, other): (Vec<char>, Vec<char>) = (one.chars().collect(), other.chars().collect());
    if one.len().abs_diff(other.len()) > most {
        return false;
    }
    let mut row: Vec<usize> = (0..=other.len()).collect();
    for (at, a) in one.iter().enumerate() {
        let mut before = row[0];
        row[0] = at + 1;
        for (to, b) in other.iter().enumerate() {
            let changed = before + usize::from(a != b);
            before = row[to + 1];
            row[to + 1] = changed.min(before + 1).min(row[to] + 1);
        }
    }
    row[other.len()] <= most
}

/// The name an install's file has, without its version ("Name_v1.2_0345").
fn install_name(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    stem.split('_').next().unwrap_or_default().to_owned()
}

/// Whether the title a file gives from inside is its game's, going by the
/// only other thing known: the name of the file.
fn inside_title_doubt(name: &str, title: &str) -> Option<TitleDoubt> {
    let single = words_of(title)
        .iter()
        .rev()
        .take(64)
        .fold((0, 0), |(most, now), word| {
            let now = if word.chars().count() == 1 {
                now + 1
            } else {
                0
            };
            (most.max(now), now)
        })
        .0;
    if single >= 4 || title.to_lowercase().contains("debug") {
        return Some(TitleDoubt::Written);
    }
    let (file, inside) = (Compared::of(name), Compared::of(title));
    if file.letters.is_empty() || inside.letters.is_empty() {
        return Some(TitleDoubt::Differs);
    }
    if file.demo != inside.demo {
        return Some(TitleDoubt::Demo);
    }
    if file.letters == inside.letters {
        return None;
    }
    let (short, long) = if file.letters.len() <= inside.letters.len() {
        (&file.letters, &inside.letters)
    } else {
        (&inside.letters, &file.letters)
    };
    let part = long.starts_with(short.as_str()) && short.chars().count() >= 3
        || short.chars().count() >= 5 && long.contains(short.as_str());
    let close = || letters_apart(short, long, long.chars().count() / 6);
    if !part && !close() {
        return Some(TitleDoubt::Differs);
    }
    (file.numbers != inside.numbers).then_some(TitleDoubt::Numbers)
}

/// What a name says beside its title: its disk or side, version or revision,
/// and whether it is a translation or a hack.
fn marks_of(name: &str) -> BTreeSet<String> {
    let lower = name.to_lowercase();
    let mut marks = BTreeSet::new();
    if ["[t-", "[t+", "[t ", "[tr ", "translat"]
        .iter()
        .any(|mark| lower.contains(mark))
    {
        marks.insert("translation".to_owned());
    }
    if lower.contains("[h") || lower.contains("hack") {
        marks.insert("hack".to_owned());
    }
    let words: Vec<&str> = lower
        .split(|c: char| !(c.is_alphanumeric() || c == '.'))
        .map(|word| word.trim_matches('.'))
        .filter(|word| !word.is_empty())
        .collect();
    let plain = |number: &str| number.trim_start_matches('0').to_owned();
    for (at, word) in words.iter().enumerate() {
        let next = words.get(at + 1).copied().unwrap_or_default();
        if let Some(number) = version_of(word) {
            marks.insert(format!("version {number}"));
        }
        // "Disk 2", "Side B", "Rev 1", and the same in one word.
        for (kind, same) in [
            ("disk", "disk"),
            ("disc", "disk"),
            ("cd", "disk"),
            ("side", "side"),
            ("tape", "tape"),
            ("part", "part"),
            ("rev", "revision"),
            ("revision", "revision"),
        ] {
            let Some(rest) = word.strip_prefix(kind) else {
                continue;
            };
            let which = if rest.is_empty() { next } else { rest };
            let number = !which.is_empty() && which.bytes().all(|b| b.is_ascii_digit());
            let letter = rest.is_empty() && which.len() == 1;
            if number || letter {
                marks.insert(format!("{same} {}", plain(which)));
            }
        }
    }
    marks
}

/// The number of a version, when the word is one: "v1.02", "v21".
fn version_of(word: &str) -> Option<&str> {
    word.strip_prefix('v')
        .map(|number| number.trim_start_matches('.'))
        .filter(|number| number.starts_with(|c: char| c.is_ascii_digit()))
}

/// The letters and digits of a name's title: without what stands in brackets,
/// versions and revisions.
fn read_as(name: &str) -> String {
    let mut open = 0_usize;
    let mut outside = String::new();
    for c in name.to_lowercase().chars() {
        match c {
            '(' | '[' => open += 1,
            ')' | ']' => {
                open = open.saturating_sub(1);
                outside.push(' ');
            }
            _ if open == 0 => outside.push(c),
            _ => {}
        }
    }
    let words: Vec<&str> = outside.split_whitespace().collect();
    let mut title = String::new();
    let mut skip = false;
    for (at, word) in words.iter().enumerate() {
        if std::mem::take(&mut skip) || version_of(word).is_some() {
            continue;
        }
        if at > 0
            && matches!(*word, "rev" | "revision")
            && words
                .get(at + 1)
                .is_some_and(|next| next.len() == 1 || next.bytes().all(|b| b.is_ascii_digit()))
        {
            skip = true;
            continue;
        }
        title.extend(word.chars().filter(|c| c.is_alphanumeric()));
    }
    title
}

/// What a game whose title is its file's name is to do with the names the
/// lists give it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listed<'a> {
    /// Nothing: it reads the same already, or the list has only a short code.
    Same,
    Set(&'a str),
    Review(&'a str, TitleDoubt),
}

/// Only a title that reads differently is worth a change: "Name (EU)" and
/// "Name (Europe) (En,Fr)" are both shown as "Name", and a file name that
/// says more than the list is never replaced by less.
pub fn listed_title<'a>(file: &str, names: &'a [String]) -> Listed<'a> {
    let own = read_as(file);
    let Some(first) = names.first() else {
        return Listed::Same;
    };
    if names
        .iter()
        .any(|name| name == file || read_as(name) == own || read_as(without_number(name)) == own)
    {
        return Listed::Same;
    }
    let Some(title) = one_listed_title(names) else {
        return Listed::Review(first, TitleDoubt::Several);
    };
    let code = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
    let listed = read_as(title);
    if title.chars().all(code) || listed.is_empty() {
        return Listed::Same;
    }
    // "1_Name": a number put before the name, which is none of the title.
    let unnumbered = match file.split_once('_') {
        Some((number, rest)) if number.len() <= 2 && number.bytes().all(|b| b.is_ascii_digit()) => {
            read_as(rest)
        }
        _ => own,
    };
    let less = unnumbered != listed && unnumbered.contains(&listed);
    if less || !marks_of(file).is_subset(&marks_of(title)) {
        return Listed::Review(title, TitleDoubt::More);
    }
    Listed::Set(title)
}

/// A listed name without the release number before it ("0123 - Name").
fn without_number(name: &str) -> &str {
    match name.split_once(" - ") {
        Some((number, rest))
            if number.len() == 4
                && number.bytes().all(|b| b.is_ascii_digit())
                && !rest.trim().is_empty() =>
        {
            rest
        }
        _ => name,
    }
}

/// The one title the lists give a verified game of these names, `None` when
/// they do not agree. A list that numbers its releases ("0123 - Name") agrees
/// with one that does not, and the name without the number is the title.
fn one_listed_title(names: &[String]) -> Option<&str> {
    let first = names.first()?;
    if names.iter().all(|name| name == first) {
        return Some(first);
    }
    let title = without_number(first);
    let agreed = names.iter().all(|name| without_number(name) == title)
        && names.iter().any(|name| name == title);
    agreed.then_some(title)
}

/// A title read from inside a file, to be judged.
#[derive(Clone, Debug)]
pub struct InsideOffer<'a> {
    pub id: i64,
    pub path: &'a Path,
    pub title: &'a str,
}

/// Which of the titles files give from inside are in doubt, and why. Judged
/// together: one title given by files of different names is one of them's.
pub fn inside_title_doubts(
    offers: &[InsideOffer<'_>],
    facts: &TitleFacts,
) -> HashMap<i64, TitleDoubt> {
    let mut names: HashMap<String, HashSet<String>> = HashMap::new();
    for offer in offers {
        names
            .entry(offer.title.to_lowercase())
            .or_default()
            .insert(Compared::of(&install_name(offer.path)).letters);
    }
    offers
        .iter()
        .filter_map(|offer| {
            let name = install_name(offer.path);
            let shared = || {
                // The file that has the very name keeps the title.
                let shared = names
                    .get(&offer.title.to_lowercase())
                    .is_some_and(|names| names.len() > 1);
                (shared && Compared::of(&name).letters != Compared::of(offer.title).letters)
                    .then_some(TitleDoubt::Shared)
            };
            let doubt = facts
                .held_back(offer.id, offer.path)
                .or_else(|| inside_title_doubt(&name, offer.title))
                .or_else(shared);
            doubt.map(|doubt| (offer.id, doubt))
        })
        .collect()
}

fn hashed(one: &(impl Hash + ?Sized)) -> u64 {
    let mut hasher = DefaultHasher::new();
    one.hash(&mut hasher);
    hasher.finish()
}

fn stem_of(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// What the title receipts say of each game.
#[derive(Clone, Debug, Default)]
pub struct TitleFacts {
    /// Games whose old title was put back, whatever the new one was: by
    /// number, and by file name for a game that has another number since (a
    /// move, a library read anew).
    undone: HashSet<i64>,
    undone_names: HashSet<u64>,
    /// Not every receipt could be read, so what was undone is not known.
    unread: bool,
    /// Games whose title a person set; a title of theirs is never replaced,
    /// also when it was set back to the file's name by hand.
    by_person: HashSet<i64>,
    /// The title set by itself last, and where it came from.
    automatic: HashMap<i64, (u64, Arc<str>)>,
    /// Whether titles were ever set by themselves, also when put back since.
    ever_automatic: bool,
    /// A change was cut off: whether it reached the library is not known yet.
    unsettled: bool,
}

impl TitleFacts {
    fn of(receipts: Vec<TitleReceipt>) -> Self {
        let mut facts = Self::default();
        let mut sources: HashMap<String, Arc<str>> = HashMap::new();
        // Oldest first: the last word on a game counts.
        for receipt in receipts.into_iter().rev() {
            facts.ever_automatic |=
                receipt.automatic.is_some() && receipt.state != TitleState::Applying;
            facts.unsettled |= receipt.state == TitleState::Applying || receipt.unfinished;
            for change in receipt.changes {
                let title = hashed(change.new_title.as_str());
                let name = hashed(stem_of(&change.path).as_str());
                match receipt.state {
                    TitleState::Undone => {
                        facts.undone.insert(change.archive_id);
                        facts.undone_names.insert(name);
                    }
                    TitleState::Applied if receipt.automatic.is_some() => {
                        let from = match change.origin {
                            TitleOrigin::VerifiedCatalogue(from)
                            | TitleOrigin::SuggestedCatalogue(from)
                            | TitleOrigin::DetectedFromFile(from) => from,
                            TitleOrigin::Manual => continue,
                        };
                        let from = sources
                            .entry(from)
                            .or_insert_with_key(|from| Arc::from(from.as_str()));
                        facts
                            .automatic
                            .insert(change.archive_id, (title, Arc::clone(from)));
                    }
                    TitleState::Applied => {
                        facts.by_person.insert(change.archive_id);
                        // A title chosen after an Undo: no longer undone.
                        facts.undone.remove(&change.archive_id);
                        facts.undone_names.remove(&name);
                    }
                    TitleState::Applying => {}
                }
            }
        }
        facts
    }

    /// Reads the receipts in `dir`; kept until one of them changes.
    pub fn read(dir: &Path) -> Arc<Self> {
        type Mark = (PathBuf, Vec<(std::ffi::OsString, u64, Option<SystemTime>)>);
        static KEPT: Mutex<Option<(Mark, Arc<TitleFacts>)>> = Mutex::new(None);
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let about = entry.metadata().ok()?;
                Some((entry.file_name(), about.len(), about.modified().ok()))
            })
            .collect();
        files.sort();
        let mark = (dir.to_path_buf(), files);
        let mut kept = KEPT.lock().unwrap_or_else(|error| error.into_inner());
        if let Some((of, facts)) = kept.as_ref()
            && *of == mark
        {
            return Arc::clone(facts);
        }
        let (receipts, all) = all_title_receipts(dir);
        let mut facts = Self::of(receipts);
        facts.unread = !all;
        let facts = Arc::new(facts);
        if facts.unread {
            // Not kept: the next look may find it readable.
            return facts;
        }
        *kept = Some((mark, Arc::clone(&facts)));
        facts
    }

    /// The receipts of the library at `database`, beside it.
    pub fn beside(database: &Path) -> Arc<Self> {
        database.parent().map_or_else(Arc::default, |folder| {
            Self::read(&folder.join(super::library_titles::RECEIPT_FOLDER))
        })
    }

    /// Whether the old title of this game was put back and nobody chose
    /// another since.
    pub fn was_undone(&self, id: i64, path: &Path) -> bool {
        self.undone.contains(&id)
            || (!self.undone_names.is_empty()
                && self.undone_names.contains(&hashed(stem_of(path).as_str())))
    }

    /// Why this game gets no title by itself, for what was done before.
    pub fn held_back(&self, id: i64, path: &Path) -> Option<TitleDoubt> {
        if self.unread {
            return Some(TitleDoubt::Unread);
        }
        self.was_undone(id, path).then_some(TitleDoubt::Undone)
    }

    /// Whether a receipt could not be read: nothing may be set then.
    pub fn unread(&self) -> bool {
        self.unread
    }

    pub fn set_by_a_person(&self, id: i64) -> bool {
        self.by_person.contains(&id)
    }

    /// Whether `title` is the one EmuWiz gave this game by itself.
    pub fn is_automatic(&self, id: i64, title: &str) -> bool {
        self.source_of(id, title).is_some()
    }

    /// Where the title of this game came from, when it was set by itself and
    /// is still the one shown.
    pub fn source_of(&self, id: i64, title: &str) -> Option<&str> {
        self.automatic
            .get(&id)
            .filter(|(set, _)| *set == hashed(title))
            .map(|(_, from)| &**from)
    }

    /// Whether any title was ever set by itself.
    pub fn any_automatic(&self) -> bool {
        self.ever_automatic
    }

    /// Whether a change was cut off and has to be looked at
    /// ([`Database::settle_title_changes`]).
    pub fn unsettled(&self) -> bool {
        self.unsettled
    }
}

/// A game whose title is still its file's name, to be given a better one.
#[derive(Clone, Debug)]
pub struct Untitled {
    pub id: i64,
    pub path: PathBuf,
    /// Its title now.
    pub title: String,
    /// Its system, as it is shown.
    pub system: String,
}

/// What one pass may do, sorted: titles to set by system, and how many were
/// left, by system and reason.
#[derive(Debug, Default)]
pub struct Sorted {
    pub set: BTreeMap<String, Vec<TitleRequest>>,
    pub for_review: BTreeMap<(String, TitleDoubt), usize>,
    /// The person has a title or an earlier decision for it.
    pub own: BTreeMap<String, usize>,
    /// Nothing better is known.
    pub none: BTreeMap<String, usize>,
}

impl Sorted {
    /// Puts one game where it belongs. `decided`: its person answered a
    /// question about its name before.
    pub fn take(
        &mut self,
        game: Untitled,
        offer: Option<(String, TitleOrigin)>,
        doubt: Option<TitleDoubt>,
        facts: &TitleFacts,
        decided: bool,
    ) {
        if decided || facts.set_by_a_person(game.id) {
            *self.own.entry(game.system).or_default() += 1;
            return;
        }
        let Some((new_title, origin)) = offer.filter(|(title, _)| *title != game.title) else {
            *self.none.entry(game.system).or_default() += 1;
            return;
        };
        if let Some(doubt) = facts.held_back(game.id, &game.path).or(doubt) {
            *self.for_review.entry((game.system, doubt)).or_default() += 1;
            return;
        }
        self.set.entry(game.system).or_default().push(TitleRequest {
            path: game.path,
            seen_title: game.title,
            new_title,
            origin,
        });
    }

    pub fn to_set(&self) -> usize {
        self.set.values().map(Vec::len).sum()
    }
}

/// Where the arcade games that stay without a better title are noted, so the
/// large arcade list is not read at every start to find the same nothing.
fn asked_path(receipts: &Path) -> PathBuf {
    receipts.with_file_name("automatic-titles-asked")
}

/// What was asked when nothing more was found: the games and the lists.
pub fn asked_key(games: impl Iterator<Item = i64>, lists: &str) -> String {
    let mut games: Vec<i64> = games.collect();
    games.sort_unstable();
    format!("{:016x}-{lists}", hashed(&games))
}

/// Whether this was asked before. An unreadable note only means asking again.
pub fn was_asked(receipts: &Path, key: &str) -> bool {
    std::fs::read_to_string(asked_path(receipts)).is_ok_and(|kept| kept == key)
}

pub fn note_asked(receipts: &Path, key: &str) {
    if let Err(error) = crate::atomic_write_text(&asked_path(receipts), key) {
        log::debug!("automatic titles: what was asked was not noted: {error}");
    }
}

impl Database {
    /// Looks up in the library whether a change that was cut off is there:
    /// one that is gets its Undo in History, one that is not is forgotten. An
    /// Undo or a change that was cut off on the way is finished.
    pub fn settle_title_changes(&mut self, dir: &Path) -> TitlesSettled {
        self.settle_title_receipts(dir)
    }

    /// [`Self::apply_title_changes`] for titles nobody asked for: the same
    /// change with the same Undo, marked in its receipt.
    pub fn apply_automatic_titles(
        &mut self,
        dir: &Path,
        system: &str,
        requests: &[TitleRequest],
    ) -> Result<TitleApplied, String> {
        self.change_titles(dir, requests, Some(system))
    }
}

#[cfg(test)]
#[path = "automatic_titles_tests.rs"]
mod tests;

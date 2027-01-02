//! One game across systems: groups One per Game's games on different systems
//! that are the same game.
//!
//! A layer above One per Game, never beside it. Each member is a One per Game
//! game on one system (a [`Work`] with its editions) or a file One per Game
//! shows on its own, so every system, release, region and edition stays one
//! click away and keeps its own edition choice.
//!
//! # Evidence, never proof
//!
//! A shared IGDB id from RomM is a reason to *suggest* a group. Nothing is
//! grouped until the person confirms it (one at a time, or a reviewed batch
//! with one Undo). A confirmed group is a choice the person made: it never
//! feeds verification, naming, duplicate or repair decisions, and writes no
//! identity. Known conflicts are never suggested.
//!
//! Choices live in One per Game's own preferences file
//! ([`super::preferences`]), under their own keys. A RomM refresh can only add
//! suggestions; confirmed groups, ungrouped games and removed members stay as
//! the person left them.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{EditionIndex, FileEvidence, WorkRef};
use crate::identity_source::cache::IdentityCache;
use crate::identity_source::model::ExternalVerification;

/// How RomM tied a library file to its record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RommMatch {
    /// RomM's hash and EmuWiz's own hash of the file agree.
    HashConfirmed,
    /// Path, size and system agree; contents were not compared.
    PathAndSize,
    /// Path, title and system agree; nothing else was compared.
    PathOnly,
}

/// What RomM says about one library file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RommFile {
    pub igdb: Option<String>,
    pub matched: RommMatch,
    /// RomM's record contradicts EmuWiz, or two records disagree.
    pub conflict: bool,
    pub title: Option<String>,
}

/// RomM evidence for library files, by library file id. Reads the cache only;
/// no network. Records RomM could not tie to a file here are left out.
pub fn romm_files(cache: &IdentityCache, games: &HashMap<PathBuf, i64>) -> HashMap<i64, RommFile> {
    let mut out: HashMap<i64, RommFile> = HashMap::new();
    for record in &cache.records {
        let Some(game) = record
            .archivefs_path
            .as_ref()
            .and_then(|path| games.get(path))
        else {
            continue;
        };
        let matched = match record.verification {
            ExternalVerification::ConfirmedExternal => RommMatch::HashConfirmed,
            ExternalVerification::StrongExternal => RommMatch::PathAndSize,
            ExternalVerification::ProbableExternal => RommMatch::PathOnly,
            ExternalVerification::Ambiguous => RommMatch::PathOnly,
            ExternalVerification::Unmatched | ExternalVerification::Stale => continue,
        };
        let conflict =
            record.verification == ExternalVerification::Ambiguous || !record.conflicts.is_empty();
        let igdb = record
            .metadata_provider_ids
            .iter()
            .find(|id| id.provider == "igdb" && !id.id.trim().is_empty())
            .map(|id| id.id.trim().to_string());
        let file = RommFile {
            igdb,
            matched,
            conflict,
            title: record.title.clone(),
        };
        match out.get_mut(game) {
            None => {
                out.insert(*game, file);
            }
            Some(seen) => {
                // Two records for one file must agree.
                if seen.igdb != file.igdb {
                    seen.conflict = true;
                }
                seen.conflict |= file.conflict;
                seen.matched = seen.matched.min(file.matched);
            }
        }
    }
    out
}

/// A library file, as grouping needs it.
#[derive(Debug, Clone)]
pub struct SystemFile {
    pub id: i64,
    pub platform: Option<String>,
    pub title: String,
    /// Verified against a catalogue (content checked).
    pub verified: bool,
    /// Checked content (sha1) where verified.
    pub content: Vec<String>,
    /// The catalogue game names it was verified as. A verified identity
    /// outranks RomM: systems whose verified names do not match are only a
    /// suggestion to check one game at a time, whatever IGDB id RomM gives.
    pub catalogue_names: Vec<String>,
}

/// One member: a One per Game game, or a file shown on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Entry {
    Work(usize),
    File(i64),
}

/// How a suggestion is backed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// Every member has a file whose content was checked: verified against a
    /// catalogue, or hash-confirmed by RomM.
    Strong,
    /// At least one member was tied to RomM by path only.
    Likely,
    /// Catalogues verified these systems' files under titles that do not
    /// match: a port under another name, or RomM's mistake. Only ever
    /// confirmed one game at a time, never in a batch, and never saved (a
    /// confirmed one is the person's own grouping).
    #[serde(skip)]
    Review,
    /// Put together by the person.
    Manual,
}

impl Tier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Strong => "Strong: every system's file was checked",
            Self::Likely => "Likely: RomM matched at least one file by name or path only",
            Self::Review => {
                "Check: catalogues name these games differently (another title, or a different game)"
            }
            Self::Manual => "Grouped by you",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Member {
    pub entry: Entry,
    pub platform: String,
    /// The file the row shows for this member now.
    pub lead: i64,
    pub title: String,
    /// Its content was checked (catalogue or RomM hash) and RomM knows it.
    pub checked: bool,
    /// A catalogue verified it, whether or not RomM knows it.
    pub verified: bool,
}

/// Why a group's first system is first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preferred {
    /// The person chose it for this game.
    Chosen,
    /// First in the person's order of systems.
    YourOrder,
    /// Neither: a checked member, then by system name. Which system had the
    /// original release is not known (RomM's year is IGDB's one first-release
    /// date for the whole game, the same on every system), so it never
    /// decides.
    Automatic,
}

impl Preferred {
    pub fn label(self) -> &'static str {
        match self {
            Self::Chosen => "your choice for this game",
            Self::YourOrder => "first in your order of systems",
            Self::Automatic => {
                "no order of systems set, so a checked file first, then by system name"
            }
        }
    }
}

/// A confirmed group as it is now.
#[derive(Debug, Clone)]
pub struct Group {
    pub saved: SavedGroup,
    pub title: String,
    /// Preferred first.
    pub members: Vec<Member>,
    pub preferred: Preferred,
    /// Saved members not in the library now (kept, never forgotten).
    pub absent: usize,
}

/// A group the person has not confirmed.
#[derive(Debug, Clone)]
pub struct Suggestion {
    pub igdb: String,
    pub title: String,
    pub tier: Tier,
    pub members: Vec<Member>,
    /// Adds these members to this confirmed group (RomM found more).
    pub extends: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Blocked {
    pub title: String,
    pub reason: &'static str,
    pub platforms: Vec<String>,
}

pub const CONFLICT: &str = "RomM's identification of one of these files conflicts with EmuWiz";
pub const SAME_TITLE: &str = "Different games with the same title (RomM gives different IGDB ids)";
pub const SPLIT_ENTRY: &str = "One system's versions of this game carry different IGDB ids";
pub const AMBIGUOUS: &str =
    "Several unchecked files on one system carry this IGDB id; check them to group them";

/// What the person decided, as saved.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Decisions {
    #[serde(default)]
    pub groups: Vec<SavedGroup>,
    #[serde(default)]
    pub rejections: Vec<Rejection>,
    #[serde(default)]
    pub batches: Vec<Batch>,
    /// Systems in the order the person prefers them (others after).
    #[serde(default)]
    pub preferred_systems: Vec<String>,
    /// Fields a later EmuWiz wrote, kept as they are.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberRef {
    pub platform: String,
    /// The One per Game game, where the member is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkRef>,
    /// Checked contents of its files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub igdb: Option<String>,
    pub title: String,
    /// Added to the group by this batch (so its Undo takes it out again).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedGroup {
    pub id: String,
    pub title: String,
    pub members: Vec<MemberRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub igdb: Option<String>,
    pub tier: Tier,
    /// The person's system for this game.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
    #[serde(default)]
    pub created_at: String,
    /// Fields a later EmuWiz wrote, kept as they are.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// Games the person separated (Ungroup) or a system they said is not this
/// game. Not suggested again while it is saved; never automatic, and
/// reversible: Undo puts the group back as it was, "Suggest again" only
/// forgets the decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejection {
    /// Empty in files from before decisions could be undone.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub igdb: String,
    /// Other IGDB ids the separated group's members had.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_igdbs: Vec<String>,
    /// Empty: no group for this IGDB id. Otherwise only these members are
    /// kept out of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<MemberRef>,
    /// The group as it was before, so Undo restores it exactly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<SavedGroup>,
    /// For a system taken out of a group that still exists: that group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_group: Option<String>,
    /// "Not the same game", said to a suggestion: nothing was grouped, so
    /// Undo only lets the suggestion come back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suggestion: bool,
    #[serde(default)]
    pub created_at: String,
}

impl Rejection {
    fn names(&self, igdb: &str) -> bool {
        self.igdb == igdb || self.other_igdbs.iter().any(|other| other == igdb)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    pub id: String,
    pub created_at: String,
    pub groups: usize,
    pub members_added: usize,
    pub included_likely: bool,
}

/// A title catalogues verified files under on two or more systems.
///
/// Worked out from verified catalogue names alone, so it needs no RomM. Two
/// different games can carry one title, so this is shown for the person to
/// look at: it is never a [`SystemsView::suggestions`] entry, never part of a
/// batch, and only ever grouped one game at a time.
#[derive(Debug, Clone)]
pub struct SameTitle {
    pub members: Vec<SameTitleMember>,
    /// What grouping them would confirm; `None` when there is nothing left
    /// to group (they are grouped already, or sit in several groups).
    pub group: Option<Suggestion>,
    /// RomM gives them different IGDB ids. IGDB often lists a game's version
    /// for another system as a game of its own, so this does not say that
    /// they differ; it is told, for the person to decide with.
    pub romm_differs: bool,
}

#[derive(Debug, Clone)]
pub struct SameTitleMember {
    pub member: Member,
    /// The catalogue names its files were verified as, in full: region,
    /// revision, edition, hack or translation stays readable.
    pub names: Vec<String>,
}

/// Groups, suggestions and what was kept apart.
#[derive(Debug, Clone, Default)]
pub struct SystemsView {
    pub groups: Vec<Group>,
    pub suggestions: Vec<Suggestion>,
    pub blocked: Vec<Blocked>,
    /// Saved choices that could not be applied, and why.
    pub problems: Vec<String>,
    /// What the person separated, newest first, for Undo or Suggest again.
    pub separated: Vec<Separated>,
    by_entry: HashMap<Entry, usize>,
    same_title: Vec<SameTitle>,
    same_title_of: HashMap<Entry, Vec<usize>>,
}

/// An Ungroup or "Not this game" as it applies now.
#[derive(Debug, Clone)]
pub struct Separated {
    /// The saved decision's id; empty for an older EmuWiz's decision.
    pub id: String,
    pub igdb: String,
    pub title: String,
    pub platforms: Vec<String>,
    /// The library entries it keeps apart now.
    pub entries: Vec<Entry>,
    /// Undo can put the group back (else only Suggest again).
    pub can_undo: bool,
    pub created_at: String,
}

impl SystemsView {
    /// The confirmed group a member belongs to.
    pub fn group_of(&self, entry: Entry) -> Option<&Group> {
        self.by_entry.get(&entry).map(|at| &self.groups[*at])
    }

    pub fn group_index(&self, entry: Entry) -> Option<usize> {
        self.by_entry.get(&entry).copied()
    }

    /// The same verified title on other systems, for one game.
    pub fn same_title(&self, entry: Entry) -> impl Iterator<Item = &SameTitle> {
        self.same_title_of
            .get(&entry)
            .into_iter()
            .flatten()
            .map(|at| &self.same_title[*at])
    }

    pub fn count(&self, tier: Tier) -> usize {
        self.suggestions.iter().filter(|s| s.tier == tier).count()
    }
}

/// The member a file belongs to.
pub fn entry_of(index: &EditionIndex, game: i64) -> Entry {
    index
        .work_index(game)
        .map_or(Entry::File(game), Entry::Work)
}

struct Facts {
    platform: String,
    lead: i64,
    title: String,
    igdbs: BTreeSet<String>,
    conflict: bool,
    checked: bool,
    /// Titles of the catalogue entries its files were verified as.
    catalogue: BTreeSet<CatalogueTitle>,
    work: Option<WorkRef>,
    content: Vec<String>,
}

fn facts(
    index: &EditionIndex,
    files: &HashMap<i64, &SystemFile>,
    romm: &HashMap<i64, RommFile>,
) -> BTreeMap<Entry, Facts> {
    let mut out: BTreeMap<Entry, Facts> = BTreeMap::new();
    for file in files.values() {
        let entry = entry_of(index, file.id);
        let (platform, title, lead, work, content) = match entry {
            Entry::Work(at) => {
                let work = &index.works[at];
                let shown = work.shown();
                let lead = shown
                    .first()
                    .map(|edition| work.editions[*edition].first_game())
                    .unwrap_or(file.id);
                let content = work
                    .editions
                    .iter()
                    .flat_map(|edition| edition.content.iter().cloned())
                    .collect();
                (
                    work.platform.clone(),
                    work.title.clone(),
                    lead,
                    work.work_ref.clone(),
                    content,
                )
            }
            Entry::File(id) => match &file.platform {
                Some(platform) => (
                    platform.clone(),
                    file.title.clone(),
                    id,
                    None,
                    file.content.clone(),
                ),
                None => continue,
            },
        };
        let facts = out.entry(entry).or_insert_with(|| Facts {
            platform,
            lead,
            title,
            igdbs: BTreeSet::new(),
            conflict: false,
            checked: false,
            catalogue: BTreeSet::new(),
            work,
            content,
        });
        facts.catalogue.extend(
            file.catalogue_names
                .iter()
                .filter_map(|name| CatalogueTitle::of(name)),
        );
        let verified = match entry {
            Entry::Work(at) => index.works[at]
                .editions
                .iter()
                .flat_map(|edition| &edition.files)
                .any(|f| f.game == file.id && f.evidence == FileEvidence::Verified),
            Entry::File(_) => file.verified,
        } || file.verified;
        let Some(evidence) = romm.get(&file.id) else {
            continue;
        };
        // A conflict counts for the whole member, whether or not this record
        // carries an IGDB id: a known conflict is never suggested around.
        facts.conflict |= evidence.conflict;
        let Some(igdb) = &evidence.igdb else {
            continue;
        };
        facts.igdbs.insert(igdb.clone());
        facts.checked |= verified || evidence.matched == RommMatch::HashConfirmed;
    }
    out
}

/// A catalogue game name, normalised, with its title before any subtitle.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CatalogueTitle {
    /// The whole title ("street fighter ii special champion edition").
    full: String,
    /// The part before a subtitle separator (":", " - ", " ~ "), or the
    /// whole title when there is none ("street fighter ii").
    main: String,
}

impl CatalogueTitle {
    fn of(name: &str) -> Option<Self> {
        // Catalogue tags ("(Europe)", "(1989)(U.S. Gold)") are not the title.
        let mut bare = String::new();
        let mut depth = 0usize;
        for c in name.chars() {
            match c {
                '(' | '[' => depth += 1,
                ')' | ']' => depth = depth.saturating_sub(1),
                c if depth == 0 => bare.push(c),
                _ => {}
            }
        }
        let full = normal_title(&bare);
        if full.is_empty() {
            return None;
        }
        let cut = [":", " - ", " – ", " — ", " ~ "]
            .iter()
            .filter_map(|separator| bare.find(separator))
            .min();
        let main = cut
            .map(|at| normal_title(&bare[..at]))
            .filter(|main| !main.is_empty())
            .unwrap_or_else(|| full.clone());
        Some(Self { full, main })
    }

    fn has_subtitle(&self) -> bool {
        self.main != self.full
    }
}

/// How two verified catalogue titles relate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TitleMatch {
    /// The same title, or the same but for spaces ("Blockout", "Block Out").
    Same,
    /// One is the other plus a subtitle marked as one ("Street Fighter II"
    /// and "Street Fighter II: The World Warrior"). Also how a subtitled
    /// sequel looks ("The Legend of Zelda - Link's Awakening"), so it is
    /// only ever a check, confirmed one game at a time.
    Subtitle,
    /// Neither: a sequel number, a Roman numeral, another word or another
    /// title altogether ("Sonic the Hedgehog 2").
    Differs,
}

fn title_match(a: &CatalogueTitle, b: &CatalogueTitle) -> TitleMatch {
    let joined = |t: &str| t.replace(' ', "");
    if joined(&a.full) == joined(&b.full) {
        TitleMatch::Same
    } else if (a.has_subtitle() && joined(&a.main) == joined(&b.full))
        || (b.has_subtitle() && joined(&b.main) == joined(&a.full))
    {
        TitleMatch::Subtitle
    } else {
        TitleMatch::Differs
    }
}

/// The weakest agreement between any two systems whose files were both
/// verified against catalogues (each pair at its best-matching titles).
/// `Same` when fewer than two systems are verified: nothing disagrees.
fn catalogue_agreement(entries: &[Entry], all: &BTreeMap<Entry, Facts>) -> TitleMatch {
    let verified: Vec<&Facts> = entries
        .iter()
        .filter_map(|e| all.get(e))
        .filter(|f| !f.catalogue.is_empty())
        .collect();
    let mut weakest = TitleMatch::Same;
    for (at, a) in verified.iter().enumerate() {
        for b in &verified[at + 1..] {
            if a.platform == b.platform {
                continue;
            }
            let best = a
                .catalogue
                .iter()
                .flat_map(|x| b.catalogue.iter().map(move |y| title_match(x, y)))
                .min()
                .unwrap_or(TitleMatch::Differs);
            weakest = weakest.max(best);
        }
    }
    weakest
}

fn member_ref(facts: &Facts, igdb: Option<&str>, batch: Option<&str>) -> MemberRef {
    MemberRef {
        platform: facts.platform.clone(),
        work: facts.work.clone(),
        content: facts.content.clone(),
        igdb: igdb.map(str::to_string),
        title: facts.title.clone(),
        batch: batch.map(str::to_string),
    }
}

/// Finds saved members among the library's entries. Made once: a large library
/// has well over 100,000 entries and thousands of members to look for, far too
/// many to go through the entries again for each.
struct Finder<'a> {
    /// By system, kind, catalogue and the catalogue's id for the game.
    work_ids: HashMap<[&'a str; 4], Entry>,
    /// The same, by its name there: compared where either has no id.
    work_roots: HashMap<[&'a str; 4], Vec<(Entry, &'a WorkRef)>>,
    /// By system and checked content.
    content: HashMap<[&'a str; 2], Entry>,
    /// By system and IGDB id; `None` when several entries share it.
    igdb: HashMap<[&'a str; 2], Option<Entry>>,
}

impl<'a> Finder<'a> {
    fn new(all: &'a BTreeMap<Entry, Facts>) -> Self {
        let mut found = Self {
            work_ids: HashMap::new(),
            work_roots: HashMap::new(),
            content: HashMap::new(),
            igdb: HashMap::new(),
        };
        // In the entries' order, so the first one wins everywhere.
        for (entry, facts) in all {
            let platform = facts.platform.as_str();
            if let Some(work) = &facts.work {
                if let Some(id) = &work.root_id {
                    found.work_ids.entry(work_key(work, id)).or_insert(*entry);
                }
                found
                    .work_roots
                    .entry(work_key(work, &work.root))
                    .or_default()
                    .push((*entry, work));
            }
            for content in &facts.content {
                found.content.entry([platform, content]).or_insert(*entry);
            }
            for igdb in &facts.igdbs {
                found
                    .igdb
                    .entry([platform, igdb])
                    .and_modify(|only| *only = None)
                    .or_insert(Some(*entry));
            }
        }
        found
    }

    /// The entry a saved member names now: its One per Game game, else a file
    /// with its checked content, else the one entry on its system with its
    /// IGDB id.
    fn resolve(&self, saved: &MemberRef) -> Option<Entry> {
        if let Some(work) = &saved.work {
            let by_id = work
                .root_id
                .as_ref()
                .and_then(|id| self.work_ids.get(&work_key(work, id)).copied());
            let by_root = self
                .work_roots
                .get(&work_key(work, &work.root))
                .into_iter()
                .flatten()
                .find(|(_, other)| other.same_work(work))
                .map(|(entry, _)| *entry);
            if let Some(entry) = by_id.into_iter().chain(by_root).min() {
                return Some(entry);
            }
        }
        let platform = saved.platform.as_str();
        if let Some(first) = saved.content.first()
            && let Some(entry) = self.content.get(&[platform, first.as_str()])
        {
            return Some(*entry);
        }
        let igdb = saved.igdb.as_ref()?;
        *self.igdb.get(&[platform, igdb.as_str()])?
    }
}

fn work_key<'a>(work: &'a WorkRef, root: &'a str) -> [&'a str; 4] {
    [&work.platform, &work.kind, &work.catalogue, root]
}

fn rejected(rejections: &[Rejection], igdb: &str, entry: Entry, finder: &Finder) -> bool {
    rejections.iter().any(|rejection| {
        rejection.names(igdb)
            && (rejection.members.is_empty()
                || rejection
                    .members
                    .iter()
                    .any(|saved| finder.resolve(saved) == Some(entry)))
    })
}

fn normal_title(title: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for c in title.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            c if depth == 0 && c.is_alphanumeric() => out.extend(c.to_lowercase()),
            _ if depth == 0 && !out.ends_with(' ') && !out.is_empty() => out.push(' '),
            _ => {}
        }
    }
    out.trim().to_string()
}

fn order(members: &mut [Member], saved: Option<&str>, systems: &[String]) -> Preferred {
    let automatic = |a: &Member, b: &Member| {
        b.checked
            .cmp(&a.checked)
            .then(a.platform.cmp(&b.platform))
            .then(a.entry.cmp(&b.entry))
    };
    let rank = |m: &Member| {
        systems
            .iter()
            .position(|s| *s == m.platform)
            .unwrap_or(usize::MAX)
    };
    members.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| automatic(a, b)));
    let your_order = members.first().is_some_and(|m| rank(m) != usize::MAX);
    if let Some(chosen) = saved
        && let Some(at) = members.iter().position(|m| m.platform == chosen)
    {
        members[..=at].rotate_right(1);
        return Preferred::Chosen;
    }
    if your_order {
        Preferred::YourOrder
    } else {
        Preferred::Automatic
    }
}

fn member(entry: Entry, f: &Facts) -> Member {
    Member {
        entry,
        platform: f.platform.clone(),
        lead: f.lead,
        title: f.title.clone(),
        checked: f.checked,
        verified: !f.catalogue.is_empty(),
    }
}

/// Builds the view: confirmed groups as they are now, then suggestions from
/// RomM's IGDB ids that the person has not decided on, then what was kept
/// apart and why.
pub fn build(
    index: &EditionIndex,
    files: &[SystemFile],
    romm: &HashMap<i64, RommFile>,
    decisions: &Decisions,
) -> SystemsView {
    let by_id: HashMap<i64, &SystemFile> = files.iter().map(|f| (f.id, f)).collect();
    let all = facts(index, &by_id, romm);
    let finder = Finder::new(&all);
    let mut view = SystemsView::default();

    // Confirmed groups first: a member stays in the first group naming it.
    let mut taken: HashMap<Entry, usize> = HashMap::new();
    for saved in &decisions.groups {
        let mut members = Vec::new();
        let mut absent = 0;
        for reference in &saved.members {
            match finder.resolve(reference) {
                Some(entry) if !taken.contains_key(&entry) => {
                    members.push(member(entry, &all[&entry]))
                }
                Some(_) => view.problems.push(format!(
                    "{} on {} is in two groups; shown in the first",
                    reference.title, reference.platform
                )),
                None => absent += 1,
            }
        }
        if members.is_empty() {
            view.problems.push(format!(
                "None of the systems grouped as {} are in the library now; the group is kept",
                saved.title
            ));
            continue;
        }
        let preferred = order(
            &mut members,
            saved.preferred.as_deref(),
            &decisions.preferred_systems,
        );
        let at = view.groups.len();
        for m in &members {
            taken.insert(m.entry, at);
        }
        view.groups.push(Group {
            title: saved.title.clone(),
            saved: saved.clone(),
            members,
            preferred,
            absent,
        });
    }
    view.by_entry = taken.clone();

    // Suggestions by IGDB id.
    let mut by_igdb: BTreeMap<&str, Vec<Entry>> = BTreeMap::new();
    for (entry, f) in &all {
        if f.igdbs.len() > 1 {
            view.blocked.push(Blocked {
                title: f.title.clone(),
                reason: SPLIT_ENTRY,
                platforms: vec![f.platform.clone()],
            });
            continue;
        }
        if let Some(igdb) = f.igdbs.first() {
            by_igdb.entry(igdb.as_str()).or_default().push(*entry);
        }
    }
    for (igdb, entries) in &by_igdb {
        let platforms: BTreeSet<&str> = entries.iter().map(|e| all[e].platform.as_str()).collect();
        let in_group: Option<usize> = entries.iter().find_map(|e| taken.get(e).copied());
        if in_group.is_none() && platforms.len() < 2 {
            continue;
        }
        if entries.iter().any(|e| all[e].conflict) {
            if platforms.len() >= 2 && in_group.is_none() {
                view.blocked.push(Blocked {
                    title: all[&entries[0]].title.clone(),
                    reason: CONFLICT,
                    platforms: platforms.iter().map(|p| p.to_string()).collect(),
                });
            }
            continue;
        }
        let (fresh, ambiguous): (Vec<Entry>, Vec<Entry>) = entries
            .iter()
            .copied()
            .filter(|e| !taken.contains_key(e))
            .filter(|e| !rejected(&decisions.rejections, igdb, *e, &finder))
            // Only what a saved group can find again: a member known only by
            // its IGDB id must be the one entry on its system with that id.
            .partition(|e| finder.resolve(&member_ref(&all[e], Some(igdb), None)) == Some(*e));
        if !ambiguous.is_empty() {
            let mut platforms: Vec<String> =
                ambiguous.iter().map(|e| all[e].platform.clone()).collect();
            platforms.dedup();
            view.blocked.push(Blocked {
                title: all[&ambiguous[0]].title.clone(),
                reason: AMBIGUOUS,
                platforms,
            });
        }
        // Verified catalogue identities outrank RomM: where two systems'
        // files were verified under titles that do not match, RomM's shared
        // id is only a suggestion to check, one game at a time.
        let mut compared: Vec<Entry> = fresh.clone();
        if let Some(group) = in_group {
            compared.extend(view.groups[group].members.iter().map(|m| m.entry));
        }
        // Anything short of the same title - a subtitle only (perhaps a
        // subtitled sequel), or another title - is a check, confirmed one
        // game at a time and never in a batch.
        let agreement = catalogue_agreement(&compared, &all);
        let mut members: Vec<Member> = fresh.iter().map(|e| member(*e, &all[e])).collect();
        let checked = |m: &Member| m.checked;
        match in_group {
            // RomM found more systems for a confirmed group.
            Some(group) => {
                let have: BTreeSet<&str> = view.groups[group]
                    .members
                    .iter()
                    .map(|m| m.platform.as_str())
                    .collect();
                members.retain(|m| !have.contains(m.platform.as_str()));
                if members.is_empty() {
                    continue;
                }
                let tier = if agreement != TitleMatch::Same {
                    Tier::Review
                } else if agreement == TitleMatch::Same
                    && members.iter().all(checked)
                    && view.groups[group].members.iter().all(checked)
                {
                    Tier::Strong
                } else {
                    Tier::Likely
                };
                view.suggestions.push(Suggestion {
                    igdb: igdb.to_string(),
                    title: view.groups[group].title.clone(),
                    tier,
                    members,
                    extends: Some(view.groups[group].saved.id.clone()),
                });
            }
            None => {
                let systems: BTreeSet<&str> = members.iter().map(|m| m.platform.as_str()).collect();
                if systems.len() < 2 {
                    continue;
                }
                let tier = if agreement != TitleMatch::Same {
                    Tier::Review
                } else if agreement == TitleMatch::Same && members.iter().all(checked) {
                    Tier::Strong
                } else {
                    Tier::Likely
                };
                order(&mut members, None, &decisions.preferred_systems);
                view.suggestions.push(Suggestion {
                    igdb: igdb.to_string(),
                    title: members[0].title.clone(),
                    tier,
                    members,
                    extends: None,
                });
            }
        }
    }

    let library = (&all, &finder);
    add_same_titles(index, &by_id, library, &taken, decisions, &mut view);

    // Same title, different games: said once, never grouped.
    let mut titles: BTreeMap<String, (BTreeSet<&str>, BTreeSet<String>, String)> = BTreeMap::new();
    for f in all.values() {
        if let Some(igdb) = f.igdbs.first() {
            let key = normal_title(&f.title);
            if key.is_empty() {
                continue;
            }
            let slot = titles
                .entry(key)
                .or_insert_with(|| (BTreeSet::new(), BTreeSet::new(), f.title.clone()));
            slot.0.insert(igdb.as_str());
            slot.1.insert(f.platform.clone());
        }
    }
    for (_, (igdbs, platforms, title)) in titles {
        if igdbs.len() > 1 {
            view.blocked.push(Blocked {
                title,
                reason: SAME_TITLE,
                platforms: platforms.into_iter().collect(),
            });
        }
    }
    view.suggestions
        .sort_by(|a, b| a.tier.cmp(&b.tier).then(a.title.cmp(&b.title)));
    for rejection in decisions.rejections.iter().rev() {
        let members: Vec<&MemberRef> = match &rejection.group {
            Some(group) => group.members.iter().collect(),
            None => rejection.members.iter().collect(),
        };
        let entries: Vec<Entry> = if members.is_empty() {
            // An older decision about a whole IGDB id: every entry with it.
            all.iter()
                .filter(|(_, f)| f.igdbs.iter().any(|igdb| rejection.names(igdb)))
                .map(|(entry, _)| *entry)
                .collect()
        } else {
            members.iter().filter_map(|m| finder.resolve(m)).collect()
        };
        let title = rejection
            .group
            .as_ref()
            .map(|g| g.title.clone())
            .or_else(|| members.first().map(|m| m.title.clone()))
            .or_else(|| entries.first().map(|e| all[e].title.clone()))
            .unwrap_or_else(|| format!("IGDB game {}", rejection.igdb));
        let mut platforms: Vec<String> = members.iter().map(|m| m.platform.clone()).collect();
        if platforms.is_empty() {
            platforms = entries.iter().map(|e| all[e].platform.clone()).collect();
        }
        platforms.sort();
        platforms.dedup();
        view.separated.push(Separated {
            id: rejection.id.clone(),
            igdb: rejection.igdb.clone(),
            title,
            platforms,
            entries,
            can_undo: !rejection.id.is_empty()
                && (rejection.group.is_some()
                    || rejection.from_group.is_some()
                    || rejection.suggestion),
            created_at: rejection.created_at.clone(),
        });
    }
    view
}

/// What a same-title group is remembered by, in place of an IGDB id.
const TITLE_KEY: &str = "title:";

/// Fills in [`SystemsView::same_title`]. Left out: BIOS files, games RomM
/// contradicts EmuWiz about, and what the person said is not the same.
fn add_same_titles(
    index: &EditionIndex,
    files: &HashMap<i64, &SystemFile>,
    (all, finder): (&BTreeMap<Entry, Facts>, &Finder),
    taken: &HashMap<Entry, usize>,
    decisions: &Decisions,
    view: &mut SystemsView,
) {
    let mut by_title: BTreeMap<String, BTreeMap<Entry, BTreeSet<&str>>> = BTreeMap::new();
    for file in files.values() {
        for name in &file.catalogue_names {
            if name.trim_start().starts_with("[BIOS]") {
                continue;
            }
            if let Some(title) = CatalogueTitle::of(name) {
                by_title
                    .entry(title.full.replace(' ', ""))
                    .or_default()
                    .entry(entry_of(index, file.id))
                    .or_default()
                    .insert(name);
            }
        }
    }
    let systems = |entries: &[Entry]| -> usize {
        entries
            .iter()
            .map(|e| all[e].platform.as_str())
            .collect::<BTreeSet<_>>()
            .len()
    };
    for (title, names) in by_title {
        let mut entries: Vec<Entry> = names
            .keys()
            .copied()
            .filter(|e| {
                all.get(e)
                    .is_some_and(|f| !f.conflict && f.igdbs.len() <= 1)
            })
            .collect();
        if systems(&entries) < 2 {
            continue;
        }
        let ids: BTreeSet<&String> = entries.iter().flat_map(|e| &all[e].igdbs).collect();
        let key = format!("{TITLE_KEY}{title}");
        entries.retain(|e| {
            let own = &all[e].igdbs;
            !rejected(&decisions.rejections, &key, *e, finder)
                && !ids
                    .iter()
                    .filter(|id| own.is_empty() || own.contains(**id))
                    .any(|id| rejected(&decisions.rejections, id, *e, finder))
        });
        if systems(&entries) < 2 {
            continue;
        }
        let romm_differs = entries
            .iter()
            .flat_map(|e| &all[e].igdbs)
            .collect::<BTreeSet<_>>()
            .len()
            > 1;
        let groups: BTreeSet<usize> = entries
            .iter()
            .filter_map(|e| taken.get(e).copied())
            .collect();
        let extends = groups.first().map(|at| &view.groups[*at]);
        let fresh: Vec<Entry> = entries
            .iter()
            .copied()
            .filter(|e| !taken.contains_key(e))
            .filter(|e| {
                extends
                    .is_none_or(|group| group.members.iter().all(|m| m.platform != all[e].platform))
            })
            .collect();
        let offered = match groups.len() {
            0 => systems(&fresh) >= 2,
            1 => !fresh.is_empty(),
            _ => false,
        };
        let group = offered.then(|| {
            let mut members: Vec<Member> = fresh.iter().map(|e| member(*e, &all[e])).collect();
            order(&mut members, None, &decisions.preferred_systems);
            Suggestion {
                igdb: key,
                title: extends.map_or_else(|| members[0].title.clone(), |g| g.title.clone()),
                // Confirmed, it is the person's own grouping.
                tier: Tier::Manual,
                members,
                extends: extends.map(|g| g.saved.id.clone()),
            }
        });
        let mut members: Vec<SameTitleMember> = entries
            .iter()
            .map(|e| SameTitleMember {
                member: member(*e, &all[e]),
                names: names[e].iter().map(|name| name.to_string()).collect(),
            })
            .collect();
        members.sort_by(|a, b| (&a.member.platform, &a.names).cmp(&(&b.member.platform, &b.names)));
        let at = view.same_title.len();
        for entry in entries {
            view.same_title_of.entry(entry).or_default().push(at);
        }
        view.same_title.push(SameTitle {
            members,
            group,
            romm_differs,
        });
    }
}

/// The saved form of a suggestion, to confirm it.
fn saved_members(
    suggestion: &Suggestion,
    all: &BTreeMap<Entry, Facts>,
    batch: Option<&str>,
) -> Vec<MemberRef> {
    suggestion
        .members
        .iter()
        .filter_map(|m| all.get(&m.entry))
        .map(|f| {
            // A title is not an IGDB id: only a member's own id is saved.
            let igdb = match suggestion.igdb.starts_with(TITLE_KEY) {
                true => f.igdbs.first().map(String::as_str),
                false => Some(suggestion.igdb.as_str()),
            };
            member_ref(f, igdb, batch)
        })
        .collect()
}

/// The saved form of a member, for a group the person makes or edits.
pub fn member_to_saved(
    entry: Entry,
    index: &EditionIndex,
    files: &[SystemFile],
    romm: &HashMap<i64, RommFile>,
) -> Option<MemberRef> {
    let by_id: HashMap<i64, &SystemFile> = files.iter().map(|f| (f.id, f)).collect();
    let all = facts(index, &by_id, romm);
    let f = all.get(&entry)?;
    Some(member_ref(f, f.igdbs.first().map(String::as_str), None))
}

/// A group to save: a confirmed suggestion, or one the person made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewGroup {
    pub title: String,
    pub igdb: Option<String>,
    pub tier: Tier,
    pub members: Vec<MemberRef>,
    /// Adds the members to this confirmed group instead.
    pub extends: Option<String>,
}

impl NewGroup {
    /// A suggestion as it would be saved.
    pub fn from_suggestion(
        suggestion: &Suggestion,
        index: &EditionIndex,
        files: &[SystemFile],
        romm: &HashMap<i64, RommFile>,
    ) -> Self {
        let by_id: HashMap<i64, &SystemFile> = files.iter().map(|f| (f.id, f)).collect();
        Self::with_facts(suggestion, &facts(index, &by_id, romm))
    }

    /// A same-title group as it would be saved ([`SameTitle::group`]).
    /// Refused when a member could not be found again afterwards: a saved
    /// group must never come back naming another file.
    pub fn from_same_title(
        suggestion: &Suggestion,
        index: &EditionIndex,
        files: &[SystemFile],
        romm: &HashMap<i64, RommFile>,
    ) -> Result<Self, String> {
        let by_id: HashMap<i64, &SystemFile> = files.iter().map(|f| (f.id, f)).collect();
        let all = facts(index, &by_id, romm);
        let finder = Finder::new(&all);
        let new = Self::with_facts(suggestion, &all);
        for (member, saved) in suggestion.members.iter().zip(&new.members) {
            if finder.resolve(saved) != Some(member.entry) {
                return Err(format!(
                    "{} on {} cannot be told apart from another copy there.",
                    member.title, member.platform
                ));
            }
        }
        Ok(new)
    }

    /// Several suggestions as they would be saved. The library's facts are
    /// worked out once for all of them, never once per suggestion: a batch of
    /// hundreds over a large library would otherwise take minutes.
    pub fn from_suggestions(
        suggestions: &[&Suggestion],
        index: &EditionIndex,
        files: &[SystemFile],
        romm: &HashMap<i64, RommFile>,
    ) -> Vec<Self> {
        let by_id: HashMap<i64, &SystemFile> = files.iter().map(|f| (f.id, f)).collect();
        let all = facts(index, &by_id, romm);
        suggestions
            .iter()
            .map(|suggestion| Self::with_facts(suggestion, &all))
            .collect()
    }

    fn with_facts(suggestion: &Suggestion, all: &BTreeMap<Entry, Facts>) -> Self {
        Self {
            title: suggestion.title.clone(),
            igdb: Some(suggestion.igdb.clone()),
            // Confirmed after a check, it is the person's own grouping.
            tier: match suggestion.tier {
                Tier::Review => Tier::Manual,
                tier => tier,
            },
            members: saved_members(suggestion, all, None),
            extends: suggestion.extends.clone(),
        }
    }
}

/// The suggestions a reviewed batch confirms. "Likely" ones only when the
/// person turned that option on; known conflicts are never suggestions.
pub fn batch_candidates(view: &SystemsView, include_likely: bool) -> Vec<&Suggestion> {
    view.suggestions
        .iter()
        .filter(|suggestion| match suggestion.tier {
            Tier::Strong => true,
            Tier::Likely => include_likely,
            Tier::Review | Tier::Manual => false,
        })
        .collect()
}

fn same_member(left: &MemberRef, right: &MemberRef) -> bool {
    left.platform == right.platform
        && match (&left.work, &right.work) {
            (Some(left), Some(right)) => left.same_work(right),
            (None, None) => match (left.content.first(), right.content.first()) {
                (Some(first), _) => right.content.contains(first),
                (None, None) => left.igdb.is_some() && left.igdb == right.igdb,
                (None, Some(_)) => false,
            },
            _ => false,
        }
}

fn find_group<'a>(decisions: &'a mut Decisions, id: &str) -> Result<&'a mut SavedGroup, String> {
    decisions
        .groups
        .iter_mut()
        .find(|group| group.id == id)
        .ok_or_else(|| {
            "This group is no longer saved; it may have been changed in another window.".into()
        })
}

/// Confirms groups. More than one, or `as_batch`, is one batch: one Undo
/// takes all of it out again. Returns the saved choices; the batch, when
/// there is one, is the last in [`Decisions::batches`].
pub fn confirm_at(
    path: &Path,
    groups: &[NewGroup],
    as_batch: bool,
) -> Result<super::preferences::Saved, String> {
    if groups.is_empty() {
        return super::preferences::load_at(path);
    }
    super::preferences::change_systems_at(path, |decisions, generation| {
        let now = crate::database::now_utc_string();
        let batch = (as_batch || groups.len() > 1).then(|| format!("batch-{generation}"));
        let mut added = 0;
        for (at, new) in groups.iter().enumerate() {
            if new.members.len() < 2 && new.extends.is_none() {
                return Err(format!(
                    "{} needs at least two systems to group.",
                    new.title
                ));
            }
            let members: Vec<MemberRef> = new
                .members
                .iter()
                .cloned()
                .map(|mut member| {
                    member.batch = batch.clone();
                    member
                })
                .collect();
            // A member stays in one group only.
            if let Some(clash) = members.iter().find(|member| {
                decisions
                    .groups
                    .iter()
                    .flat_map(|group| &group.members)
                    .any(|saved| same_member(saved, member))
            }) {
                return Err(format!(
                    "{} on {} is already in a group.",
                    clash.title, clash.platform
                ));
            }
            added += members.len();
            match &new.extends {
                Some(id) => find_group(decisions, id)?.members.extend(members),
                None => decisions.groups.push(SavedGroup {
                    id: format!("group-{generation}-{at}"),
                    title: new.title.clone(),
                    members,
                    igdb: new.igdb.clone(),
                    tier: new.tier,
                    preferred: None,
                    batch: batch.clone(),
                    created_at: now.clone(),
                    other: Default::default(),
                }),
            }
        }
        if let Some(id) = batch {
            decisions.batches.push(Batch {
                id,
                created_at: now,
                groups: groups.len(),
                members_added: added,
                included_likely: groups.iter().any(|group| group.tier == Tier::Likely),
            });
        }
        Ok(())
    })
}

/// Ungroups a game: its systems show separately again, and are not
/// suggested as one game again until the person undoes it or asks for
/// suggestions again ([`undo_separation_at`], [`suggest_again_at`]).
pub fn ungroup_at(path: &Path, group: &str) -> Result<super::preferences::Saved, String> {
    super::preferences::change_systems_at(path, |decisions, generation| {
        let removed = find_group(decisions, group)?.clone();
        decisions.groups.retain(|saved| saved.id != group);
        let mut igdbs: Vec<String> = removed
            .igdb
            .iter()
            .cloned()
            .chain(removed.members.iter().filter_map(|m| m.igdb.clone()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if let Some(first) = removed.igdb.clone() {
            igdbs.retain(|igdb| *igdb != first);
            igdbs.insert(0, first);
        }
        let Some((igdb, others)) = igdbs.split_first() else {
            // A group without an id is never suggested again by itself.
            return Ok(());
        };
        decisions.rejections.push(Rejection {
            id: format!("separated-{generation}"),
            igdb: igdb.clone(),
            other_igdbs: others.to_vec(),
            members: Vec::new(),
            group: Some(removed),
            from_group: None,
            suggestion: false,
            created_at: crate::database::now_utc_string(),
        });
        Ok(())
    })
}

/// "Not the same game", said to a suggestion before grouping anything: its
/// systems are not suggested as this game again (through restarts and RomM
/// refreshes) until the person undoes it or asks for suggestions again. For
/// an addition to a confirmed group, only the offered systems are kept out;
/// the group is untouched.
pub fn reject_at(path: &Path, suggestion: &NewGroup) -> Result<super::preferences::Saved, String> {
    let igdb = suggestion
        .igdb
        .clone()
        .ok_or("This suggestion has no IGDB id to remember.")?;
    if suggestion.members.is_empty() {
        return Err("This suggestion has no systems.".into());
    }
    super::preferences::change_systems_at(path, |decisions, generation| {
        decisions.rejections.push(Rejection {
            id: format!("rejected-{generation}"),
            igdb: igdb.clone(),
            // A same-title decision also holds for the members' own ids.
            other_igdbs: suggestion
                .members
                .iter()
                .filter_map(|m| m.igdb.clone())
                .filter(|other| *other != igdb)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            members: suggestion.members.clone(),
            group: None,
            from_group: None,
            suggestion: true,
            created_at: crate::database::now_utc_string(),
        });
        Ok(())
    })
}

/// Takes one system out of a group; it is not suggested for that game again
/// until the person undoes it or asks for suggestions again. A group left
/// with one system is ungrouped (and Undo brings it back whole).
pub fn remove_member_at(
    path: &Path,
    group: &str,
    member: &MemberRef,
) -> Result<super::preferences::Saved, String> {
    super::preferences::change_systems_at(path, |decisions, generation| {
        let saved = find_group(decisions, group)?;
        let before = saved.clone();
        saved.members.retain(|m| !same_member(m, member));
        if saved.members.len() == before.members.len() {
            return Err(format!(
                "{} on {} is not in this group.",
                member.title, member.platform
            ));
        }
        let igdb = saved.igdb.clone().or_else(|| member.igdb.clone());
        let dissolved = saved.members.len() < 2;
        if dissolved {
            decisions.groups.retain(|g| g.id != group);
        }
        if let Some(igdb) = igdb {
            decisions.rejections.push(Rejection {
                id: format!("separated-{generation}"),
                igdb,
                other_igdbs: Vec::new(),
                members: vec![MemberRef {
                    batch: None,
                    ..member.clone()
                }],
                group: dissolved.then_some(before),
                from_group: (!dissolved).then(|| group.to_string()),
                suggestion: false,
                created_at: crate::database::now_utc_string(),
            });
        }
        Ok(())
    })
}

/// Undoes an Ungroup or a "Not this game": the group, or the system in it,
/// is back as it was, and the decision is forgotten. Refused when one of
/// its systems has been put in another group since.
pub fn undo_separation_at(path: &Path, id: &str) -> Result<super::preferences::Saved, String> {
    super::preferences::change_systems_at(path, |decisions, _| {
        let at = decisions
            .rejections
            .iter()
            .position(|r| !id.is_empty() && r.id == id)
            .ok_or("This decision is no longer saved; it may have been undone already.")?;
        let rejection = decisions.rejections[at].clone();
        let clash = |decisions: &Decisions, members: &[MemberRef]| {
            members
                .iter()
                .find(|member| {
                    decisions
                        .groups
                        .iter()
                        .flat_map(|group| &group.members)
                        .any(|saved| same_member(saved, member))
                })
                .map(|member| {
                    format!(
                        "{} on {} is in another group now.",
                        member.title, member.platform
                    )
                })
        };
        match (&rejection.group, &rejection.from_group) {
            (Some(group), _) => {
                if decisions.groups.iter().any(|g| g.id == group.id) {
                    return Err("This group is already back.".into());
                }
                if let Some(why) = clash(decisions, &group.members) {
                    return Err(why);
                }
                decisions.groups.push(group.clone());
            }
            (None, Some(from)) => {
                if let Some(why) = clash(decisions, &rejection.members) {
                    return Err(why);
                }
                find_group(decisions, from)?
                    .members
                    .extend(rejection.members.iter().cloned());
            }
            // Nothing was grouped: Undo lets the suggestion come back.
            (None, None) if rejection.suggestion => {}
            (None, None) => {
                return Err(
                    "This decision was saved by an older EmuWiz; use Suggest again.".into(),
                );
            }
        }
        decisions.rejections.remove(at);
        Ok(())
    })
}

/// Forgets an Ungroup or a "Not this game" without grouping anything: the
/// games can be suggested as one game again. `id` empty forgets the
/// decisions an older EmuWiz saved for this IGDB id.
pub fn suggest_again_at(
    path: &Path,
    id: &str,
    igdb: &str,
) -> Result<super::preferences::Saved, String> {
    super::preferences::change_systems_at(path, |decisions, _| {
        let before = decisions.rejections.len();
        decisions.rejections.retain(|r| {
            if id.is_empty() {
                !(r.id.is_empty() && r.names(igdb))
            } else {
                r.id != id
            }
        });
        if decisions.rejections.len() == before {
            return Err("This decision is no longer saved.".into());
        }
        Ok(())
    })
}

/// Undoes a batch: its groups and the members it added to other groups go.
/// Changes the person made since (a preferred system, members added by
/// hand) stay; a group left with one system goes.
pub fn undo_batch_at(path: &Path, batch: &str) -> Result<super::preferences::Saved, String> {
    super::preferences::change_systems_at(path, |decisions, _| {
        if !decisions.batches.iter().any(|b| b.id == batch) {
            return Err("This batch is no longer saved; it may have been undone already.".into());
        }
        for group in &mut decisions.groups {
            group
                .members
                .retain(|member| member.batch.as_deref() != Some(batch));
        }
        decisions.groups.retain(|group| group.members.len() >= 2);
        decisions.batches.retain(|b| b.id != batch);
        Ok(())
    })
}

/// The person's system for one game; `None` goes back to the usual order.
pub fn set_preferred_at(
    path: &Path,
    group: &str,
    platform: Option<&str>,
) -> Result<super::preferences::Saved, String> {
    super::preferences::change_systems_at(path, |decisions, _| {
        let saved = find_group(decisions, group)?;
        if let Some(platform) = platform
            && !saved.members.iter().any(|m| m.platform == platform)
        {
            return Err(format!("{platform} is not one of this game's systems."));
        }
        saved.preferred = platform.map(str::to_string);
        Ok(())
    })
}

/// The person's order of systems, for every game without its own choice.
pub fn set_system_order_at(
    path: &Path,
    systems: &[String],
) -> Result<super::preferences::Saved, String> {
    super::preferences::change_systems_at(path, |decisions, _| {
        let mut seen = BTreeSet::new();
        decisions.preferred_systems = systems
            .iter()
            .filter(|system| seen.insert(system.as_str()))
            .cloned()
            .collect();
        Ok(())
    })
}

#[cfg(test)]
#[path = "systems_tests.rs"]
mod tests;

//! One per Game: which library files are editions of the same game, and
//! which edition to show first.
//!
//! Read-only. Grouping never renames, moves or removes a file, writes no
//! identity, and is never input to a duplicate or repair decision.
//!
//! # What may group two files
//!
//! * **Catalogue families.** The file is verified against a catalogue entry,
//!   and that catalogue itself links the entries (parent/clone). Verifying a
//!   file says what the file *is*; the link says which releases the catalogue
//!   considers the same game. They are separate facts and are shown apart.
//! * **Arcade families.** MAME's own parent/clone data for an audited set. The
//!   audit says the set is complete, not that its contents are verified.
//! * **Suggested groups.** Names only. Off unless asked for, always labelled,
//!   never saved, and never able to change the choice in a catalogue family.
//!
//! Anything ambiguous stays on its own.

pub mod arcade;
pub mod load;
pub(crate) mod names;
pub mod preferences;
pub mod systems;
pub mod tokens;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::dat::dependency::graph::DependencyGraph;
use crate::dat::model::DatGameEntry;
use crate::playing_library::one_per_game::{
    Candidate, Criterion, Election, ElectionPreferences, Playability, elect, language_rank,
};
use crate::playing_library::resolve_family_root;
use tokens::{DiscToken, EditionClass, EditionTokens, edition_tokens};

/// One catalogue entry a file is verified against, from current evidence.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VerifiedEntry {
    pub source_id: String,
    pub game_name: String,
    pub rom_name: Option<String>,
    /// The checked content of the file.
    pub sha1: Option<String>,
}

/// An audited arcade set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArcadeSetFile {
    pub set_name: String,
    pub complete: bool,
    /// Whether the catalogue audit found every set it depends on. `None`:
    /// it could not tell.
    pub dependencies: Option<bool>,
}

/// One library file, as the library already knows it.
#[derive(Debug, Clone)]
pub struct GameInput {
    pub id: i64,
    /// File name without its extension.
    pub file_stem: String,
    /// Orders copies of one edition; nothing else.
    pub path: std::path::PathBuf,
    pub platform: Option<String>,
    /// Its file is not there now: a record, not a copy.
    pub missing: bool,
    /// Only with `missing`: its storage is away or not confirmed, so the file
    /// is not known to be gone.
    pub unavailable: bool,
    pub size: Option<u64>,
    /// In a mounted archive or remote folder, as the duplicate check sees it.
    /// Such a copy is never shown before another copy of the same part.
    pub virtual_path: bool,
    pub verified: Vec<VerifiedEntry>,
    /// Serials and product codes read from the file's own content and still
    /// current, from [`crate::game_identity_view::GameIdentityView`]. Empty
    /// when none is known, or when the file's own evidence disagrees.
    pub verified_serials: Vec<String>,
    /// Revision, disc and region facts read from the file's own content
    /// ([`crate::game_identity_view::GameIdentityView::release_qualifiers`]).
    /// Files with one serial but different qualifiers are different editions.
    pub release_qualifiers: Vec<String>,
}

/// The parts of a catalogue that grouping needs.
#[derive(Debug, Clone, Default)]
pub struct Catalogue {
    /// The catalogue's own name, not the local source id.
    pub name: String,
    entries: Vec<CatalogueEntry>,
    by_name: HashMap<String, Option<usize>>,
    /// Discs each edition has, by edition key.
    disc_totals: HashMap<String, u32>,
}

#[derive(Debug, Clone)]
struct CatalogueEntry {
    name: String,
    id: Option<String>,
    root: usize,
    bad_dump: bool,
}

impl Catalogue {
    pub fn from_games(name: String, games: &[DatGameEntry]) -> Self {
        let graph = DependencyGraph::build(games);
        let mut by_name: HashMap<String, Option<usize>> = HashMap::with_capacity(games.len());
        let mut disc_totals: HashMap<String, u32> = HashMap::new();
        let mut entries = Vec::with_capacity(games.len());
        for (index, game) in games.iter().enumerate() {
            by_name
                .entry(game.name.clone())
                .and_modify(|slot| *slot = None)
                .or_insert(Some(index));
            let tokens = edition_tokens(&game.name);
            if let Some(disc) = &tokens.disc {
                let total = disc_totals.entry(tokens.edition_key).or_default();
                *total = (*total).max(disc.number);
            }
            entries.push(CatalogueEntry {
                name: game.name.clone(),
                id: game.id.clone(),
                root: resolve_family_root(&graph, index),
                bad_dump: game.roms.iter().any(|rom| {
                    rom.status.as_deref().map(str::trim).is_some_and(|status| {
                        !status.is_empty()
                            && !status.eq_ignore_ascii_case("good")
                            && !status.eq_ignore_ascii_case("verified")
                    })
                }),
            });
        }
        Self {
            name,
            entries,
            by_name,
            disc_totals,
        }
    }

    /// Whether it links any releases at all.
    fn links(&self) -> bool {
        self.entries
            .iter()
            .enumerate()
            .any(|(at, entry)| entry.root != at)
    }
}

/// MAME's own facts about one set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArcadeSet {
    pub description: Option<String>,
    pub manufacturer: Option<String>,
    pub clone_of: Option<String>,
    /// BIOS and device sets are never games.
    pub is_game: bool,
    pub mame_version: String,
    /// Digest of the sorted member checksums.
    pub content: Option<String>,
}

/// Everything grouping reads besides the files themselves.
#[derive(Debug, Clone, Default)]
pub struct Evidence {
    pub catalogues: HashMap<String, Catalogue>,
    pub arcade_files: HashMap<i64, ArcadeSetFile>,
    pub arcade_sets: HashMap<String, ArcadeSet>,
    /// The installed MAME's version, and what it needs for each file, where a
    /// launch of that file would look. Absent when no MAME is set up or it could
    /// not be asked.
    pub installed_mame: Option<String>,
    pub arcade_checks: HashMap<i64, arcade::ArcadeCheck>,
    /// Installed catalogues by system, to suggest links for files whose name
    /// is an entry's name. `None` until asked for.
    pub name_catalogues: Option<HashMap<String, Vec<Catalogue>>>,
    /// Problems worth telling the user: a catalogue that could not be read.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Options {
    pub suggested: bool,
    pub election: ElectionPreferences,
}

/// What ties the editions of one game together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum WorkKind {
    /// A catalogue's parent/clone links between verified files.
    Catalogue,
    /// MAME parent/clone data between audited sets.
    Arcade,
    /// Files no catalogue placed that read the same serial from their own
    /// content: one release. Contents not compared.
    SameSerial,
    /// Similar names only.
    Suggested,
}

impl WorkKind {
    /// Groups whose choice holds only until EmuWiz closes: they have no
    /// catalogue reference to save a choice against.
    pub fn session_choice_only(self) -> bool {
        matches!(self, Self::Suggested | Self::SameSerial)
    }
}

/// How EmuWiz knows what one file is. Never added into one "verified" total.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FileEvidence {
    /// Content verified against a catalogue.
    Verified,
    /// The arcade set's files are all there; contents are not verified.
    ArcadeSet,
    /// The same serial read from this file's own content as from another
    /// file. Says they are one release; contents not compared.
    SameSerial,
    /// Grouped by name only.
    SuggestedName,
    /// Same name as another file. Contents not compared.
    SuspectedCopy,
    /// Same name and size as another file. Still not proof: contents not
    /// compared.
    SameNameAndSize,
}

/// Why a file is shown on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Alone {
    OnlyEdition,
    NoPlatform,
    NotVerified,
    /// Verified, but the catalogue publishes no links (or cannot be read).
    NoLinks,
    /// Verified against more than one catalogue that links games.
    SeveralCatalogues,
    ArcadeNotAudited,
    ArcadeNotAGame,
    /// The name matches more than one game.
    Ambiguous,
    /// The name does not say enough to suggest a group.
    UnclearName,
}

impl Alone {
    pub fn label(self) -> &'static str {
        match self {
            Self::OnlyEdition => "Only edition in your library",
            Self::NoPlatform => "No system set",
            Self::NotVerified => "Not verified against a catalogue",
            Self::NoLinks => "Its catalogue does not link releases of a game",
            Self::SeveralCatalogues => "Verified by several catalogues that link games differently",
            Self::ArcadeNotAudited => "Arcade set not audited",
            Self::ArcadeNotAGame => "BIOS, device or other non-game set",
            Self::Ambiguous => "The name matches more than one game",
            Self::UnclearName => "The name does not say enough",
        }
    }
}

/// Identifies a game across restarts.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct WorkRef {
    pub platform: String,
    /// `catalogue` or `mame`.
    pub kind: String,
    /// The catalogue's name; "MAME" for arcade.
    pub catalogue: String,
    pub root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_id: Option<String>,
}

impl WorkRef {
    /// The same game: same system and catalogue, and the catalogue's own id
    /// for it (its name only where the catalogue publishes no id).
    pub fn same_work(&self, other: &Self) -> bool {
        self.platform == other.platform
            && self.kind == other.kind
            && self.catalogue == other.catalogue
            && match (&self.root_id, &other.root_id) {
                (Some(left), Some(right)) => left == right,
                _ => self.root == other.root,
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditionFile {
    pub game: i64,
    pub evidence: FileEvidence,
    /// Which part of the edition this file is. Files with the same part are
    /// copies of each other.
    pub part: String,
    pub disc: Option<DiscToken>,
    /// Not there now; `unavailable` when it is not known to be gone.
    pub missing: bool,
    pub unavailable: bool,
}

#[derive(Debug, Clone)]
pub struct Edition {
    pub name: String,
    pub tokens: EditionTokens,
    /// Discs in order; copies of one part next to each other.
    pub files: Vec<EditionFile>,
    pub playability: Playability,
    /// Two different files claim the same disc.
    pub duplicate_disc: bool,
    /// The catalogue's main release.
    pub is_parent: bool,
    pub evidence: FileEvidence,
    pub bad_dump: bool,
    /// What the files must still contain for a saved choice to apply.
    pub content: Vec<String>,
    /// Can win. False for a suggested edition in a catalogue family.
    electable: bool,
}

impl Edition {
    pub fn first_game(&self) -> i64 {
        self.files[0].game
    }

    /// Checked files beyond one per part. Copies by name are not counted: their
    /// contents were not compared.
    pub fn checked_copies(&self) -> usize {
        let checked = || {
            self.files
                .iter()
                .filter(|file| file.evidence <= FileEvidence::ArcadeSet && !file.missing)
        };
        let parts: BTreeSet<&str> = checked().map(|file| file.part.as_str()).collect();
        checked().count() - parts.len()
    }
}

#[derive(Debug, Clone)]
pub struct Work {
    pub kind: WorkKind,
    pub platform: String,
    pub title: String,
    /// `None` for a suggested group: its choices are never saved.
    pub work_ref: Option<WorkRef>,
    pub editions: Vec<Edition>,
    pub election: Election,
    /// A choice the user made, by edition position.
    pub chosen: Option<usize>,
    /// A same-serial group with a file whose revision was not read from its
    /// content: a serial alone never proves one revision, so each such file
    /// is its own version and the group says the revision is not verified.
    pub revision_unverified: bool,
    /// A same-serial group with a file no catalogue checked: nothing says
    /// whether its release is complete. False when every file was checked
    /// against a catalogue entry, which is the evidence.
    pub completeness_unknown: bool,
}

impl Work {
    /// The editions shown as rows: the choice, the winner, or every tied one.
    pub fn shown(&self) -> Vec<usize> {
        match self.chosen {
            Some(chosen) => vec![chosen],
            None => self.election.winners.clone(),
        }
    }

    pub fn is_tie(&self) -> bool {
        self.chosen.is_none() && self.election.winners.len() > 1
    }

    pub fn file_count(&self) -> usize {
        self.editions
            .iter()
            .map(|edition| edition.files.len())
            .sum()
    }

    /// Records of files that are no longer there.
    pub fn missing_count(&self) -> usize {
        self.files()
            .filter(|file| file.missing && !file.unavailable)
            .count()
    }

    /// Files on storage that is away or not confirmed.
    pub fn unavailable_count(&self) -> usize {
        self.files().filter(|file| file.unavailable).count()
    }

    /// Files that are there.
    pub fn here_count(&self) -> usize {
        self.files().filter(|file| !file.missing).count()
    }

    fn files(&self) -> impl Iterator<Item = &EditionFile> {
        self.editions.iter().flat_map(|edition| &edition.files)
    }

    /// Versions with at least one file that is there.
    pub fn available_editions(&self) -> usize {
        self.editions
            .iter()
            .filter(|edition| edition.files.iter().any(|file| !file.missing))
            .count()
    }

    /// Files that are in the group by name only.
    pub fn by_name(&self) -> usize {
        self.editions
            .iter()
            .flat_map(|edition| &edition.files)
            .filter(|file| file.evidence >= FileEvidence::SuggestedName)
            .count()
    }

    pub fn edition_of(&self, game: i64) -> Option<usize> {
        self.editions
            .iter()
            .position(|edition| edition.files.iter().any(|file| file.game == game))
    }

    /// One sentence: why this version is shown first.
    pub fn reason(&self) -> String {
        if self.chosen.is_some() {
            return "You chose this version.".into();
        }
        if self.editions.len() == 1 {
            return "The only edition in your library.".into();
        }
        if self.is_tie() {
            return "Nothing separates these versions, so all of them are shown.".into();
        }
        let Some(criterion) = self.election.decided_by else {
            return if self.by_name() > 0 {
                "Shown first because it is the only version verified against its catalogue; the others are grouped by name.".into()
            } else {
                String::new()
            };
        };
        let winner = &self.editions[self.election.winners[0]];
        match criterion {
            Criterion::Playable => {
                "Shown first because the other versions have missing, different or unchecked files, or do not run.".into()
            }
            Criterion::DumpQuality => {
                "Shown first because the other versions are marked as bad or uncertain copies."
                    .into()
            }
            Criterion::EnglishTranslation => {
                "Shown first because you prefer a verified English translation when there is no official English release.".into()
            }
            Criterion::Official => format!(
                "Shown first because it is the preferred kind of release: {}.",
                winner.tokens.class.label().to_lowercase()
            ),
            Criterion::Language if winner.tokens.states_language("en") => {
                "Shown first because it is in English.".into()
            }
            Criterion::Language if winner.tokens.usually_english() => {
                "Shown first because of its region. Its language is not stated.".into()
            }
            Criterion::Language => "Shown first because of its language.".into(),
            Criterion::ReRelease => {
                "Shown first because it is the original release, not a re-release or alternate."
                    .into()
            }
            Criterion::Region => match winner.tokens.regions.first() {
                Some(region) => format!("Shown first because of its region: {region}."),
                None => "Shown first because of its region.".into(),
            },
            Criterion::Revision => "Shown first because it is the newest revision.".into(),
            Criterion::Parent => {
                "Shown first because the catalogue lists it as the main release.".into()
            }
        }
    }

    /// One line: why this edition is not the one shown first.
    pub fn not_chosen(&self, edition: usize) -> Option<&'static str> {
        if self.shown().contains(&edition) {
            return None;
        }
        if !self.editions[edition].electable {
            return Some("Not shown first: grouped by name only");
        }
        if self.chosen.is_some() && self.election.winners.contains(&edition) {
            return Some("Automatic choice; you chose another version");
        }
        Some(match self.election.ruled_out_by[edition]? {
            Criterion::Playable
                if self.editions[edition].playability == Playability::DoesNotRun =>
            {
                "Not shown first: the installed MAME does not run it"
            }
            Criterion::Playable if self.editions[edition].playability == Playability::Uncertain => {
                "Not shown first: files differ from what the installed MAME expects, or were not checked"
            }
            Criterion::Playable => "Not shown first: files are missing or not available",
            Criterion::DumpQuality => "Not shown first: marked as a bad or uncertain copy",
            Criterion::EnglishTranslation => {
                "Not shown first: you prefer a verified English translation"
            }
            Criterion::Official => match self.editions[edition].tokens.class {
                EditionClass::Official => "Not shown first: another kind of release is preferred",
                EditionClass::Unlicensed => "Not shown first: unlicensed release",
                EditionClass::PreRelease => "Not shown first: pre-release",
                EditionClass::Translation => "Not shown first: fan translation",
                EditionClass::Hack => "Not shown first: hack or modified copy",
                EditionClass::Pirate => "Not shown first: pirate release",
                EditionClass::Extras => "Not shown first: extras, not the game itself",
            },
            Criterion::Language if language_rank(&self.editions[edition].tokens) == 1 => {
                "Not shown first: language not stated"
            }
            Criterion::Language => "Not shown first: another language",
            Criterion::ReRelease => "Not shown first: re-release or alternate",
            Criterion::Region => "Not shown first: a preferred region is available",
            Criterion::Revision => "Not shown first: a newer revision is available",
            Criterion::Parent => "Not shown first: not the catalogue's main release",
        })
    }
}

/// The language an edition states, in words. An unstated language is always
/// called unstated.
pub fn language_text(tokens: &EditionTokens) -> String {
    if let Some(language) = &tokens.translation_language
        && tokens.class == EditionClass::Translation
    {
        return format!("Translated ({language})");
    }
    if tokens.languages.is_empty() {
        "Language not stated".into()
    } else {
        tokens.languages.join(", ")
    }
}

/// Counts for one system. The file counts add up to `files`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemCounts {
    pub files: usize,
    /// Rows One per Game shows.
    pub rows: usize,
    pub catalogue_families: usize,
    pub arcade_families: usize,
    pub suggested_groups: usize,
    pub same_serial_groups: usize,
    pub ties: usize,
    /// Files grouped with another file, by how EmuWiz knows them.
    pub grouped: BTreeMap<FileEvidence, usize>,
    /// Records of files that are no longer there, included in `files`.
    pub missing: usize,
    /// Files on storage that is away or not confirmed, included in `files`.
    pub unavailable: usize,
    /// Files on their own, by reason.
    pub alone: BTreeMap<Alone, usize>,
}

#[derive(Debug, Clone, Default)]
pub struct EditionIndex {
    pub works: Vec<Work>,
    by_game: HashMap<i64, usize>,
    /// Checked contents of files whose game has no other linked version here.
    single_content: BTreeSet<String>,
    alone: HashMap<i64, Alone>,
    pub systems: BTreeMap<String, SystemCounts>,
    /// Saved choices that do not apply now, and why.
    pub pin_problems: Vec<preferences::PinProblem>,
    /// Saved choices whose catalogue entry was renamed; content is unchanged.
    pub renamed_pins: Vec<String>,
}

pub const NO_PLATFORM: &str = "No system";

impl EditionIndex {
    pub fn work(&self, game: i64) -> Option<&Work> {
        self.by_game.get(&game).map(|index| &self.works[*index])
    }

    pub fn work_index(&self, game: i64) -> Option<usize> {
        self.by_game.get(&game).copied()
    }

    pub fn alone_reason(&self, game: i64) -> Option<Alone> {
        self.alone.get(&game).copied()
    }

    /// Recounts after a choice changed which rows are shown.
    pub fn recount(&mut self) {
        for counts in self.systems.values_mut() {
            *counts = SystemCounts {
                files: counts.files,
                missing: counts.missing,
                unavailable: counts.unavailable,
                alone: std::mem::take(&mut counts.alone),
                ..SystemCounts::default()
            };
            counts.rows = counts.alone.values().sum();
        }
        for work in &self.works {
            let counts = self.systems.entry(work.platform.clone()).or_default();
            counts.rows += work.shown().len();
            counts.ties += usize::from(work.is_tie());
            match work.kind {
                WorkKind::Catalogue => counts.catalogue_families += 1,
                WorkKind::Arcade => counts.arcade_families += 1,
                WorkKind::Suggested => counts.suggested_groups += 1,
                WorkKind::SameSerial => counts.same_serial_groups += 1,
            }
            for file in work.editions.iter().flat_map(|edition| &edition.files) {
                *counts.grouped.entry(file.evidence).or_default() += 1;
            }
        }
    }
}

/// A file placed in an edition of a work, before editions are assembled.
struct Placed<'a> {
    input: &'a GameInput,
    edition: String,
    display: String,
    part: String,
    tokens: EditionTokens,
    evidence: FileEvidence,
    complete: bool,
    /// What the installed emulator says; `None` when it was not asked.
    runs: Option<Playability>,
    disc_total: Option<u32>,
    is_parent: bool,
    bad_dump: bool,
    content: Option<String>,
}

struct Draft<'a> {
    kind: WorkKind,
    platform: String,
    title: String,
    work_ref: Option<WorkRef>,
    placed: Vec<Placed<'a>>,
    /// Why its only file is shown on its own, when nothing joins it.
    alone: Alone,
    /// See [`Work::revision_unverified`].
    revision_unverified: bool,
    /// See [`Work::completeness_unknown`].
    completeness_unknown: bool,
}

/// Systems whose names are never used to suggest a group.
pub fn no_suggestions(platform: &str) -> bool {
    // Arcade sets are grouped by MAME data only. ZX Spectrum name grouping
    // waits for catalogue identification (owner decision 2026-11-28).
    platform.eq_ignore_ascii_case("arcade") || platform.eq_ignore_ascii_case("zx spectrum")
}

/// The edition name without its extra disc-only spacing, for comparison.
fn fold(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Groups the library. Pure: no file, database or network access.
pub fn build_index(
    games: &[GameInput],
    evidence: &Evidence,
    options: Options,
    pins: &[preferences::Pin],
) -> EditionIndex {
    let mut index = EditionIndex::default();
    let mut drafts: BTreeMap<String, Draft<'_>> = BTreeMap::new();
    let mut unplaced: Vec<(&GameInput, Alone)> = Vec::new();
    for game in games {
        let system = game.platform.as_deref().unwrap_or(NO_PLATFORM);
        let counts = index.systems.entry(system.to_string()).or_default();
        counts.files += 1;
        counts.missing += usize::from(game.missing && !game.unavailable);
        counts.unavailable += usize::from(game.unavailable);
        let Some(platform) = game.platform.as_deref() else {
            unplaced.push((game, Alone::NoPlatform));
            continue;
        };
        if platform.eq_ignore_ascii_case("arcade") {
            match place_arcade(game, platform, evidence, &mut drafts) {
                Ok(()) => {}
                Err(reason) => unplaced.push((game, reason)),
            }
            continue;
        }
        match place_verified(game, platform, evidence, &mut drafts) {
            Ok(()) => {}
            Err(reason) => unplaced.push((game, reason)),
        }
    }
    // A serial read from the content is stronger than a name, and the name
    // pass consumes the files it is given: group by serial first.
    unplaced = place_same_serial(unplaced, &mut drafts);
    if options.suggested {
        unplaced = place_suggested(unplaced, evidence, &mut drafts);
    } else {
        // The discs of one game are one game whatever the Suggested switch
        // says: files that name their disc ("(Disc 1)", "(Disc 2)") and the
        // same title are shown as one card with their discs in order. Only
        // files that name a disc are taken; every other unverified file stays
        // on its own.
        unplaced = place_disc_sets(unplaced, &mut drafts);
    }
    for (game, reason) in unplaced {
        let system = game.platform.as_deref().unwrap_or(NO_PLATFORM);
        index.alone.insert(game.id, reason);
        *index
            .systems
            .entry(system.to_string())
            .or_default()
            .alone
            .entry(reason)
            .or_default() += 1;
    }
    for mut draft in drafts.into_values() {
        // A group the catalogue alone would not make is a suggestion.
        if draft.kind == WorkKind::Catalogue
            && draft.placed.len() > 1
            && draft
                .placed
                .iter()
                .filter(|placed| placed.evidence == FileEvidence::Verified)
                .count()
                < 2
        {
            draft.kind = WorkKind::Suggested;
            draft.work_ref = None;
        }
        if draft.kind != WorkKind::Arcade && (draft.work_ref.is_none() || draft.placed.len() == 1) {
            index.single_content.extend(
                draft
                    .placed
                    .iter()
                    .filter_map(|placed| placed.content.clone()),
            );
        }
        if draft.placed.len() == 1 {
            let game = draft.placed[0].input;
            let reason = draft.alone;
            index.alone.insert(game.id, reason);
            *index
                .systems
                .entry(draft.platform)
                .or_default()
                .alone
                .entry(reason)
                .or_default() += 1;
            continue;
        }
        let work = assemble(draft, options.election);
        let at = index.works.len();
        for file in work.editions.iter().flat_map(|edition| &edition.files) {
            index.by_game.insert(file.game, at);
        }
        index.works.push(work);
    }
    preferences::apply_pins(&mut index, pins);
    index.recount();
    index
}

fn place_arcade<'a>(
    game: &'a GameInput,
    platform: &str,
    evidence: &Evidence,
    drafts: &mut BTreeMap<String, Draft<'a>>,
) -> Result<(), Alone> {
    let file = evidence
        .arcade_files
        .get(&game.id)
        .ok_or(Alone::ArcadeNotAudited)?;
    let set = evidence
        .arcade_sets
        .get(&file.set_name)
        .ok_or(Alone::ArcadeNotAudited)?;
    if !set.is_game {
        return Err(Alone::ArcadeNotAGame);
    }
    let mut root = file.set_name.as_str();
    let mut seen = BTreeSet::new();
    while let Some(parent) = evidence
        .arcade_sets
        .get(root)
        .and_then(|set| set.clone_of.as_deref())
    {
        if !seen.insert(root) {
            return Err(Alone::Ambiguous);
        }
        root = parent;
    }
    let draft = drafts
        .entry(format!("m\u{0}{platform}\u{0}{root}"))
        .or_insert_with(|| Draft {
            kind: WorkKind::Arcade,
            platform: platform.to_string(),
            title: evidence
                .arcade_sets
                .get(root)
                .and_then(|set| set.description.clone())
                .unwrap_or_else(|| root.to_string()),
            work_ref: Some(WorkRef {
                platform: platform.to_string(),
                kind: "mame".into(),
                catalogue: "MAME".into(),
                root: root.to_string(),
                root_id: None,
            }),
            placed: Vec::new(),
            alone: Alone::OnlyEdition,
            revision_unverified: false,
            completeness_unknown: false,
        });
    draft.placed.push(Placed {
        input: game,
        edition: file.set_name.clone(),
        display: match &set.description {
            Some(description) => format!("{description} [{}]", file.set_name),
            None => file.set_name.clone(),
        },
        part: String::new(),
        tokens: arcade::arcade_tokens(
            set.description.as_deref().unwrap_or(&file.set_name),
            set.manufacturer.as_deref(),
        ),
        evidence: FileEvidence::ArcadeSet,
        complete: file.complete,
        runs: arcade_runs(evidence, game.id, file),
        disc_total: None,
        is_parent: root == file.set_name,
        bad_dump: false,
        content: set
            .content
            .as_ref()
            .map(|digest| format!("mame-members:{digest}")),
    });
    Ok(())
}

/// What an arcade set can do. The installed MAME's own needs decide when it
/// could be asked; the catalogue's completeness only otherwise.
fn arcade_runs(evidence: &Evidence, id: i64, file: &ArcadeSetFile) -> Option<Playability> {
    if evidence.installed_mame.is_none() {
        return match file.dependencies {
            _ if !file.complete => Some(Playability::Incomplete),
            Some(true) => None,
            Some(false) => Some(Playability::Incomplete),
            None => Some(Playability::Uncertain),
        };
    }
    // A file that was not checked is not known to play.
    let Some(check) = evidence.arcade_checks.get(&id) else {
        return Some(Playability::Uncertain);
    };
    Some(if check.can_play() {
        if check.differing_roms > 0 || !check.unchecked.is_empty() {
            Playability::Uncertain
        } else {
            Playability::Present
        }
    } else if check.known && check.runnable && !check.not_working && !check.seen_failing {
        Playability::Incomplete
    } else {
        Playability::DoesNotRun
    })
}

fn place_verified<'a>(
    game: &'a GameInput,
    platform: &str,
    evidence: &Evidence,
    drafts: &mut BTreeMap<String, Draft<'a>>,
) -> Result<(), Alone> {
    if game.verified.is_empty() {
        return Err(Alone::NotVerified);
    }
    let linked: Vec<&VerifiedEntry> = game
        .verified
        .iter()
        .filter(|entry| evidence.catalogues.contains_key(&entry.source_id))
        .collect();
    let entry = match linked.as_slice() {
        [] => return Err(Alone::NoLinks),
        [one] => *one,
        _ => return Err(Alone::SeveralCatalogues),
    };
    let catalogue = &evidence.catalogues[&entry.source_id];
    let Some(Some(at)) = catalogue.by_name.get(&entry.game_name).copied() else {
        return Err(Alone::NoLinks);
    };
    let record = &catalogue.entries[at];
    let root = &catalogue.entries[record.root];
    let tokens = edition_tokens(&record.name);
    let root_tokens = edition_tokens(&root.name);
    // Every disc of one release has its own entry and its own parent link;
    // the release is one game whichever disc is looked at.
    let root_key = root_tokens.edition_key.clone();
    let source = &entry.source_id;
    let draft = drafts
        .entry(format!("v\u{0}{platform}\u{0}{source}\u{0}{root_key}"))
        .or_insert_with(|| Draft {
            kind: WorkKind::Catalogue,
            platform: platform.to_string(),
            title: root_tokens.title.clone(),
            work_ref: Some(WorkRef {
                platform: platform.to_string(),
                kind: "catalogue".into(),
                catalogue: catalogue.name.clone(),
                root: root_key.clone(),
                // Each disc has an id of its own, so a disc release is
                // known by name.
                root_id: root.id.clone().filter(|_| root_tokens.disc.is_none()),
            }),
            placed: Vec::new(),
            alone: Alone::OnlyEdition,
            revision_unverified: false,
            completeness_unknown: false,
        });
    draft.placed.push(Placed {
        input: game,
        edition: tokens.edition_key.clone(),
        display: tokens.edition_key.clone(),
        part: format!(
            "{}\u{0}{}",
            record.name,
            entry.rom_name.as_deref().unwrap_or_default()
        ),
        disc_total: tokens
            .disc
            .as_ref()
            .and_then(|_| catalogue.disc_totals.get(&tokens.edition_key).copied()),
        is_parent: tokens.edition_key == root_key,
        tokens,
        evidence: FileEvidence::Verified,
        complete: true,
        runs: None,
        bad_dump: record.bad_dump,
        content: entry
            .sha1
            .as_deref()
            .map(|sha1| format!("sha1:{}", sha1.to_ascii_lowercase())),
    });
    Ok(())
}

/// Where a file name points, from the files the catalogues already placed.
#[derive(Default)]
struct Placements {
    /// By game title: every group it could mean.
    titles: HashMap<(String, String), BTreeSet<String>>,
    /// By whole WHDLoad name: groups with a checked file of that name.
    whdload: HashMap<(String, String), BTreeSet<String>>,
    /// By a catalogue's main release.
    roots: HashMap<(String, String), BTreeSet<String>>,
    /// By whole file name and size: checked files with that name.
    files: HashMap<(String, String, u64), BTreeSet<(String, String)>>,
}

impl Placements {
    fn title(&mut self, platform: &str, title: Option<&String>, group: &str) {
        if let Some(title) = title {
            self.titles
                .entry((platform.to_string(), title.clone()))
                .or_default()
                .insert(group.to_string());
        }
    }

    fn of(drafts: &BTreeMap<String, Draft<'_>>) -> Self {
        let mut found = Self::default();
        for (key, draft) in drafts {
            let (WorkKind::Catalogue, Some(work)) = (draft.kind, &draft.work_ref) else {
                continue;
            };
            let at = |text: &str| (draft.platform.clone(), text.to_string());
            found
                .roots
                .entry(at(&work.root))
                .or_default()
                .insert(key.clone());
            for placed in &draft.placed {
                let title = names::title_key(&placed.display, &placed.tokens);
                found.title(&draft.platform, title.as_ref(), key);
                let hint = names::name_hint(placed.input, &draft.platform);
                // A WHDLoad name is the file's own; the catalogue names it
                // otherwise.
                if hint.is_whdload() {
                    found.title(&draft.platform, hint.game.as_ref(), key);
                    found
                        .whdload
                        .entry((draft.platform.clone(), hint.copy.clone()))
                        .or_default()
                        .insert(key.clone());
                }
                if let Some(size) = placed.input.size {
                    found
                        .files
                        .entry((draft.platform.clone(), hint.copy, size))
                        .or_default()
                        .insert((key.clone(), placed.edition.clone()));
                }
            }
        }
        found
    }
}

/// What the installed catalogues say about a name on one system.
enum NamedEntry {
    Unknown,
    /// The main release of its game.
    Root(String),
    /// Catalogues link it to different games.
    Contradicted,
}

fn named_entry(evidence: &Evidence, platform: &str, stem: &str) -> NamedEntry {
    let Some(catalogues) = evidence
        .name_catalogues
        .as_ref()
        .and_then(|by_system| by_system.get(platform))
    else {
        return NamedEntry::Unknown;
    };
    let stem = names::without_copy_number(stem);
    let mut roots: BTreeSet<String> = BTreeSet::new();
    for catalogue in catalogues {
        match catalogue.by_name.get(stem) {
            None => {}
            // Two entries of one name: the name alone says nothing.
            Some(None) => return NamedEntry::Contradicted,
            Some(Some(at)) => {
                let root = &catalogue.entries[catalogue.entries[*at].root];
                roots.insert(edition_tokens(&root.name).edition_key);
            }
        }
    }
    match roots.len() {
        0 => NamedEntry::Unknown,
        1 => NamedEntry::Root(roots.into_iter().next().unwrap_or_default()),
        _ => NamedEntry::Contradicted,
    }
}

/// Adds name-only groups. Returns the files still on their own.
///
/// In order: a name and size a checked file also has; a name that is a
/// catalogue entry's name, with that catalogue's own links; a title; and last
/// the whole name. A name the catalogues split between games joins none of
/// them; files of that one name are still copies of each other by name.
/// Files that name their disc and only differ in which disc they are: one
/// release (same system, same name apart from the disc), at least two
/// different discs. The same title in another region or edition is another
/// release and is never joined. Everything else is handed back untouched.
fn place_disc_sets<'a>(
    unplaced: Vec<(&'a GameInput, Alone)>,
    drafts: &mut BTreeMap<String, Draft<'a>>,
) -> Vec<(&'a GameInput, Alone)> {
    let mut releases: BTreeMap<(String, String), Vec<(&'a GameInput, Alone)>> = BTreeMap::new();
    let mut left = Vec::new();
    for (game, reason) in unplaced {
        match game.platform.as_deref() {
            Some(platform)
                if is_multi_disc(game)
                    && matches!(reason, Alone::NotVerified | Alone::NoLinks)
                    && !no_suggestions(platform) =>
            {
                let key = fold(&edition_tokens(&game.file_stem).edition_key);
                releases
                    .entry((platform.to_string(), key))
                    .or_default()
                    .push((game, reason));
            }
            _ => left.push((game, reason)),
        }
    }
    for ((platform, key), files) in releases {
        let numbers: std::collections::BTreeSet<u32> = files
            .iter()
            .filter_map(|(game, _)| edition_tokens(&game.file_stem).disc.map(|d| d.number))
            .collect();
        if numbers.len() < 2 {
            left.extend(files);
            continue;
        }
        let group = format!("s\u{0}{platform}\u{0}d\u{0}{key}");
        for (game, _) in files {
            let hint = names::name_hint(game, &platform);
            add_by_name(drafts, group.clone(), None, game, &platform, hint, None);
        }
    }
    left
}

fn place_suggested<'a>(
    unplaced: Vec<(&'a GameInput, Alone)>,
    evidence: &Evidence,
    drafts: &mut BTreeMap<String, Draft<'a>>,
) -> Vec<(&'a GameInput, Alone)> {
    let mut placements = Placements::of(drafts);
    let mut left = Vec::new();
    let mut titled = Vec::new();
    let mut eligible = Vec::new();
    for (game, reason) in unplaced {
        match game.platform.as_deref() {
            Some(platform)
                if matches!(reason, Alone::NotVerified | Alone::NoLinks)
                    && !no_suggestions(platform) =>
            {
                eligible.push((game, platform));
            }
            _ => left.push((game, reason)),
        }
    }
    // A file that is there describes its group; a record of a missing file
    // only joins it.
    eligible.sort_by_key(|(game, _)| (game.missing, game.virtual_path));
    for (game, platform) in eligible {
        let hint = names::name_hint(game, platform);
        let same_file = game.size.and_then(|size| {
            placements
                .files
                .get(&(platform.to_string(), hint.copy.clone(), size))
        });
        match same_file {
            Some(found) if found.len() == 1 => {
                if let Some((group, edition)) = found.first().cloned() {
                    add_by_name(drafts, group, Some(edition), game, platform, hint, None);
                }
                continue;
            }
            Some(_) => {
                titled.push((game, platform, hint, true));
                continue;
            }
            None => {}
        }
        match named_entry(evidence, platform, &game.file_stem) {
            NamedEntry::Root(root) => {
                let group = match placements.roots.get(&(platform.to_string(), root.clone())) {
                    Some(found) if found.len() == 1 => found.first().cloned(),
                    Some(_) => None,
                    None => Some(format!("s\u{0}{platform}\u{0}l\u{0}{root}")),
                };
                match group {
                    Some(group) => {
                        placements.title(platform, hint.game.as_ref(), &group);
                        add_by_name(
                            drafts,
                            group,
                            None,
                            game,
                            platform,
                            hint,
                            Some(Alone::OnlyEdition),
                        );
                    }
                    None => titled.push((game, platform, hint, true)),
                }
            }
            NamedEntry::Contradicted => titled.push((game, platform, hint, true)),
            NamedEntry::Unknown => titled.push((game, platform, hint, false)),
        }
    }
    for (game, platform, hint, ambiguous) in titled {
        let groups = hint.game.as_ref().and_then(|title| {
            placements
                .titles
                .get(&(platform.to_string(), title.clone()))
        });
        let whole_name = format!("s\u{0}{platform}\u{0}n\u{0}{}", hint.copy);
        let (group, alone) = match (&hint.game, groups) {
            _ if ambiguous => (whole_name, Alone::Ambiguous),
            (_, Some(found)) if found.len() > 1 => {
                // Other versions of it are checked apart: only its own name
                // can say which.
                let own = placements
                    .whdload
                    .get(&(platform.to_string(), hint.copy.clone()))
                    .filter(|own| hint.is_whdload() && own.len() == 1)
                    .and_then(|own| own.first().cloned());
                match own {
                    Some(group) => (group, Alone::OnlyEdition),
                    None => (whole_name, Alone::Ambiguous),
                }
            }
            (_, Some(found)) => (
                found.first().cloned().unwrap_or(whole_name),
                Alone::OnlyEdition,
            ),
            (Some(title), None) => (format!("s\u{0}{platform}\u{0}{title}"), Alone::OnlyEdition),
            (None, None) => (whole_name, Alone::UnclearName),
        };
        add_by_name(drafts, group, None, game, platform, hint, Some(alone));
    }
    left
}

/// Adds one file to a group by its name. `edition`: the one it is a copy of.
fn add_by_name<'a>(
    drafts: &mut BTreeMap<String, Draft<'a>>,
    group: String,
    edition: Option<String>,
    game: &'a GameInput,
    platform: &str,
    hint: names::NameHint,
    alone: Option<Alone>,
) {
    let draft = drafts.entry(group).or_insert_with(|| Draft {
        kind: WorkKind::Suggested,
        platform: platform.to_string(),
        title: hint.tokens.title.clone(),
        work_ref: None,
        placed: Vec::new(),
        alone: alone.unwrap_or(Alone::OnlyEdition),
        revision_unverified: false,
        completeness_unknown: false,
    });
    let wanted = fold(&hint.tokens.edition_key);
    let same_edition: Vec<&Placed<'_>> = draft
        .placed
        .iter()
        .filter(|placed| match &edition {
            Some(edition) => placed.edition == *edition,
            None => fold(&placed.edition) == wanted,
        })
        .collect();
    let copy_of = |placed: &&&Placed<'_>| {
        placed.tokens.disc == hint.tokens.disc && !known_different(placed.input, game)
    };
    let same_size = same_edition.iter().filter(copy_of).find(|placed| {
        game.size.is_some()
            && placed.input.size == game.size
            && fold(&placed.input.file_stem) == fold(&game.file_stem)
    });
    let same_name = same_size.or_else(|| same_edition.iter().find(copy_of));
    let file_evidence = match (same_size, same_name) {
        (Some(_), _) => FileEvidence::SameNameAndSize,
        (None, Some(_)) => FileEvidence::SuspectedCopy,
        (None, None) => FileEvidence::SuggestedName,
    };
    let placed = Placed {
        input: game,
        edition: same_edition
            .first()
            .map(|placed| placed.edition.clone())
            .unwrap_or_else(|| hint.tokens.edition_key.clone()),
        display: hint.tokens.edition_key.clone(),
        part: same_name
            .map(|placed| placed.part.clone())
            .unwrap_or_else(|| fold(&game.file_stem)),
        disc_total: None,
        is_parent: false,
        tokens: hint.tokens,
        evidence: file_evidence,
        complete: true,
        runs: None,
        bad_dump: false,
        content: None,
    };
    draft.placed.push(placed);
}

/// Both were checked against a catalogue, and their contents differ.
fn known_different(left: &GameInput, right: &GameInput) -> bool {
    let sums = |game: &GameInput| -> BTreeSet<String> {
        game.verified
            .iter()
            .filter_map(|entry| entry.sha1.as_deref())
            .map(str::to_ascii_lowercase)
            .collect()
    };
    let disjoint = |left: BTreeSet<String>, right: BTreeSet<String>| {
        !left.is_empty() && !right.is_empty() && left.is_disjoint(&right)
    };
    let serials =
        |game: &GameInput| -> BTreeSet<String> { game.verified_serials.iter().cloned().collect() };
    // Two different checked contents, or two different serials read from
    // the files themselves, are never copies of each other.
    disjoint(sums(left), sums(right)) || disjoint(serials(left), serials(right))
}

/// Revision facts read from a file's own content: the GameCube/Wii header
/// revision, or the PS2 executable checksum. A serial is not one.
const REVISION_FACTS: [&str; 2] = ["DolphinRevision=", "Pcsx2ExecutableCrc="];

fn has_verified_revision(game: &GameInput) -> bool {
    game.release_qualifiers.iter().any(|qualifier| {
        REVISION_FACTS
            .iter()
            .any(|prefix| qualifier.starts_with(prefix))
    })
}

/// A file that names a disc ("(Disc 2)", "Side B") or whose header is a
/// later disc (GameCube/Wii disc number 1 or more; every single-disc game,
/// and a set's first disc, has 0) belongs to a disc set.
fn is_multi_disc(game: &GameInput) -> bool {
    edition_tokens(&game.file_stem).disc.is_some()
        // A renamed checked file: its catalogue names say which disc it is.
        || game
            .verified
            .iter()
            .any(|entry| edition_tokens(&entry.game_name).disc.is_some())
        || game.release_qualifiers.iter().any(|qualifier| {
            qualifier
                .strip_prefix("DolphinDiscNumber=")
                .is_some_and(|number| number.trim() != "0")
        })
}

/// A checked file's identity for serial grouping: the catalogue title every
/// entry it is verified against agrees on, and the entry that names its
/// edition (the first by catalogue and name). `None` when unchecked, or when
/// its entries name different games.
fn checked_identity(game: &GameInput) -> Option<(String, &VerifiedEntry)> {
    let mut entries: Vec<&VerifiedEntry> = game.verified.iter().collect();
    entries.sort_by(|a, b| (&a.source_id, &a.game_name).cmp(&(&b.source_id, &b.game_name)));
    let first = *entries.first()?;
    let title = edition_tokens(&first.game_name).title;
    (!title.trim().is_empty()
        && entries
            .iter()
            .all(|entry| edition_tokens(&entry.game_name).title == title))
    .then_some((title, first))
}

/// Files that are still on their own, have no catalogue check, are on one
/// system and read exactly one and the same serial from their own content:
/// one release. Only single-disc files: a disc tag in the name or a disc
/// number in the header leaves the file to the existing rules. Editions are
/// the serial plus the file's own revision and region facts. Runs after every catalogue and
/// arcade placement, so it never moves a file those placed, and before name
/// suggestions, which only see what is left. A checked file, or one with
/// several serials (a disc set, or evidence that disagrees), is left alone.
/// Contents are not compared. Choices here hold only for the session
/// ([`WorkKind::session_choice_only`]). A same-serial group only arranges
/// what Editions shows: it is never evidence that cheats, save states or a
/// save editor fit another file of the group.
fn place_same_serial<'a>(
    unplaced: Vec<(&'a GameInput, Alone)>,
    drafts: &mut BTreeMap<String, Draft<'a>>,
) -> Vec<(&'a GameInput, Alone)> {
    let mut by_serial: BTreeMap<(String, String), Vec<(&'a GameInput, Alone)>> = BTreeMap::new();
    let mut left = Vec::new();
    for (game, reason) in unplaced {
        match (game.platform.as_deref(), game.verified_serials.as_slice()) {
            // Only files with no catalogue check: a checked file belongs to
            // its catalogue's grouping (or stays alone), never to this one.
            // B21: also a checked file the catalogues placed nowhere whose
            // every catalogue entry names one game. A file a linked
            // catalogue placed is never here.
            (Some(platform), [serial])
                if (game.verified.is_empty() || checked_identity(game).is_some())
                    && !matches!(
                        reason,
                        Alone::NoPlatform | Alone::ArcadeNotAudited | Alone::ArcadeNotAGame
                    )
                    && !serial.trim().is_empty() =>
            {
                by_serial
                    .entry((platform.to_string(), serial.trim().to_string()))
                    .or_default()
                    .push((game, reason));
            }
            _ => left.push((game, reason)),
        }
    }
    for ((platform, serial), mut files) in by_serial {
        // Single-disc releases only: when any file of the serial is part of
        // a disc set, the whole serial keeps the existing rules.
        if files.len() < 2 || files.iter().any(|(game, _)| is_multi_disc(game)) {
            left.extend(files);
            continue;
        }
        // A shared serial alone never groups checked files: their catalogue
        // entries must also name one game. When they do not, every checked
        // file stays on its own.
        let titles: BTreeSet<String> = files
            .iter()
            .filter_map(|(game, _)| checked_identity(game).map(|(title, _)| title))
            .collect();
        if titles.len() > 1 {
            let (checked, unchecked): (Vec<_>, Vec<_>) = files
                .into_iter()
                .partition(|(game, _)| !game.verified.is_empty());
            left.extend(checked);
            files = unchecked;
            if files.len() < 2 {
                left.extend(files);
                continue;
            }
        }
        // A file that is there describes the group; a missing one only joins.
        files.sort_by_key(|(game, _)| (game.missing, game.virtual_path, game.path.clone()));
        // A checked file's catalogue title names the group; else a file name.
        let title = files
            .iter()
            .find_map(|(game, _)| checked_identity(game))
            .map(|(_, entry)| edition_tokens(&entry.game_name).title)
            .unwrap_or_else(|| edition_tokens(&files[0].0.file_stem).title);
        let mut draft = Draft {
            kind: WorkKind::SameSerial,
            platform: platform.clone(),
            title,
            work_ref: None,
            placed: Vec::new(),
            alone: Alone::OnlyEdition,
            revision_unverified: false,
            completeness_unknown: false,
        };
        for (game, _) in files {
            // A checked file: its catalogue entry is its edition, so another
            // region, revision or edition stays a choice of its own, and
            // copies of one entry are copies.
            if let Some((_, entry)) = checked_identity(game) {
                let tokens = edition_tokens(&entry.game_name);
                let edition = ["c", entry.source_id.as_str(), entry.game_name.as_str()]
                    .into_iter()
                    .chain(game.release_qualifiers.iter().map(String::as_str))
                    .collect::<Vec<_>>()
                    .join("\u{0}");
                draft.placed.push(Placed {
                    input: game,
                    part: edition.clone(),
                    edition,
                    display: tokens.edition_key.clone(),
                    tokens,
                    evidence: FileEvidence::Verified,
                    complete: true,
                    runs: None,
                    disc_total: None,
                    is_parent: false,
                    bad_dump: false,
                    content: entry
                        .sha1
                        .as_deref()
                        .map(|sha1| format!("sha1:{}", sha1.to_ascii_lowercase())),
                });
                continue;
            }
            draft.completeness_unknown = true;
            let tokens = edition_tokens(&game.file_stem);
            // One serial is shared by every revision of a release, so a
            // serial alone never makes two files one version. Files whose
            // revision was read from their content are one edition when those
            // facts agree; a file without one is its own version, still
            // choosable, and the group says its revision is not verified.
            // Every file here is a single disc, so the edition is its one part.
            let own = if has_verified_revision(game) {
                None
            } else {
                draft.revision_unverified = true;
                Some(format!("file:{}", game.id))
            };
            let edition = std::iter::once(serial.as_str())
                .chain(game.release_qualifiers.iter().map(String::as_str))
                .chain(own.as_deref())
                .collect::<Vec<_>>()
                .join("\u{0}");
            let part = edition.clone();
            draft.placed.push(Placed {
                input: game,
                edition,
                display: tokens.edition_key.clone(),
                part,
                tokens,
                evidence: FileEvidence::SameSerial,
                complete: true,
                runs: None,
                disc_total: None,
                is_parent: false,
                bad_dump: false,
                content: None,
            });
        }
        drafts.insert(format!("i\u{0}{platform}\u{0}{serial}"), draft);
    }
    left
}

fn assemble(draft: Draft<'_>, preferences: ElectionPreferences) -> Work {
    // Name-only files never outrank a checked one that is there, whatever the
    // group is called.
    let names_compete = draft
        .placed
        .iter()
        .filter(|placed| !placed.input.missing)
        .all(|placed| placed.evidence > FileEvidence::ArcadeSet);
    let mut by_edition: BTreeMap<String, Vec<Placed<'_>>> = BTreeMap::new();
    for placed in draft.placed {
        by_edition
            .entry(placed.edition.clone())
            .or_default()
            .push(placed);
    }
    let editions: Vec<Edition> = by_edition
        .into_values()
        .map(|placed| assemble_edition(placed, names_compete))
        .collect();
    let electable: Vec<usize> = (0..editions.len())
        .filter(|at| editions[*at].electable)
        .collect();
    let candidates: Vec<Candidate> = electable
        .iter()
        .map(|at| {
            let edition = &editions[*at];
            Candidate {
                name: edition.name.clone(),
                tokens: edition.tokens.clone(),
                playability: edition.playability,
                catalogue_bad_dump: edition.bad_dump,
                is_parent: edition.is_parent,
                verified: edition.evidence == FileEvidence::Verified,
                arcade: draft.kind == WorkKind::Arcade,
            }
        })
        .collect();
    let among = elect(&candidates, preferences);
    let mut ruled_out_by = vec![None; editions.len()];
    for (position, at) in electable.iter().enumerate() {
        ruled_out_by[*at] = among.ruled_out_by[position];
    }
    Work {
        kind: draft.kind,
        platform: draft.platform,
        title: draft.title,
        work_ref: draft.work_ref,
        editions,
        election: Election {
            winners: among.winners.into_iter().map(|at| electable[at]).collect(),
            decided_by: among.decided_by,
            ruled_out_by,
        },
        chosen: None,
        revision_unverified: draft.revision_unverified,
        completeness_unknown: draft.completeness_unknown,
    }
}

fn assemble_edition(mut placed: Vec<Placed<'_>>, names_compete: bool) -> Edition {
    let disc_order = |token: &Option<DiscToken>| {
        token
            .as_ref()
            .map(|disc| (disc.number, disc.side))
            .unwrap_or_default()
    };
    // Files that are there lead, then verified files, then discs in order, then
    // what plays, then a stable order. Records of missing files and copies are all kept.
    placed.sort_by(|left, right| {
        (
            (
                left.input.missing,
                left.input.missing && !left.input.unavailable,
            ),
            left.evidence,
            disc_order(&left.tokens.disc),
            &left.part,
            left.input.virtual_path,
            left.runs,
            &left.input.path,
        )
            .cmp(&(
                (
                    right.input.missing,
                    right.input.missing && !right.input.unavailable,
                ),
                right.evidence,
                disc_order(&right.tokens.disc),
                &right.part,
                right.input.virtual_path,
                right.runs,
                &right.input.path,
            ))
    });
    let lead = placed[0].evidence;
    let own: Vec<&Placed<'_>> = placed
        .iter()
        .filter(|file| lead > FileEvidence::ArcadeSet || file.evidence <= FileEvidence::ArcadeSet)
        .collect();
    // Different files that claim one disc are never silently resolved.
    let mut claims: BTreeMap<(u32, Option<char>), BTreeSet<&str>> = BTreeMap::new();
    let any_here = own.iter().any(|file| !file.input.missing);
    for file in own.iter().filter(|file| !any_here || !file.input.missing) {
        if let Some(disc) = &file.tokens.disc {
            let by = if lead <= FileEvidence::ArcadeSet {
                file.part.as_str()
            } else {
                // Two files of one name and size stand for one disc here; other
                // files of one name are not known to be the same disc.
                match file.evidence {
                    FileEvidence::SuspectedCopy => file.input.path.to_str().unwrap_or(&file.part),
                    _ => file.part.as_str(),
                }
            };
            claims
                .entry((disc.number, disc.side))
                .or_default()
                .insert(by);
        }
    }
    let duplicate_disc = claims.values().any(|by| by.len() > 1);
    let numbers: BTreeSet<u32> = claims.keys().map(|(number, _)| *number).collect();
    let total = own
        .iter()
        .filter_map(|file| {
            file.disc_total
                .into_iter()
                .chain(file.tokens.disc.as_ref().and_then(|disc| disc.total))
                .max()
        })
        .chain(numbers.last().copied())
        .max();
    let discs_whole = total.is_none_or(|total| (1..=total).all(|number| numbers.contains(&number)));
    // A stated side pairs with its other side.
    let sides_whole = numbers.iter().all(|number| {
        let sides: BTreeSet<char> = claims
            .keys()
            .filter(|(of, _)| of == number)
            .filter_map(|(_, side)| *side)
            .collect();
        sides.is_empty() || sides.contains(&'A') && sides.contains(&'B')
    });
    let parts: BTreeSet<&str> = own.iter().map(|file| file.part.as_str()).collect();
    let parts_present = parts.iter().all(|part| {
        own.iter()
            .any(|file| file.part == *part && !file.input.missing)
    });
    let playability = if own.iter().all(|file| file.input.missing) {
        Playability::Unavailable
    } else if let Some(runs) = own
        .iter()
        .find(|file| !file.input.missing)
        .and_then(|file| file.runs)
    {
        // The copy that would be started, not whichever copy has the best answer.
        runs
    } else if parts_present
        && discs_whole
        && sides_whole
        && !duplicate_disc
        && own.iter().any(|file| file.complete)
    {
        Playability::Present
    } else {
        Playability::Incomplete
    };
    let mut content: Vec<String> = Vec::new();
    // A missing file never speaks for an edition that another file stands for.
    for file in own
        .iter()
        .filter(|file| !file.input.missing || lead <= FileEvidence::ArcadeSet)
    {
        match &file.content {
            Some(anchor) if !content.contains(anchor) => content.push(anchor.clone()),
            _ => {}
        }
    }
    // A part without known content leaves nothing to check a choice against.
    if own.iter().any(|file| file.content.is_none()) {
        content.clear();
    }
    content.sort();
    Edition {
        name: placed[0].display.clone(),
        tokens: placed[0].tokens.clone(),
        playability,
        duplicate_disc,
        is_parent: placed[0].is_parent,
        evidence: lead,
        bad_dump: own.iter().any(|file| file.bad_dump),
        content,
        electable: names_compete || lead <= FileEvidence::ArcadeSet,
        files: placed
            .into_iter()
            .map(|file| EditionFile {
                game: file.input.id,
                evidence: file.evidence,
                part: file.part,
                disc: file.tokens.disc,
                missing: file.input.missing,
                unavailable: file.input.unavailable,
            })
            .collect(),
    }
}

//! Lightweight catalogue projection. Never turns filename hints into identity.
use archivefs_core::{
    ArchiveKind, PersistedArchive,
    launch::{CanonicalIdentityStatus, EvidenceFreshness, canonical_identity_for_saved_report},
};

pub(super) fn media_kind_label(storage_name: &str) -> &'static str {
    match ArchiveKind::from_storage(storage_name) {
        Some(ArchiveKind::Zip) => "ZIP",
        Some(ArchiveKind::SevenZip) => "7z",
        Some(ArchiveKind::Rar) => "RAR",
        Some(ArchiveKind::Lha) => "LHA",
        Some(ArchiveKind::MegaDriveRom) => "Mega Drive ROM",
        Some(ArchiveKind::DirectGameImage) => "Game image",
        Some(ArchiveKind::ArcadeSetDirectory) => "Arcade set",
        Some(ArchiveKind::ScummVmDirectory) => "ScummVM game folder",
        Some(ArchiveKind::GameDirectory) => "Game folder",
        Some(ArchiveKind::PreservationRecording) => "Spectrum gameplay recording",
        None if storage_name.eq_ignore_ascii_case("iso") => "Game image",
        None => "Media",
    }
}
use archivefs_core::catalogue_health::{FolderFinding, FolderState};
use archivefs_core::dat::rom_organisation::switch_kind;
use archivefs_core::dat::workflow_status::VerifiedNow;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

pub(crate) const UNKNOWN_PLATFORM: &str = "Unknown system";
/// Status for preservation-only media; Play is never offered for it.
/// An installed game whose installer says it is there.
/// What an installed game's badge says. Whether it can start is told by its
/// Play button and the line under it, never promised here.
pub(crate) const INSTALLED_PLAYABLE_STATUS: &str = "Installed";
/// An installed game whose installer's folder could not be read just now.
pub(crate) const INSTALLED_UNCHECKED_STATUS: &str = "Could not be checked";
pub(crate) const PRESERVATION_ONLY_STATUS: &str = "Preservation-only · not offered for play";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PlatformProjection {
    pub(crate) total: usize,
    pub(crate) assigned: usize,
    pub(crate) missing: usize,
}

/// Projects the persisted catalogue rows into the one platform-count view
/// shared by GUI v2 and the legacy Museum handoff. Every row is counted,
/// including unassigned and missing rows; health affects the badges shown for
/// a row, never whether the row exists in a platform projection.
pub(crate) fn project_platforms(
    archives: &[PersistedArchive],
) -> BTreeMap<String, PlatformProjection> {
    let mut platforms = BTreeMap::new();
    for archive in archives {
        let platform = canonical_platform_name(archive.platform.as_deref());
        let entry = platforms
            .entry(platform)
            .or_insert_with(PlatformProjection::default);
        entry.total += 1;
        entry.assigned += usize::from(
            archive
                .platform
                .as_deref()
                .is_some_and(|platform| !platform.trim().is_empty()),
        );
        entry.missing += usize::from(archive.last_verified_missing_at.is_some());
    }
    platforms
}

/// How the numbers on the library pages add up: every record the library
/// holds is either listed, or accounted for by exactly one of the other lines.
/// One shared function so no page counts the library its own way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LibraryBreakdown {
    /// Every record: games + older versions + removed locations.
    pub(super) records: usize,
    /// Rows the list shows now.
    pub(super) shown: usize,
    /// Extra versions grouped under another row by One per Game.
    pub(super) grouped: usize,
    /// Hidden by the chosen system, search or other filters.
    pub(super) filtered: usize,
    /// Second copies of a file that has its own card (the same recorded
    /// SHA-1 and size): listed on that card, not hidden by a filter.
    pub(super) copies: usize,
    /// Games whose files were gone at the last scan, hidden until asked for.
    pub(super) missing_hidden: usize,
    /// Storage not looked at yet: missing and unreachable are not known.
    pub(super) storage_pending: bool,
    /// Older records a current game replaces.
    pub(super) older_versions: usize,
    /// Records of removed library locations, kept but not listed.
    pub(super) removed_locations: usize,
    /// Of the games, how many sit on storage that can't be reached (these stay listed).
    pub(super) unreachable: usize,
    /// Of the games, how many are known missing (listed only on request).
    pub(super) missing: usize,
}

impl LibraryBreakdown {
    /// The lines that must add up to `records`.
    pub(super) fn accounted(&self) -> usize {
        self.shown
            + self.grouped
            + self.filtered
            + self.copies
            + self.missing_hidden
            + self.older_versions
            + self.removed_locations
    }
}

/// Follows a number that has missing games in it on purpose: nothing, or
/// ", including 3 missing".
pub(super) fn including_missing(missing: usize) -> String {
    match missing {
        0 => String::new(),
        missing => format!(
            ", including {} missing",
            super::browse_play::thousands(missing)
        ),
    }
}

impl Library {
    /// `before_grouping` is the list length before One per Game folds versions
    /// together, `shown` the list the page shows, `missing_listed` whether
    /// missing games are included in the list.
    pub(super) fn breakdown(
        &self,
        before_grouping: usize,
        shown: usize,
        missing_listed: bool,
    ) -> LibraryBreakdown {
        let games = self.games.len();
        let missing: usize = self.known_missing.values().sum();
        let unreachable: usize = self.unavailable.values().sum();
        let missing_hidden = if missing_listed {
            0
        } else {
            self.left_out(None).min(games)
        };
        let before_grouping = before_grouping.min(games - missing_hidden);
        let shown = shown.min(before_grouping);
        let hidden = games - missing_hidden - before_grouping;
        let copies = self.copy_of.len().min(hidden);
        LibraryBreakdown {
            records: games + self.historical.len() + self.retired.len(),
            shown,
            grouped: before_grouping - shown,
            filtered: hidden - copies,
            copies,
            missing_hidden,
            older_versions: self.historical.len(),
            removed_locations: self.retired.len(),
            unreachable,
            missing,
            storage_pending: self.games.iter().any(|game| game.storage_pending),
        }
    }
}

/// Resolves a persisted platform ID or alias without rewriting the stored
/// catalogue. Unknown assigned IDs remain visible verbatim; only an absent
/// assignment becomes the explicit unknown bucket.
/// A stored title as a card shows it: no file extension the scanner left on,
/// no trailing release tags such as `(USA)`, and an Amiga WHDLoad name
/// (`BubbleDizzy_v1.1_1644`) as words. See [`Game::shown_title`].
/// A Nintendo 3DS dump named "<16-digit title ID> <name>" without the ID. The
/// ID is identity (kept in `title`, the file name and the identification
/// data); this is only what a person reads.
fn without_leading_3ds_title_id<'a>(title: &'a str, platform: &str) -> &'a str {
    if platform.contains("3DS")
        && let Some((id, rest)) = title.split_once(' ')
        && id.len() == 16
        && id.chars().all(|c| c.is_ascii_hexdigit())
        && !rest.trim().is_empty()
    {
        return rest.trim_start();
    }
    title
}

fn clean_title(title: &str, platform: &str) -> String {
    const EXTENSIONS: [&str; 5] = ["md", "gen", "bin", "hdf", "cue"];
    let mut shown = title.trim();
    if let Some((stem, extension)) = shown.rsplit_once('.')
        && EXTENSIONS
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    {
        shown = stem.trim_end();
    }
    let untagged = |text: &str| {
        let open = match text.chars().last()? {
            ')' => '(',
            ']' => '[',
            _ => return None,
        };
        let at = text.rfind(open)?;
        Some(text[..at].trim_end().len())
    };
    while let Some(end) = untagged(shown).filter(|end| *end > 0) {
        shown = &shown[..end];
    }
    // Nintendo 3DS dumps are often named with their title ID first
    // ("000400000015CE00 Gunman Clive 2"). The ID is identity, shown with the
    // game's details; the name is what a player reads.
    shown = without_leading_3ds_title_id(shown, platform);
    let words = platform
        .starts_with("Amiga")
        .then(|| whdload_words(shown))
        .flatten();
    match words {
        Some(words) => words,
        None if shown.is_empty() => title.to_owned(),
        None => shown.to_owned(),
    }
}

/// `CrystalKingdomDizzy_v1.0` as "Crystal Kingdom Dizzy". `None` when the
/// name does not have WHDLoad's `Name_v<version>` form.
fn whdload_words(name: &str) -> Option<String> {
    let (stem, version) = name.split_once("_v")?;
    if stem.is_empty() || stem.contains(' ') || !version.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let mut words = String::with_capacity(stem.len() + 8);
    let mut before: Option<char> = None;
    for letter in stem.chars() {
        if letter == '_' {
            words.push(' ');
        } else {
            let starts_word = before.is_some_and(|last| {
                letter.is_uppercase() && last.is_lowercase()
                    || letter.is_ascii_digit() && last.is_alphabetic()
            });
            if starts_word && !words.ends_with("Mc") {
                words.push(' ');
            }
            words.push(letter);
        }
        before = Some(letter);
    }
    Some(words)
}

pub(crate) fn canonical_platform_name(platform: Option<&str>) -> String {
    let Some(raw) = platform.filter(|raw| !raw.trim().is_empty()) else {
        return UNKNOWN_PLATFORM.to_string();
    };
    archivefs_core::canonical_platform_for_alias(raw)
        .unwrap_or(raw)
        .to_string()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DuplicateMember {
    pub path: std::path::PathBuf,
    pub title: String,
    pub platform: String,
    pub size_bytes: u64,
    pub evidence: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DuplicateGroup {
    pub exact_index: usize,
    pub kind: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub members: Vec<DuplicateMember>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct DuplicateReport {
    pub groups: Vec<DuplicateGroup>,
    pub files_examined: usize,
    pub exact_groups: Vec<archivefs_core::repair::ExactDuplicateGroup>,
    pub storage: archivefs_core::repair::ScanStorageSummary,
    /// Kept after an earlier group was moved: these are results of the
    /// previous check, not a fresh one.
    pub from_previous_check: bool,
    /// Every file the check matched. What lies beside them is read again before
    /// any move, also after some of their groups have left.
    pub matched: std::sync::Arc<Vec<std::path::PathBuf>>,
    pub origin: ReportOrigin,
}

/// What a [`DuplicateReport`] is about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ReportOrigin {
    /// Every game file was compared.
    #[default]
    WholeLibrary,
    /// What checksums saved by earlier checks tell. No file was read.
    SavedChecksums,
    /// Only the extra copies Rename Games found, compared now.
    ExtraCopies,
}

impl DuplicateReport {
    /// The report without any group that holds one of `paths`; `None` when no
    /// group is left. The groups that stay were not part of the change, and
    /// each is proven again from disk before anything in it may move. A group
    /// whose link is one of `paths` depends on it, and leaves too.
    pub fn without_groups_holding(
        self,
        paths: &std::collections::HashSet<std::path::PathBuf>,
    ) -> Option<Self> {
        let Self {
            groups,
            files_examined,
            exact_groups,
            storage,
            from_previous_check: _,
            matched,
            origin,
        } = self;
        let mut kept_index = HashMap::new();
        let mut kept_exact = Vec::new();
        for (index, group) in exact_groups.into_iter().enumerate() {
            let affected = group.members.iter().any(|m| {
                paths.contains(&m.path) || m.linked_from.as_ref().is_some_and(|l| paths.contains(l))
            });
            if !affected {
                kept_index.insert(index, kept_exact.len());
                kept_exact.push(group);
            }
        }
        let groups: Vec<_> = groups
            .into_iter()
            .filter_map(|mut group| {
                group.exact_index = *kept_index.get(&group.exact_index)?;
                Some(group)
            })
            .collect();
        (!groups.is_empty()).then_some(Self {
            groups,
            files_examined,
            exact_groups: kept_exact,
            storage,
            from_previous_check: true,
            matched,
            origin,
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct Game {
    pub archive: PersistedArchive,
    pub title: String,
    pub platform: String,
    pub identified: bool,
    /// The last scan could not finish reading this game's file, so its saved
    /// identity report is history, not current evidence, until a rescan.
    pub inspection_incomplete: bool,
    /// A saved DAT audit found exactly one exact hash match for this game.
    /// The inner label is the DAT's ecosystem when the saved row records one.
    pub dat_exact: Option<Option<&'static str>>,
    /// The system its current verified match establishes, for launch only.
    pub verified_system: Option<archivefs_core::VerifiedSystem>,
    /// The audited hashes behind that exact match, from the same current
    /// evidence. Only set alongside `dat_exact`.
    pub dat_exact_hashes: Option<archivefs_core::dat::library_identity_summary::LibraryItemHashes>,
    /// How many records are the same file as this one (itself included), set only on the one card
    /// that stands for them. 0 when the file is in one place only.
    pub copies: u32,
    /// The catalogue entries and the game's own checksum behind that exact
    /// match, also for a game inside an archive. Display and matching only.
    pub verified_content: Option<Box<VerifiedContent>>,
    /// The PlayStation a package behind that match was made for, where it is
    /// not the one it is kept under. Pictures and cheats are listed there.
    pub made_for: Option<&'static str>,
    /// A title known for this game by a checksum saved without its date. To
    /// be read only: never a verification, a file name or a comparison.
    pub title_without_read: Option<Box<archivefs_core::dat::title_without_read::TitleWithoutRead>>,
    /// Why the title its own file gives is not used by itself, if so.
    pub title_doubt: Option<archivefs_core::automatic_titles::TitleDoubt>,
    /// Hashes from this game's current saved catalogue checks, whatever they
    /// found. Used only for optional online lookups; never proof.
    pub saved_hashes: Option<archivefs_core::dat::library_identity_summary::LibraryItemHashes>,
    /// The strongest other saved DAT evidence, when any applies (a negative
    /// only from this game's own platform's catalogue). `None`: not checked.
    pub dat_state: Option<archivefs_core::LibraryDatState>,
    /// Where the collection's one count places a game without a verified
    /// result ([`Library::take_counted`]); `None` until it is counted.
    pub counted: Option<archivefs_core::dat::game_check::CheckState>,
    /// In memory only: this session's fresh per-game check established that
    /// the Library's earlier current match no longer holds. The database is
    /// unchanged; the next Library load re-derives everything from it.
    pub dat_proof_invalidated: bool,
    /// What checks found for this game, whose storage cannot show whether
    /// its file was replaced since. Display only, never `dat_exact`.
    pub weak_storage: Option<archivefs_core::WeakStorageMatch>,
    pub attention: bool,
    /// Why its storage cannot be relied on now; a saved Missing mark is then
    /// not confirmed.
    pub storage: Option<FolderState>,
    pub screenscraper:
        Option<archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment>,
    /// The library is still reading this game's saved catalogue results:
    /// nothing about them is known yet (never "verified", never "no match").
    pub checks_pending: bool,
    /// A remembered card shown before this start has looked at storage:
    /// whether its file is there is not known yet.
    pub storage_pending: bool,
    /// An installed game whose installer's folder could not be read at the
    /// last look: it stays listed, and is not offered for play until it can.
    pub installed_unchecked: bool,
    pub(super) search: String,
}

/// What a game's current exact catalogue match says it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct VerifiedContent {
    pub names: Vec<String>,
    pub sha1: Option<String>,
    /// The SHA-256 of the game's own bytes (for a game inside an archive,
    /// the matched ROM's, never the archive's), when the catalogue gives it.
    pub sha256: Option<String>,
}

pub(super) const VERIFIED_THIS_SESSION: &str = "Verified this session";
/// A resolved identity read from the file itself (its header, contents or
/// structure, depending on the system) with no catalogue proof behind it: never shown as plain "Verified" (owner rule).
pub(super) const IDENTIFIED_FROM_FILE_ONLY: &str =
    "Identified from the file itself · not checked against a catalogue";
pub(super) const PREVIOUSLY_MATCHED: &str = "Previously matched";
pub(super) const NOT_MATCHED: &str = "Not matched";
const AMBIGUOUS_MATCH: &str = "Ambiguous match";

fn weak_storage_label(outcome: archivefs_core::WeakStorageOutcome) -> &'static str {
    use archivefs_core::WeakStorageOutcome as O;
    match outcome {
        O::VerifiedThisSession => VERIFIED_THIS_SESSION,
        O::PreviouslyMatched => PREVIOUSLY_MATCHED,
        O::NotMatched => NOT_MATCHED,
        O::NeedsReview => AMBIGUOUS_MATCH,
    }
}

/// How many games each kind of verification covers, counted when the
/// Library loads. A game is in at most one group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct VerificationCounts {
    pub verified: usize,
    pub this_session: usize,
    pub previously_matched: usize,
    /// Not verified, but their title is known ([`Game::only_its_title_is_known`]).
    pub title_known: usize,
    /// Catalogue results are still being read: no figure is final.
    pub pending: bool,
    /// Catalogue results could not be read: there is no figure.
    pub unavailable: bool,
    /// Games on a drive that is not connected, and how many of those have a
    /// saved catalogue match. Kept here (worked out at load and when storage
    /// is set), so a frame only reads them.
    pub away: usize,
    pub away_matched: usize,
    /// Of those, the games whose drive is not connected at all, and (apart
    /// from them) the games whose drive is there but does not answer or cannot
    /// be checked: Home says each in its own words.
    pub disconnected: usize,
    pub silent: usize,
}

/// A game whose saved catalogue results are still being read.
pub(super) const CHECKING: &str = "Checking…";
/// The place of a figure that could not be read: never 0.
pub(super) const NOT_READ: &str = "Not read";
pub(super) const CHECKING_CATALOGUE: &str = "Checking catalogue…";
pub(super) const CHECKING_MATCHES: &str = "Checking catalogue matches…";
pub(super) const MATCHES_NOT_READ: &str = "Catalogue matches could not be read";
/// The banner when the games loaded but their catalogue results did not.
pub(super) const PART_LOADED: &str = "Only part of your library could be loaded.";
pub(super) const PART_LOADED_DETAIL: &str = "Your games are listed, but their catalogue matches could not be read, so none is shown as verified. Your game files were not changed.";
pub(super) const LOOKUP_AFTER_CHECKS: &str =
    "Checking which games are already verified. The lookup list appears as soon as that is done.";
pub(super) const LOOKUP_AFTER_FAILED_CHECKS: &str = "EmuWiz could not read which games are verified, so nothing is offered for a lookup. Try loading the library again.";
pub(super) const DETAILS_UNAVAILABLE: &str = "Descriptions and pictures from ScreenScraper could not be read this time; verification is complete and nothing was changed.";
pub(super) const CHECKING_STORAGE: &str = "Checking storage…";
pub(crate) const APPLY_AFTER_LOADING: &str =
    "Your library is being read. This can start as soon as that is done.";
pub(super) const DUPLICATES_AFTER_FAILED_CHECKS: &str = "Comparing needs the catalogue matches, which could not be read. It starts once the library loads completely.";
pub(super) const DUPLICATES_AFTER_CHECKS: &str =
    "Comparing starts as soon as the catalogue matches are checked.";

impl VerificationCounts {
    pub fn of(games: &[Game]) -> Self {
        let mut counts = Self::default();
        for game in games {
            counts.pending |= game.checks_pending;
            if !game.counts_as_a_game() {
                continue;
            }
            if game.storage_away() {
                counts.away += 1;
                counts.away_matched += usize::from(game.waits_for_its_drive());
            }
            counts.disconnected += usize::from(game.storage_disconnected());
            counts.silent += usize::from(game.storage_silent());
            counts.title_known += usize::from(game.only_its_title_is_known());
            match game.dat_identity_summary() {
                "Verified" => counts.verified += 1,
                VERIFIED_THIS_SESSION => counts.this_session += 1,
                PREVIOUSLY_MATCHED => counts.previously_matched += 1,
                _ => {}
            }
        }
        counts
    }

    /// "12 verified · 1 verified this session · 25 previously matched".
    pub fn text(self) -> String {
        if self.pending {
            return CHECKING_MATCHES.into();
        }
        if self.unavailable {
            return MATCHES_NOT_READ.into();
        }
        let mut text = format!("{} verified", self.verified);
        if self.this_session > 0 {
            text += &format!(" · {} verified this session", self.this_session);
        }
        if self.previously_matched > 0 {
            text += &format!(" · {} previously matched", self.previously_matched);
        }
        text
    }
}

impl Game {
    /// Which catalogue's match states this game's system, as last loaded, for
    /// a page whose own check says the game is Verified now. The person's own
    /// choice of system is said as that instead.
    pub fn system_confirmed_note(&self) -> Option<String> {
        let manual =
            self.archive.platform_source.as_deref() == Some(archivefs_core::MANUAL_PLATFORM_SOURCE);
        if manual || self.dat_proof_invalidated || self.verified_system.is_none() {
            return None;
        }
        // "Generic Logiqx" names a file format, not a catalogue.
        let catalogue = self
            .dat_exact?
            .filter(|name| !name.starts_with("Generic "))
            .unwrap_or("a catalogue");
        Some(format!("Confirmed by an exact match in {catalogue}"))
    }

    /// The title for cards and headings. Never for a file name, a rename or a
    /// comparison with a stored title: those use `title`.
    /// The system as people know it. `platform` is the stored id, which is
    /// for comparing, never for reading.
    pub fn system_name(&self) -> &str {
        archivefs_core::platform::display_name_for(&self.platform)
    }

    pub fn shown_title(&self) -> String {
        self.marked(clean_title(self.title_to_read(), &self.platform))
    }

    /// The stored title, or the known one while the stored one is only the
    /// file's name: a title somebody chose always stays. For display only,
    /// as [`Self::shown_title`].
    pub fn title_to_read(&self) -> &str {
        match self.counted_title() {
            Some(known) if self.titled_by_its_file() && self.title_doubt.is_none() => &known.title,
            _ => &self.title,
        }
    }

    /// Its title is known, by its own file or a saved checksum, and no read
    /// has verified it. The one rule for every count of such games: never
    /// counted as verified, and once however many sources give a title.
    pub fn only_its_title_is_known(&self) -> bool {
        !self.checks_pending && self.counts_as_a_game() && self.counted_title().is_some()
    }

    /// The known title while nothing else is saved about the game's contents:
    /// any real result says more, and the title is never without its label.
    fn counted_title(&self) -> Option<&archivefs_core::dat::title_without_read::TitleWithoutRead> {
        let known = self.title_without_read.as_deref()?;
        let nothing_else_said = match self.dat_state {
            None => true,
            Some(archivefs_core::LibraryDatState::NoMatch) => known.stands_beside_no_match(),
            Some(_) => false,
        };
        (self.dat_exact.is_none()
            && nothing_else_said
            && self.weak_storage.is_none()
            && !self.dat_proof_invalidated)
            .then_some(known)
    }

    /// The title the game's own file gives from inside, while it counts: saved
    /// earlier, so no file is read for it, and never of a verified game.
    pub fn title_from_inside(&self) -> Option<&str> {
        self.counted_title()
            .filter(|known| known.stands_beside_no_match())
            .map(|known| known.title.as_str())
    }

    /// The title a saved checksum finds in a list, while it counts, and the
    /// list. No check has verified it.
    pub(super) fn title_from_saved_checksum(&self) -> Option<(&str, &str)> {
        self.counted_title()
            .filter(|known| !known.stands_beside_no_match())
            .map(|known| (known.title.as_str(), known.list.as_str()))
    }

    pub(super) fn titled_by_its_file(&self) -> bool {
        let path = &self.archive.absolute_path;
        [path.file_stem(), path.file_name()]
            .into_iter()
            .flatten()
            .any(|name| name.to_str() == Some(self.title.as_str()))
    }

    /// What is said about the known title, while it counts.
    pub fn title_without_read_note(&self) -> Option<String> {
        let known = self.counted_title()?;
        Some(format!("{}. {}", known.title, known.words()))
    }

    fn forget_title_without_read(&mut self) {
        // It was added at the end of what the game is found by.
        if let Some(known) = self.title_without_read.take()
            && let Some(own) = self
                .search
                .strip_suffix(&format!(" {}", known.title.to_lowercase()))
                .map(str::len)
        {
            self.search.truncate(own);
        }
    }

    /// Takes a known title, unless it has one that counts before it; the game
    /// is found by it too.
    pub fn know_title_without_read(
        &mut self,
        known: archivefs_core::dat::title_without_read::TitleWithoutRead,
    ) {
        if known.stands_beside_no_match()
            && (self.title_without_read.as_ref()).is_some_and(|now| !now.stands_beside_no_match())
        {
            return;
        }
        self.forget_title_without_read();
        self.search.push(' ');
        self.search.push_str(&known.title.to_lowercase());
        self.title_without_read = Some(Box::new(known));
    }

    /// Whether it is counted as a game: not a Switch or Wii U update or DLC (by the
    /// title ID in its file name or, for a Switch package, in its own contents),
    /// which is listed but in no number of games.
    pub(super) fn counts_as_a_game(&self) -> bool {
        !matches!(self.platform.as_str(), "Switch" | "WiiU")
            || switch_kind::counts_as_a_game(&self.archive.absolute_path, Some(&self.platform))
    }

    /// `title` of an update or DLC says so: without its tags it would read
    /// like the base game.
    fn marked(&self, title: String) -> String {
        if self.counts_as_a_game() {
            return title;
        }
        match switch_kind::kind_of(&self.archive.absolute_path, Some(&self.platform)) {
            Some(switch_kind::SwitchKind::Update) => format!("{title} \u{b7} Update"),
            _ => format!("{title} \u{b7} DLC"),
        }
    }

    /// The full title (tags kept) for list rows, links and headings, without a
    /// leading 3DS title ID. Never for a file name or a comparison: `title`.
    pub fn list_title(&self) -> String {
        self.marked(without_leading_3ds_title_id(self.title_to_read(), &self.platform).to_owned())
    }

    /// Whether its own saved identity report names it, no catalogue asked.
    fn identified_by_its_report(archive: &PersistedArchive) -> bool {
        let freshness = EvidenceFreshness::from_stored_health(&archive.last_known_health);
        archive.identity_report.as_ref().is_some_and(|report| {
            matches!(
                canonical_identity_for_saved_report(report, freshness).0,
                CanonicalIdentityStatus::Resolved(_)
            )
        })
    }

    /// Takes off everything the saved catalogue results said about it, as a
    /// library read starts out, before they are judged again.
    pub(super) fn forget_dat_evidence(&mut self) {
        self.identified = Self::identified_by_its_report(&self.archive);
        self.dat_exact = None;
        self.verified_system = None;
        self.dat_exact_hashes = None;
        self.verified_content = None;
        self.made_for = None;
        self.forget_title_without_read();
        self.saved_hashes = None;
        self.dat_state = None;
        self.counted = None;
        self.dat_proof_invalidated = false;
        self.weak_storage = None;
    }

    /// Takes over whether its last inspection finished, when `row` still
    /// describes the same file.
    pub(super) fn take_mark_from(&mut self, row: &PersistedArchive) {
        let same = |archive: &PersistedArchive| {
            let file = (archive.size_bytes, archive.modified_time_unix_seconds);
            (archive.absolute_path.clone(), file)
        };
        if same(row) != same(&self.archive) {
            return;
        }
        self.archive.last_known_health = row.last_known_health.clone();
        let freshness = EvidenceFreshness::from_stored_health(&row.last_known_health);
        self.inspection_incomplete = freshness.is_incomplete();
        self.identified |= Self::identified_by_its_report(&self.archive);
    }

    pub fn from_archive(archive: PersistedArchive) -> Self {
        let title =
            crate::media_sets_page::title_without_cue_suffix(&archive.display_name).to_string();
        let platform = canonical_platform_name(archive.platform.as_deref());
        let freshness = EvidenceFreshness::from_stored_health(&archive.last_known_health);
        let identified = Self::identified_by_its_report(&archive);
        let attention = archive.last_verified_missing_at.is_some()
            || matches!(
                archive.last_known_health.as_str(),
                "missing" | "corrupt" | "damaged" | "error"
            );
        // Found by the stored id and by the name that is shown.
        let shown = archivefs_core::platform::display_name_for(&platform);
        let search = format!("{title} {platform} {shown}").to_lowercase();
        Self {
            archive,
            title,
            platform,
            identified,
            inspection_incomplete: freshness.is_incomplete(),
            dat_exact: None,
            verified_system: None,
            dat_exact_hashes: None,
            copies: 0,
            verified_content: None,
            made_for: None,
            title_without_read: None,
            title_doubt: None,
            saved_hashes: None,
            dat_state: None,
            counted: None,
            dat_proof_invalidated: false,
            weak_storage: None,
            attention,
            storage: None,
            screenscraper: None,
            checks_pending: false,
            storage_pending: false,
            installed_unchecked: false,
            search,
        }
    }
    /// Confirmed gone by a complete scan, on storage that is there now. Files on
    /// storage that is away are not this, and nothing is until its storage has
    /// been looked at.
    pub fn known_missing(&self) -> bool {
        !self.storage_pending
            && self.archive.last_verified_missing_at.is_some()
            && archivefs_core::catalogue_health::missing_is_known(self.storage)
    }
    /// The saved results say it was VERIFIED (exact proof, or the saved state
    /// Verified), whether or not its files can be proven now. A game checked
    /// and found NoMatch, Ambiguous, a known bad dump or only Probable was
    /// never verified, so it does not count.
    pub fn has_saved_match(&self) -> bool {
        self.dat_exact.is_some()
            || self.dat_state == Some(archivefs_core::LibraryDatState::Verified)
    }
    /// Confirmed gone, or marked gone by a scan while its storage has not been
    /// looked at yet. A list leaves such a game out until it can be judged:
    /// a game is added once its storage says it is there, never listed first
    /// and then taken away.
    pub fn may_be_missing(&self) -> bool {
        self.known_missing()
            || (self.storage_pending && self.archive.last_verified_missing_at.is_some())
    }
    /// Was verified, cannot be proven now because its drive is away, and is
    /// NOT already counted as verified: so "verified" and "waiting" never
    /// count the same game twice.
    pub fn waits_for_its_drive(&self) -> bool {
        self.storage_away() && self.has_saved_match() && self.dat_identity_summary() != "Verified"
    }
    /// Its storage is not connected or not answering.
    pub fn storage_away(&self) -> bool {
        self.storage.is_some_and(FolderState::is_away)
    }
    /// Its drive is not connected at all.
    pub fn storage_disconnected(&self) -> bool {
        self.storage == Some(FolderState::Away)
    }
    /// Its drive is not answering or cannot be checked: nothing says it is
    /// gone, nothing says it is there.
    pub fn storage_silent(&self) -> bool {
        matches!(
            self.storage,
            Some(FolderState::NotResponding | FolderState::Busy | FolderState::Uncertain)
        )
    }
    /// Not there now, but no scan has confirmed it gone: its storage is away,
    /// its folder holds nothing, or its Missing mark cannot be confirmed.
    pub fn unavailable(&self) -> bool {
        !self.known_missing()
            && self.storage.is_some_and(|state| {
                state.cannot_be_reached() || self.archive.last_verified_missing_at.is_some()
            })
    }
    /// The short mark for the card and the game page, in the shared
    /// folder-state words ("not connected", "folder missing", ...). Read from
    /// the state already stored with the game: no filesystem look. `None`
    /// while the check is still running and for a game that is there.
    pub fn drive_mark(&self) -> Option<&'static str> {
        if self.storage_pending || !self.unavailable() {
            return None;
        }
        self.storage.map(super::home_blue::front::folder_state_name)
    }
    /// Why it is not there now, if it is not.
    pub fn not_here(&self) -> Option<&'static str> {
        if self.storage_pending {
            return Some(CHECKING_STORAGE);
        }
        match self.storage {
            Some(FolderState::Away) => Some("Storage not connected"),
            Some(FolderState::NotResponding) => Some("Storage not responding"),
            Some(FolderState::Busy) => Some("Storage busy"),
            Some(FolderState::NotConfirmed) if self.unavailable() => Some("Storage not confirmed"),
            Some(FolderState::Uncertain) => Some("Storage cannot be checked"),
            Some(FolderState::NoPermission) => Some("No permission to read this folder"),
            _ if self.known_missing() => Some("Missing file"),
            Some(FolderState::FolderGone) => Some("Game folder not found"),
            Some(FolderState::FolderEmpty) => Some("Game folder is empty"),
            _ => None,
        }
    }
    /// These files belong to an emulator's installation; EmuWiz never plans
    /// a change to them. The one check for "is this an installed game":
    /// every tool that plans a change to files asks it (or takes its rows
    /// from [`Library::file_games`]).
    pub fn is_installed_game(&self) -> bool {
        self.archive.is_installed_game()
    }

    /// The badge of an installed game.
    pub fn installed_status(&self) -> &'static str {
        if self.installed_unchecked {
            INSTALLED_UNCHECKED_STATUS
        } else {
            INSTALLED_PLAYABLE_STATUS
        }
    }

    /// Not started through the Library's file checks: a preservation-only
    /// record is never played, and an installed game is started by its
    /// installer from Game details. No launch check ever reads either.
    pub fn no_file_launch(&self) -> bool {
        self.is_preservation_only() || self.is_installed_game()
    }

    /// A preservation-only record (an RZX gameplay recording): shown and
    /// kept, never offered for play.
    pub fn is_preservation_only(&self) -> bool {
        ArchiveKind::from_storage(&self.archive.archive_kind)
            .is_some_and(ArchiveKind::is_preservation_only)
    }

    pub fn status(&self) -> &'static str {
        if self.is_preservation_only() {
            PRESERVATION_ONLY_STATUS
        } else if self.is_installed_game() {
            self.installed_status()
        } else if self.attention {
            "Needs attention"
        } else if self.inspection_incomplete && self.dat_exact.is_none() {
            "Rescan to finish checking"
        } else if self.identity_summary() == "Mismatch" {
            "Identity conflict · review evidence"
        } else if self.checks_pending && !self.identified {
            CHECKING_CATALOGUE
        } else if self.identified {
            "Identified · not yet checked for play"
        } else if self.platform != UNKNOWN_PLATFORM {
            self.identity_summary()
        } else {
            "Unknown platform · More evidence needed"
        }
    }

    /// Records a saved exact DAT match. It makes the game identified with no
    /// confirmation step, whatever a scan-time report said.
    pub fn mark_dat_exact(&mut self, ecosystem: Option<&'static str>) {
        self.identified = true;
        self.dat_exact = Some(ecosystem);
    }

    /// Whether the Library loaded current DAT proof for this game.
    /// `dat_exact` is set only from `current_library_dat_evidence`, which
    /// requires recorded file and catalogue proof that still holds at load.
    /// Game Details never shows Verified from this alone: its panel re-reads
    /// the saved rows first (see `game_verification_guidance`).
    #[cfg(test)]
    pub fn has_current_dat_verification(&self) -> bool {
        self.dat_exact.is_some()
    }

    /// "Exact No-Intro match" (or "Exact DAT match" when the saved row does
    /// not record which catalogue it came from).
    pub fn dat_exact_label(&self) -> Option<String> {
        self.dat_exact
            .map(|ecosystem| format!("Exact {} match", ecosystem.unwrap_or("DAT")))
    }

    /// DAT verification is independent of scan-time identification and launch readiness.
    pub fn dat_identity_summary(&self) -> &'static str {
        if self.checks_pending {
            return CHECKING;
        }
        if self.dat_proof_invalidated {
            return "Re-check needed";
        }
        if self.dat_exact.is_some() {
            return "Verified";
        }
        use archivefs_core::LibraryDatState;
        use archivefs_core::dat::game_check::CheckState;
        match self.dat_state {
            Some(LibraryDatState::Verified) | Some(LibraryDatState::Probable) => "Possible match",
            Some(LibraryDatState::Ambiguous) => AMBIGUOUS_MATCH,
            Some(state @ (LibraryDatState::KnownBadDump | LibraryDatState::PartOfDisc)) => {
                state.short_label().unwrap_or(AMBIGUOUS_MATCH)
            }
            // Never "Verified": see `title_without_read_note`.
            Some(LibraryDatState::NoMatch) if self.counted_title().is_some() => "Title known",
            // That answer came from lists that have changed since.
            Some(LibraryDatState::NoMatch) if self.counted == Some(CheckState::CheckedBefore) => {
                CheckState::CheckedBefore.label()
            }
            Some(LibraryDatState::NoMatch) => CheckState::AbsentFromCatalogues.label(),
            None => match &self.weak_storage {
                Some(found) => weak_storage_label(found.outcome),
                // Never "Verified": see `title_without_read_note`.
                None if self.title_without_read.is_some() => "Title known",
                None => self.counted.map_or("Not checked", CheckState::label),
            },
        }
    }

    /// This game with a session verification that no longer holds turned
    /// back into an earlier match. Reads file metadata: not for a UI frame.
    pub fn with_session_check_now(&self) -> Self {
        let mut game = self.clone();
        if game.weak_storage.as_ref().is_some_and(|found| {
            found.outcome == archivefs_core::WeakStorageOutcome::VerifiedThisSession
        }) && archivefs_core::identity_source::hashing::session_read(&game.archive.absolute_path)
            .is_none()
        {
            game.lose_session_verification();
        }
        game
    }

    pub fn lose_session_verification(&mut self) {
        if let Some(found) = &mut self.weak_storage
            && found.outcome == archivefs_core::WeakStorageOutcome::VerifiedThisSession
        {
            found.outcome = archivefs_core::WeakStorageOutcome::PreviouslyMatched;
        }
    }

    /// What the weak-storage status shown for this game means, for a tooltip.
    pub fn weak_storage_note(&self) -> Option<String> {
        use archivefs_core::WeakStorageOutcome as O;
        let found = self.weak_storage.as_ref()?;
        if self.dat_identity_summary() != weak_storage_label(found.outcome) {
            return None;
        }
        let day = found.checked_at.get(..10).unwrap_or(&found.checked_at);
        Some(match found.outcome {
            O::VerifiedThisSession => format!(
                "Last verified {day}: its content was read since EmuWiz started and matches a catalogue exactly. It is on network or archive-mounted storage, which cannot show every later change, so this is not a guarantee that the file stays the same. After EmuWiz restarts, or a change is seen, it returns to Previously matched."
            ),
            O::PreviouslyMatched => format!(
                "Last verified {day}: its content matched a catalogue exactly then. It is on network or archive-mounted storage, which cannot show whether the file was replaced since, so this is not a current verification. Re-check this game to read it again."
            ),
            O::NeedsReview => format!(
                "Checked {day}: its content fits more than one catalogue entry, or none exactly. Review the evidence before relying on it."
            ),
            O::NotMatched => format!(
                "Checked {day}: its content matched no entry in the catalogue. That does not prove the file is damaged. If you have another catalogue, add it and EmuWiz checks this game again."
            ),
        })
    }

    pub fn identity_summary(&self) -> &'static str {
        if !self.inspection_incomplete
            && self.archive.identity_report.as_ref().is_some_and(|report| {
                matches!(
                    canonical_identity_for_saved_report(report, EvidenceFreshness::Current).0,
                    CanonicalIdentityStatus::Conflicting
                )
            })
        {
            return "Mismatch";
        }
        if self.checks_pending && !self.identified {
            return CHECKING_CATALOGUE;
        }
        if self.dat_exact.is_some()
            || self.dat_state.is_some()
            || self.dat_proof_invalidated
            || self.weak_storage.is_some()
            || self.title_without_read.is_some()
        {
            if self.dat_exact.is_none()
                && !self.dat_proof_invalidated
                && self.dat_state == Some(archivefs_core::LibraryDatState::NoMatch)
                && self.counted_title().is_none()
                && self.platform != UNKNOWN_PLATFORM
            {
                return "Platform recognised · Catalogue match unavailable";
            }
            return self.dat_identity_summary();
        }
        let Some(report) = self.archive.identity_report.as_ref() else {
            return if self.platform == UNKNOWN_PLATFORM {
                "Unknown platform"
            } else {
                "Platform recognised · Game not yet identified"
            };
        };
        let freshness = if self.inspection_incomplete {
            EvidenceFreshness::InspectionIncomplete
        } else {
            EvidenceFreshness::Current
        };
        if freshness.is_incomplete() {
            return "Rescan needed";
        }
        match canonical_identity_for_saved_report(report, freshness).0 {
            CanonicalIdentityStatus::Resolved(_) => IDENTIFIED_FROM_FILE_ONLY,
            CanonicalIdentityStatus::Conflicting => "Mismatch",
            CanonicalIdentityStatus::Unknown if self.platform != UNKNOWN_PLATFORM => {
                "Platform recognised · Game not yet identified"
            }
            CanonicalIdentityStatus::Unknown => "Unknown platform",
        }
    }
}

/// A catalogue row from an older library location that a current row replaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HistoricalLink {
    pub current_id: i64,
    pub evidence: archivefs_core::catalogue_supersession::SupersessionEvidence,
}

#[derive(Clone, Default)]
pub(super) struct Library {
    /// The start-up catalogue check's verdicts this was read with (see
    /// `dat_catalogue_picker::startup_verdicts_generation`).
    pub catalogue_verdicts: u64,
    /// The count [`Game::counted`] was taken from (0: none yet).
    pub counted_from: u64,
    /// Current catalogue rows only. A row that a current row confidently
    /// replaces is kept in [`Self::historical`], never listed as a second game.
    pub games: Vec<Game>,
    pub by_id: HashMap<i64, usize>,
    pub(super) by_platform: BTreeMap<String, Vec<usize>>,
    /// Games known to be missing, by system.
    pub(super) known_missing: BTreeMap<String, usize>,
    /// While storage has not been looked at: the games a scan marked missing,
    /// by system. Lists leave them out until then ([`Game::may_be_missing`]),
    /// so the numbers do too and never start higher than they end.
    pub(super) held_back: BTreeMap<String, usize>,
    /// Updates and DLC, by system: `(in the lists, left out as missing)`.
    /// Listed, but in no number of games ([`Game::counts_as_a_game`]).
    pub(super) updates_and_dlc: BTreeMap<String, (usize, usize)>,
    /// Wii U updates and DLC whose game is in the library, each with that
    /// game (indexes of [`Self::games`]): shown on the game's page, and in a
    /// list only when the game is not in it.
    pub(super) under_game: BTreeMap<usize, usize>,
    /// Games that are not there now but not known to be gone, by system.
    pub(super) unavailable: BTreeMap<String, usize>,
    /// Folders whose storage or contents are not there, and how many games
    /// each affects.
    pub(super) storage_findings: Vec<(FolderFinding, usize)>,
    pub(super) title_twins: std::collections::HashSet<i64>,
    /// The card that stands for records proven to be the same file, and all of those records
    /// (itself first). Nothing is merged in the database; every record keeps its own detail view.
    pub(super) copy_group: HashMap<i64, Vec<i64>>,
    /// Each other record of such a group, and the card that stands for it.
    pub(super) copy_of: HashMap<i64, i64>,
    pub platforms: BTreeMap<String, usize>,
    pub platform_sources: BTreeMap<String, BTreeMap<(i64, std::path::PathBuf), usize>>,
    pub attention: usize,
    pub sources: usize,
    pub load_ms: u128,
    /// Games still arriving (a first part of the list): counts are "so far".
    pub arriving: bool,
    /// Saved catalogue results still being read (see [`Game::checks_pending`]).
    pub pending_checks: bool,
    /// The catalogue results could not be read for this list: no game is
    /// verified by it, and none waits for it any longer.
    pub results_failed: bool,
    /// What the library was read from (see `start_page`): set by a load,
    /// so a complete list can be remembered for the next start.
    pub start_stamp: Option<super::start_page::Stamp>,
    /// The saved ScreenScraper details could not be read: verification is
    /// complete, only descriptions and pictures from it are left out.
    pub details_unavailable: bool,
    pub scan_warning: Option<String>,
    /// `(link, folder it leads to)`: folder links the last scan did not
    /// follow, each offered as a game folder of its own (Library Folders).
    pub folder_links_not_followed: Vec<(std::path::PathBuf, std::path::PathBuf)>,
    pub verification: VerificationCounts,
    /// Informational scan detail (archive mounts read), not a warning.
    pub scan_note: Option<String>,
    /// Set when the scan that produced this load was stopped (Stop or
    /// Pause): where a resumed scan carries on from.
    pub scan_stopped_at: Option<archivefs_core::ScanStoppedAt>,
    /// Set with `scan_stopped_at`: what that scan had already saved when it
    /// stopped, by its own summary.
    pub scan_stopped: Option<super::scan_stopped::StoppedScan>,
    /// Superseded rows, preserved for provenance and Advanced details.
    pub historical: Vec<Game>,
    pub historical_links: HashMap<i64, HistoricalLink>,
    pub(super) historical_of: HashMap<i64, Vec<usize>>,
    /// Rows of removed library locations whose file is gone and that no
    /// current row confidently replaces: kept for provenance, not listed.
    pub retired: Vec<Game>,
    pub retired_reasons: HashMap<i64, archivefs_core::catalogue_supersession::Retirement>,
    /// The rows of [`Self::retired`] whose storage gave no answer, so whether
    /// their file is still there is not known.
    pub(super) retired_unanswered: HashSet<i64>,
    /// What the identity classification needs beyond the rows themselves.
    pub identity_context: IdentityContext,
    /// What is stored about each installed game (hidden and no-longer-
    /// installed ones included), by Library row id.
    pub installed: HashMap<i64, archivefs_core::InstalledGameRow>,
    /// What One per Game reads. Absent until a library is loaded.
    pub edition_sources: Option<std::sync::Arc<super::one_per_game::Sources>>,
    /// Saved multi-disc sets that still rest on current evidence, as the
    /// launch side checks them. Empty until a library is loaded.
    pub saved_media_sets: std::sync::Arc<Vec<archivefs_core::media_set::MediaSet>>,
    /// "3 discs" or "3 discs · disc 2 of 3 isn't here" for each file of a
    /// saved or confirmed set whose disc count is certain. Built with the
    /// sets, never from file names.
    pub disc_lines: std::sync::Arc<HashMap<std::path::PathBuf, String>>,
    /// The verified files of each CUE disc those sets name, for Play.
    pub saved_disc_files: std::sync::Arc<crate::multidisc_launch_view::DiscFiles>,
    /// Why the player's confirmed disc orders could not be read, if so.
    /// While set, none is shown and none can be saved.
    pub confirmed_orders_problem: Option<String>,
    /// The library file and its format when it waits for an upgrade the
    /// person has not yet agreed to.
    pub upgrade: Option<(std::path::PathBuf, i64)>,
    /// Where titles EmuWiz set by itself came from.
    pub title_facts: std::sync::Arc<archivefs_core::automatic_titles::TitleFacts>,
    /// Says which thread freed this library.
    #[cfg(test)]
    pub _freed_on: Option<super::free_later::DropProbe>,
}

/// Reference-data facts used to explain unconfirmed identities. Filled when the
/// library loads; empty (so nothing is claimed) otherwise.
#[derive(Clone, Debug, Default)]
pub(super) struct IdentityContext {
    /// Installed identification catalogues, when they could be listed.
    pub inventory: Option<archivefs_core::identity_attention::ReferenceInventory>,
    /// Games already matched against reference data by an audit.
    pub matched: std::collections::HashSet<i64>,
}

impl Library {
    /// Games are still arriving: any count is "so far".
    pub fn still_loading(&self) -> bool {
        self.arriving
    }

    /// Saved catalogue (and storage) results are not in yet: such counts
    /// read "Checking…", never 0, and nothing is verified yet.
    pub fn checks_pending(&self) -> bool {
        self.pending_checks
    }

    /// Everything is in: only now is a count of 0 final.
    pub fn settled(&self) -> bool {
        !self.still_loading() && !self.checks_pending()
    }

    /// The games of each system whose title is known and not verified. Their
    /// sum is [`VerificationCounts::title_known`]. `open`: whether a count of
    /// the collection has the game among those not verified, so that no game
    /// is in two parts of it.
    pub(super) fn titles_known(&self, open: impl Fn(i64) -> bool) -> BTreeMap<&str, usize> {
        let mut systems = BTreeMap::new();
        for game in &self.games {
            if !game.only_its_title_is_known() || !open(game.archive.id) {
                continue;
            }
            *systems.entry(game.platform.as_str()).or_default() += 1;
        }
        systems
    }

    /// What is known of the verified games: the one place that decides it,
    /// for every page, Home and Mr Wizzy.
    pub(super) fn verified_now(&self) -> VerifiedNow {
        if self.results_failed() {
            VerifiedNow::NotRead
        } else if !self.settled() {
            VerifiedNow::Reading
        } else if self.total() == 0 {
            VerifiedNow::NoGames
        } else if self.verification.away_matched > 0 {
            // Verified games on a drive that is away cannot be proven now.
            VerifiedNow::Waiting {
                verified: self.verification.verified,
                games: self.total(),
                waiting: self.verification.away_matched,
            }
        } else {
            VerifiedNow::Known {
                verified: self.verification.verified,
                games: self.total(),
            }
        }
    }

    /// The first part of a read: every game waits for its catalogue results.
    /// The same games, by id, in the same order.
    pub(super) fn same_games_as(&self, other: &Library) -> bool {
        self.games.len() == other.games.len()
            && self
                .games
                .iter()
                .zip(&other.games)
                .all(|(a, b)| a.archive.id == b.archive.id)
    }
    pub(super) fn mark_checks_pending(&mut self) {
        self.pending_checks = true;
        for game in &mut self.games {
            game.checks_pending = true;
        }
    }

    /// The split made again from `renames` (the checked answer): every row
    /// this library holds, listed, older location or retired, is placed
    /// again, so none is lost and none is listed twice.
    pub(super) fn split_again(
        &mut self,
        renames: &[(std::path::PathBuf, std::path::PathBuf)],
        configured_sources: Option<&std::collections::HashSet<i64>>,
        unanswered: &HashSet<i64>,
        is_absent: impl Fn(&std::path::Path) -> bool,
    ) {
        let archives: Vec<PersistedArchive> = (self.games.iter())
            .chain(&self.historical)
            .chain(&self.retired)
            .map(|game| game.archive.clone())
            .collect();
        self.take_split(Self::split(
            archives,
            renames,
            configured_sources,
            unanswered,
            is_absent,
        ));
    }

    /// Takes over where the collection's count `made` places each game, so the
    /// lists say what Identify Games and Rename Games say.
    pub(super) fn take_counted(
        &mut self,
        made: u64,
        states: &HashMap<i64, archivefs_core::dat::game_check::GameState>,
    ) {
        for game in &mut self.games {
            game.counted = states
                .get(&game.archive.id)
                .and_then(archivefs_core::dat::game_check::GameState::open_state);
        }
        self.counted_from = made;
    }

    /// Takes the split of `rebuilt` (which rows are listed, older locations
    /// and retired rows, with their indexes), keeping everything else this
    /// library already holds. Every listed row again waits for its checks
    /// and storage; installed rows keep their last answer.
    pub(super) fn take_split(&mut self, rebuilt: Library) {
        let Library {
            games,
            by_id,
            by_platform,
            title_twins,
            platforms,
            platform_sources,
            attention,
            historical,
            historical_links,
            historical_of,
            retired,
            retired_reasons,
            retired_unanswered,
            ..
        } = rebuilt;
        self.games = games;
        self.counted_from = 0;
        self.by_id = by_id;
        self.by_platform = by_platform;
        self.title_twins = title_twins;
        self.copy_group.clear();
        self.copy_of.clear();
        self.platforms = platforms;
        self.platform_sources = platform_sources;
        self.attention = attention;
        self.historical = historical;
        self.historical_links = historical_links;
        self.historical_of = historical_of;
        self.retired = retired;
        self.retired_reasons = retired_reasons;
        self.retired_unanswered = retired_unanswered;
        for game in &mut self.games {
            game.installed_unchecked = self.installed.get(&game.archive.id).is_some_and(|row| {
                row.last_check == archivefs_core::InstalledCheck::CouldNotBeChecked
            });
        }
        self.mark_storage_pending();
        self.mark_checks_pending();
        self.verification = VerificationCounts::of(&self.games);
    }

    /// Storage not looked at yet (see [`Game::storage_pending`]).
    pub(super) fn mark_storage_pending(&mut self) {
        for game in &mut self.games {
            game.storage_pending = true;
        }
        // No count, colour or sentence about missing or away games until
        // storage has answered.
        self.known_missing.clear();
        self.unavailable.clear();
        self.storage_findings.clear();
        self.held_back.clear();
        for game in self.games.iter().filter(|game| game.may_be_missing()) {
            *self.held_back.entry(game.platform.clone()).or_default() += 1;
        }
        self.recount_updates_and_dlc();
    }

    /// Worked out where storage is set, never per frame.
    fn recount_updates_and_dlc(&mut self) {
        self.find_games_of_updates_and_dlc();
        self.updates_and_dlc.clear();
        for game in self.games.iter().filter(|game| !game.counts_as_a_game()) {
            let of = self
                .updates_and_dlc
                .entry(game.platform.clone())
                .or_default();
            if game.may_be_missing() {
                of.1 += 1;
            } else {
                of.0 += 1;
            }
        }
    }

    fn find_games_of_updates_and_dlc(&mut self) {
        self.under_game.clear();
        let title = |game: &Game| {
            switch_kind::wii_u_title(&game.archive.absolute_path, &game.platform)
                .filter(|_| game.platform == "WiiU")
        };
        let mut bases = HashMap::new();
        for (at, game) in self.games.iter().enumerate() {
            if let Some((switch_kind::SwitchKind::Base, half)) = title(game)
                && !game.may_be_missing()
            {
                bases.entry(half).or_insert(at);
            }
        }
        if bases.is_empty() {
            return;
        }
        for (at, game) in self.games.iter().enumerate() {
            if let Some((switch_kind::SwitchKind::Update | switch_kind::SwitchKind::Dlc, half)) =
                title(game)
                && let Some(base) = bases.get(&half)
            {
                self.under_game.insert(at, *base);
            }
        }
    }

    /// The updates and DLC of the game at `base`.
    pub(super) fn updates_and_dlc_of(&self, base: usize) -> impl Iterator<Item = &Game> {
        self.under_game
            .iter()
            .filter(move |(_, of)| **of == base)
            .filter_map(|(at, _)| self.games.get(*at))
    }

    /// `rows` without the updates and DLC whose game is among them.
    pub(super) fn with_updates_under_their_game(&self, rows: &[usize]) -> Vec<usize> {
        let bases: std::collections::HashSet<usize> = self.under_game.values().copied().collect();
        let listed: std::collections::HashSet<usize> = rows
            .iter()
            .copied()
            .filter(|at| bases.contains(at))
            .collect();
        rows.iter()
            .copied()
            .filter(|at| {
                self.under_game
                    .get(at)
                    .is_none_or(|base| !listed.contains(base))
            })
            .collect()
    }

    /// How many updates and DLC a list of `system` (of all: `None`) has beside
    /// its games.
    pub(super) fn updates_and_dlc(&self, system: Option<&str>, with_missing: bool) -> usize {
        self.updates_and_dlc
            .iter()
            .filter(|(name, _)| system.is_none_or(|system| system == name.as_str()))
            .map(|(_, (listed, missing))| listed + if with_missing { *missing } else { 0 })
            .sum()
    }

    /// ", plus 2 updates and DLC", to follow [`Self::total`].
    pub(super) fn plus_updates_and_dlc(&self) -> String {
        archivefs_core::dat::workflow_status::plus_updates_and_dlc(
            self.updates_and_dlc(None, false),
        )
    }

    /// The rest of the read failed: nothing is verified, nothing waits.
    /// Storage never looked at counts as not confirmed.
    pub(super) fn checks_failed(&mut self) {
        if self.games.iter().any(|game| game.storage_pending) {
            self.set_storage(&[FolderFinding {
                folder: "/".into(),
                state: FolderState::NotConfirmed,
            }]);
        }
        self.checks_done();
        self.results_failed = true;
        self.verification = VerificationCounts::of(&self.games);
        self.verification.unavailable = true;
    }

    /// Only part of the library loaded: catalogue results were not read.
    pub fn results_failed(&self) -> bool {
        self.results_failed
    }

    /// The catalogue results are in (applied by the rest of the read).
    pub(super) fn checks_done(&mut self) {
        self.pending_checks = false;
        for game in &mut self.games {
            game.checks_pending = false;
        }
    }

    pub fn new(archives: Vec<PersistedArchive>) -> Self {
        Self::with_history_retiring(archives, &[], None, |_| false)
    }

    /// Builds the library from every persisted row. `renames` are EmuWiz's own
    /// applied rename moves and `configured_sources` the sources still in the
    /// configuration (`None`: all of them); both are evidence that an old row has
    /// been replaced. Nothing is deleted: replaced rows move to
    /// [`Self::historical`].
    #[cfg(test)]
    pub fn with_history(
        archives: Vec<PersistedArchive>,
        renames: &[(std::path::PathBuf, std::path::PathBuf)],
        configured_sources: Option<&std::collections::HashSet<i64>>,
    ) -> Self {
        Self::with_history_retiring(archives, renames, configured_sources, |_| false)
    }

    /// [`Self::with_history`], also moving rows of sources that are no longer
    /// configured to [`Self::retired`] when `is_absent` reports their old path
    /// gone and no current row replaces them. Nothing is deleted.
    pub fn with_history_retiring(
        archives: Vec<PersistedArchive>,
        renames: &[(std::path::PathBuf, std::path::PathBuf)],
        configured_sources: Option<&std::collections::HashSet<i64>>,
        is_absent: impl Fn(&std::path::Path) -> bool,
    ) -> Self {
        Self::split(
            archives,
            renames,
            configured_sources,
            &HashSet::new(),
            is_absent,
        )
    }

    /// [`Self::with_history_retiring`]; the rows of `unanswered` (records of a
    /// removed folder whose storage gave no answer) are set aside with the
    /// retired ones, as every other page leaves them out
    /// ([`archivefs_core::record_standing`]).
    fn split(
        archives: Vec<PersistedArchive>,
        renames: &[(std::path::PathBuf, std::path::PathBuf)],
        configured_sources: Option<&std::collections::HashSet<i64>>,
        unanswered: &HashSet<i64>,
        is_absent: impl Fn(&std::path::Path) -> bool,
    ) -> Self {
        use archivefs_core::catalogue_supersession as supersession;
        let links = supersession::hiding_supersessions(&archives, renames, configured_sources);
        let retired_reasons: HashMap<i64, supersession::Retirement> = configured_sources
            .map(|configured| {
                supersession::retire_absent_old_location_rows(
                    &archives, &links, configured, is_absent,
                )
                .into_iter()
                .collect()
            })
            .unwrap_or_default();
        let (retired, archives): (Vec<_>, Vec<_>) = archives.into_iter().partition(|archive| {
            retired_reasons.contains_key(&archive.id)
                || (unanswered.contains(&archive.id) && !links.contains_key(&archive.id))
        });
        let retired_unanswered = retired
            .iter()
            .map(|archive| archive.id)
            .filter(|id| !retired_reasons.contains_key(id))
            .collect();
        let (old, current): (Vec<_>, Vec<_>) = archives
            .into_iter()
            .partition(|archive| links.contains_key(&archive.id));
        let platform_projection = project_platforms(&current);
        let mut games: Vec<_> = current.into_iter().map(Game::from_archive).collect();
        games.sort_by_cached_key(|game| (game.title.to_lowercase(), game.archive.id));
        let mut historical: Vec<_> = old.into_iter().map(Game::from_archive).collect();
        historical.sort_by_cached_key(|game| game.archive.id);
        let mut retired: Vec<_> = retired.into_iter().map(Game::from_archive).collect();
        retired.sort_by_cached_key(|game| game.archive.id);
        let mut library = Self {
            games,
            historical,
            retired,
            retired_reasons,
            retired_unanswered,
            ..Self::default()
        };
        library.platforms = platform_projection
            .into_iter()
            .map(|(platform, projection)| (platform, projection.total))
            .collect();
        let mut first_title = HashMap::new();
        for (index, game) in library.games.iter().enumerate() {
            library
                .by_platform
                .entry(game.platform.clone())
                .or_default()
                .push(index);
            if let Some(other) = first_title.insert(game.title.as_str(), game.archive.id)
                && other != game.archive.id
            {
                library.title_twins.insert(other);
                library.title_twins.insert(game.archive.id);
            }
            library.by_id.insert(game.archive.id, index);
            let root = game
                .archive
                .absolute_path
                .ancestors()
                .nth(game.archive.relative_path.components().count())
                .unwrap_or(&game.archive.absolute_path)
                .to_path_buf();
            *library
                .platform_sources
                .entry(game.platform.clone())
                .or_default()
                .entry((game.archive.source_folder_id, root))
                .or_default() += 1;
            library.attention += usize::from(game.attention);
        }
        library.set_storage(&[]);
        for (index, game) in library.historical.iter().enumerate() {
            if let Some(link) = links.get(&game.archive.id) {
                library.historical_links.insert(
                    game.archive.id,
                    HistoricalLink {
                        current_id: link.current_id,
                        evidence: link.evidence,
                    },
                );
                library
                    .historical_of
                    .entry(link.current_id)
                    .or_default()
                    .push(index);
            }
        }
        library
    }

    /// The id to show for a catalogue id: an old row's id becomes its current
    /// row's id, every other id is unchanged.
    pub fn resolve(&self, id: i64) -> i64 {
        self.historical_links
            .get(&id)
            .map_or(id, |link| link.current_id)
    }

    /// Older-location rows that a current game replaces, for Advanced details.
    pub fn historical_for(&self, current_id: i64) -> impl Iterator<Item = &Game> {
        self.historical_of
            .get(&current_id)
            .into_iter()
            .flatten()
            .filter_map(|index| self.historical.get(*index))
    }
    pub fn game(&self, id: i64) -> Option<&Game> {
        self.by_id.get(&id).and_then(|index| self.games.get(*index))
    }
    /// The games whose files are the player's own, for every tool that
    /// plans a change to files (organise, rename, duplicates, clean-up,
    /// checks that read or hash). Installed games are never among them.
    pub fn file_games(&self) -> Vec<Game> {
        self.games
            .iter()
            .filter(|game| !game.is_installed_game())
            .cloned()
            .collect()
    }
    /// Groups records of one system that are provably the same file (same recorded SHA-1 and size), so the list shows one card for them. A record that is missing, another
    /// release, a pack of other contents or a record without an exact match is never grouped.
    pub(super) fn group_identical_copies(&mut self) {
        let groups = identical_copy_groups(&self.games);
        self.copy_group.clear();
        self.copy_of.clear();
        for game in &mut self.games {
            game.copies = 0;
        }
        for members in groups {
            let lead = members[0];
            for &other in &members[1..] {
                self.copy_of.insert(other, lead);
            }
            if let Some(&index) = self.by_id.get(&lead) {
                self.games[index].copies = members.len() as u32;
            }
            self.copy_group.insert(lead, members);
        }
    }
    /// Where each copy of a game is, in words: "in the folder" or "in the collection".
    pub(super) fn copy_places(&self, lead: i64) -> Vec<(i64, &'static str)> {
        self.copy_group
            .get(&lead)
            .into_iter()
            .flatten()
            .filter_map(|id| self.by_id.get(id).map(|&index| (*id, &self.games[index])))
            .map(|(id, game)| (id, copy_place(game)))
            .collect()
    }
    /// The other copies on a lead's card, each with words saying where it is and what is known of
    /// it ("in the collection · Previously matched"): the card's buttons open each one's own page.
    pub(super) fn other_copies(&self, lead: i64) -> Vec<(i64, String)> {
        self.copy_group
            .get(&lead)
            .into_iter()
            .flatten()
            .filter(|id| **id != lead)
            .filter_map(|id| self.by_id.get(id).map(|&index| (*id, &self.games[index])))
            .map(|(id, game)| (id, format!("{} · {}", copy_place(game), game.status())))
            .collect()
    }
    pub(super) fn has_title_twin(&self, id: i64) -> bool {
        self.title_twins.contains(&id)
    }
    /// The number of games the person has, the same on every page: without the
    /// ones known to be missing, which are listed only on request, and without
    /// updates and DLC, which are said beside it.
    pub fn total(&self) -> usize {
        self.games
            .len()
            .saturating_sub(self.left_out(None) + self.updates_and_dlc(None, false))
    }
    /// How many games of `system` (of all of them: `None`) a list leaves out
    /// as missing.
    pub(super) fn left_out(&self, system: Option<&str>) -> usize {
        let of = |counts: &BTreeMap<String, usize>| match system {
            Some(system) => counts.get(system).copied().unwrap_or(0),
            None => counts.values().sum(),
        };
        of(&self.known_missing) + of(&self.held_back)
    }
    /// [`Self::total`] system by system.
    pub(super) fn totals(&self) -> impl Iterator<Item = (&String, usize)> {
        self.systems(false)
    }
    /// The systems, each with the number of games a list of it has (its
    /// updates and DLC, listed too, are not in the number).
    /// `with_missing`: the list has the missing ones too
    /// ([`Filter::shows_missing`]).
    pub(super) fn systems(&self, with_missing: bool) -> impl Iterator<Item = (&String, usize)> {
        self.platforms.iter().map(move |(name, all)| {
            let missing = match with_missing {
                true => 0,
                false => self.left_out(Some(name)),
            };
            let extra = self.updates_and_dlc(Some(name), with_missing);
            (name, all.saturating_sub(missing + extra))
        })
    }
    /// Games on a drive that is not connected, with and without a saved match
    /// (see [`VerificationCounts::away`]): worked out here, never per frame.
    pub(super) fn recount_away(&mut self) {
        let (mut away, mut matched, mut disconnected, mut silent) = (0, 0, 0, 0);
        for game in self.games.iter().filter(|game| game.counts_as_a_game()) {
            if game.storage_away() {
                away += 1;
                matched += usize::from(game.waits_for_its_drive());
            }
            disconnected += usize::from(game.storage_disconnected());
            silent += usize::from(game.storage_silent());
        }
        self.verification.away = away;
        self.verification.away_matched = matched;
        self.verification.disconnected = disconnected;
        self.verification.silent = silent;
    }
    /// [`Self::systems`] for choosing one: the most games first, and none that
    /// would open an empty list, except `chosen`.
    pub(super) fn systems_to_choose(
        &self,
        with_missing: bool,
        chosen: &str,
    ) -> Vec<(String, usize)> {
        let mut systems: Vec<(String, usize)> = self
            .systems(with_missing)
            .filter(|(name, count)| {
                *count > 0 || *name == chosen || self.updates_and_dlc(Some(name), with_missing) > 0
            })
            .map(|(name, count)| (name.clone(), count))
            .collect();
        systems.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        systems
    }
    /// The number of records of a system, for a place that works on all of
    /// them on purpose: it says so when some are missing.
    /// The system's games whose file is not marked missing, for Rename Games.
    pub(super) fn present_of(&self, system: &str) -> String {
        let all = self.platforms.get(system).copied().unwrap_or(0);
        let missing = self.known_missing.get(system).copied().unwrap_or(0);
        super::browse_play::thousands(all.saturating_sub(missing))
    }

    pub(super) fn all_of(&self, system: &str) -> String {
        let all = self.platforms.get(system).copied().unwrap_or(0);
        let missing = self.known_missing.get(system).copied().unwrap_or(0);
        format!(
            "{}{}",
            super::browse_play::thousands(all),
            including_missing(missing)
        )
    }
    /// Marks games on storage that cannot be relied on now.
    pub fn set_storage(&mut self, findings: &[FolderFinding]) {
        self.known_missing.clear();
        self.held_back.clear();
        self.unavailable.clear();
        for game in &mut self.games {
            game.storage_pending = false;
        }
        let mut affected = vec![0; findings.len()];
        for game in &mut self.games {
            let path = &game.archive.absolute_path;
            let finding = archivefs_core::catalogue_health::finding_at(path, findings);
            game.storage = finding.map(|(_, state)| state);
            if let Some((at, _)) = finding
                && game.not_here().is_some()
            {
                affected[at] += 1;
            }
            let counts = match game.not_here() {
                None => continue,
                Some(_) if game.known_missing() => &mut self.known_missing,
                Some(_) => &mut self.unavailable,
            };
            *counts.entry(game.platform.clone()).or_default() += 1;
        }
        self.recount_away();
        self.recount_updates_and_dlc();
        self.storage_findings = findings
            .iter()
            .cloned()
            .zip(affected)
            .filter(|(_, games)| *games > 0)
            .collect();
    }
    /// [`Self::filter`] over `members` only, in title order: walks the members,
    /// not the library.
    pub(super) fn filter_members(
        &self,
        filter: &Filter,
        members: &std::collections::HashSet<i64>,
    ) -> Vec<usize> {
        // Same matching as `filter`: every word, in any order.
        let needle = filter.search.trim().to_lowercase();
        let words: Vec<&str> = needle.split_whitespace().collect();
        let mut indices: Vec<usize> = members
            .iter()
            .filter_map(|id| self.by_id.get(id).copied())
            .filter(|index| {
                let game = &self.games[*index];
                (filter.platform.is_empty() || game.platform == filter.platform)
                    && filter.admits_before_check(game)
                    && (!filter.installed_only || game.is_installed_game())
                    && (!filter.unverified_only || !game.identified)
                    && words.iter().all(|word| game.search.contains(word))
            })
            .collect();
        self.drop_installed_twins(filter, &mut indices);
        indices.sort_unstable();
        indices
    }
    pub fn filter(&self, filter: &Filter) -> Vec<usize> {
        // Every word must appear in the title or system, in any order, so
        // "zelda link" finds "Legend of Zelda, The - A Link to the Past".
        let needle = filter.search.trim().to_lowercase();
        let words: Vec<&str> = needle.split_whitespace().collect();
        let matches = |game: &Game| {
            filter.admits_before_check(game)
                && !self.copy_of.contains_key(&game.archive.id)
                && (!filter.installed_only || game.is_installed_game())
                && (filter.shows_missing() || !game.may_be_missing())
                && (!filter.unverified_only || !game.identified)
                && words.iter().all(|word| game.search.contains(word))
        };
        let mut indices: Vec<usize> = if filter.platform.is_empty() {
            self.games
                .iter()
                .enumerate()
                .filter(|(_, game)| matches(game))
                .map(|(index, _)| index)
                .collect()
        } else {
            self.by_platform
                .get(&filter.platform)
                .into_iter()
                .flatten()
                .copied()
                .filter(|index| matches(&self.games[*index]))
                .collect()
        };
        self.drop_installed_twins(filter, &mut indices);
        sort_indices(&self.games, &mut indices, filter.sort);
        indices
    }
    /// One card per game: takes a package out of `indices` when the
    /// installed game it belongs to is in the same list. A package whose
    /// installed game is not listed here (filtered out, removed from EmuWiz)
    /// stays.
    fn drop_installed_twins(&self, filter: &Filter, indices: &mut Vec<usize>) {
        if filter.installed_twins.is_empty() {
            return;
        }
        let listed: std::collections::HashSet<i64> = indices
            .iter()
            .map(|index| &self.games[*index])
            .filter(|game| game.is_installed_game())
            .map(|game| game.archive.id)
            .collect();
        if listed.is_empty() {
            return;
        }
        indices.retain(|index| {
            filter
                .installed_twins
                .get(&self.games[*index].archive.id)
                .is_none_or(|installed| !listed.contains(installed))
        });
    }

    /// How many of `indices` have no value for `sort`'s key, so the toolbar
    /// can say why they are at the end. Zero for orders every game can use.
    pub fn missing_sort_value(&self, indices: &[usize], sort: SortOrder) -> usize {
        indices
            .iter()
            .filter(|index| {
                self.games
                    .get(**index)
                    .is_some_and(|game| sort.value_missing(game))
            })
            .count()
    }
}

/// A sort key that puts a missing value after every present one, then falls
/// back to the catalogue (title) position.
fn missing_last<T: Ord>(value: Option<T>, position: usize) -> (bool, Option<T>, usize) {
    (value.is_none(), value, position)
}

fn release_year(game: &Game) -> Option<u16> {
    game.screenscraper
        .as_ref()
        .and_then(|enrichment| enrichment.values.release_year)
}

/// Orders filtered `indices` for `sort`. `games` is already in title order
/// (then id), and every comparison falls back to that position, so equal keys
/// keep a stable, repeatable order. Games without the sorted value (no release
/// year, size or file date; unknown system) always come last, in title order,
/// whichever direction is chosen.
fn sort_indices(games: &[Game], indices: &mut [usize], sort: SortOrder) {
    use std::cmp::Reverse;
    match sort {
        // The catalogue order is already title A-Z.
        SortOrder::TitleAsc => indices.sort_unstable(),
        SortOrder::TitleDesc => indices.sort_by_cached_key(|index| {
            let game = &games[*index];
            (Reverse(game.title.to_lowercase()), game.archive.id)
        }),
        SortOrder::System => indices.sort_by_cached_key(|index| {
            let game = &games[*index];
            (
                game.platform == UNKNOWN_PLATFORM,
                game.platform.to_lowercase(),
                *index,
            )
        }),
        SortOrder::YearNewest => {
            indices.sort_by_key(|index| {
                missing_last(release_year(&games[*index]).map(Reverse), *index)
            });
        }
        SortOrder::YearOldest => {
            indices.sort_by_key(|index| missing_last(release_year(&games[*index]), *index));
        }
        SortOrder::FileNewest => indices.sort_by_key(|index| {
            missing_last(
                games[*index]
                    .archive
                    .modified_time_unix_seconds
                    .map(Reverse),
                *index,
            )
        }),
        SortOrder::LargestFirst => indices.sort_by_key(|index| {
            missing_last(games[*index].archive.size_bytes.map(Reverse), *index)
        }),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SavedFilter")]
pub(super) struct Filter {
    pub search: String,
    pub platform: String,
    pub readiness: ReadinessFilter,
    /// Blue's Browse & Play also folds finished launch checks into the
    /// readiness views; the classic Library does not.
    #[serde(skip)]
    pub cache_aware: bool,
    pub unverified_only: bool,
    pub list: bool,
    /// Also list games whose files are known to be missing. Off by default and
    /// then not written.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub show_missing: bool,
    /// Only games an emulator already has installed. A choice for this
    /// session: never written, so a saved view stays readable by every
    /// EmuWiz version.
    #[serde(skip)]
    pub installed_only: bool,
    /// One card per game: a package file of the Library (key) that is the
    /// same game as an installed entry (value) is not listed beside that
    /// entry. Worked out after each load from the packages' own headers;
    /// never written.
    #[serde(skip)]
    pub installed_twins: std::sync::Arc<std::collections::HashMap<i64, i64>>,
    /// Browse order. Saved with the view, so the Library opens as it was
    /// left. The default is not written, so a first-start save is unchanged.
    #[serde(skip_serializing_if = "SortOrder::is_default")]
    pub sort: SortOrder,
}

/// What a saved `gui-v2.json` may hold, including files written before the
/// readiness views replaced `attention_only`. Loading only: saves always use
/// [`Filter`].
#[derive(Default, Deserialize)]
#[serde(default)]
struct SavedFilter {
    search: String,
    platform: String,
    readiness: Option<ReadinessFilter>,
    attention_only: bool,
    unverified_only: bool,
    list: bool,
    show_missing: bool,
    sort: SortOrder,
}

impl From<SavedFilter> for Filter {
    fn from(saved: SavedFilter) -> Self {
        let older_view = if saved.attention_only {
            ReadinessFilter::NeedsAttention
        } else {
            ReadinessFilter::All
        };
        Self {
            search: saved.search,
            platform: saved.platform,
            readiness: saved.readiness.unwrap_or(older_view),
            cache_aware: false,
            unverified_only: saved.unverified_only,
            list: saved.list,
            show_missing: saved.show_missing,
            installed_only: false,
            installed_twins: std::sync::Arc::default(),
            sort: saved.sort,
        }
    }
}

/// The Library's browse orders. Title A-Z is the catalogue's own order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) enum SortOrder {
    #[default]
    TitleAsc,
    TitleDesc,
    System,
    YearNewest,
    YearOldest,
    FileNewest,
    LargestFirst,
}

impl SortOrder {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub const ALL: [Self; 7] = [
        Self::TitleAsc,
        Self::TitleDesc,
        Self::System,
        Self::YearNewest,
        Self::YearOldest,
        Self::FileNewest,
        Self::LargestFirst,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::TitleAsc => "Title A–Z",
            Self::TitleDesc => "Title Z–A",
            Self::System => "System",
            Self::YearNewest => "Release year, newest",
            Self::YearOldest => "Release year, oldest",
            Self::FileNewest => "File date, newest",
            Self::LargestFirst => "Size, largest",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::TitleAsc | Self::TitleDesc => "Alphabetical by title.",
            Self::System => "Grouped by system, then by title. Unknown system comes last.",
            Self::YearNewest | Self::YearOldest => {
                "Uses the release year from accepted game info. Games without one come last, by title."
            }
            Self::FileNewest => {
                "Uses the file's last-changed date from the last scan. Games without one come last."
            }
            Self::LargestFirst => {
                "Uses the file size from the last scan. Games without one come last."
            }
        }
    }

    /// What a game without this order's value is missing, for the toolbar
    /// note; `None` when every game has a value.
    pub fn missing_noun(self) -> Option<&'static str> {
        match self {
            Self::TitleAsc | Self::TitleDesc => None,
            Self::System => Some("no known system"),
            Self::YearNewest | Self::YearOldest => Some("no release year"),
            Self::FileNewest => Some("no file date"),
            Self::LargestFirst => Some("no size"),
        }
    }

    fn value_missing(self, game: &Game) -> bool {
        match self {
            Self::TitleAsc | Self::TitleDesc => false,
            Self::System => game.platform == UNKNOWN_PLATFORM,
            Self::YearNewest | Self::YearOldest => release_year(game).is_none(),
            Self::FileNewest => game.archive.modified_time_unix_seconds.is_none(),
            Self::LargestFirst => game.archive.size_bytes.is_none(),
        }
    }
}

/// The Library's readiness views. Ready is answered only from checks that
/// have already finished; nothing is planned in bulk to fill it in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum ReadinessFilter {
    #[default]
    All,
    Ready,
    NeedsAttention,
    NotChecked,
}

impl ReadinessFilter {
    pub const ALL: [Self; 4] = [
        Self::All,
        Self::Ready,
        Self::NeedsAttention,
        Self::NotChecked,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Ready => "Ready",
            Self::NeedsAttention => "Needs attention",
            Self::NotChecked => "Launch not checked",
        }
    }

    /// For a filter row too narrow for `label`; its hint says "launch".
    pub fn short_label(self) -> &'static str {
        match self {
            Self::NotChecked => "Not checked",
            other => other.label(),
        }
    }
}

impl Filter {
    /// Entering a platform is a fresh browse intent, not an old problem/search view.
    pub fn select_platform(&mut self, platform: String) {
        self.platform = platform;
        self.search.clear();
        self.readiness = ReadinessFilter::All;
        self.unverified_only = false;
    }

    /// Missing games are listed when asked for, and in Needs attention.
    pub fn shows_missing(&self) -> bool {
        self.show_missing || self.readiness == ReadinessFilter::NeedsAttention
    }

    /// Whether the catalogue-only part of the filter keeps `game`. Views that
    /// read the readiness cache are a superset here; `matches` is final.
    fn admits_before_check(&self, game: &Game) -> bool {
        match self.readiness {
            ReadinessFilter::All => true,
            ReadinessFilter::NeedsAttention => game.attention || self.cache_aware,
            ReadinessFilter::Ready | ReadinessFilter::NotChecked => !game.attention,
        }
    }

    /// True when the final list also depends on the readiness cache.
    pub fn uses_cache(&self) -> bool {
        match self.readiness {
            ReadinessFilter::All => false,
            ReadinessFilter::NeedsAttention => self.cache_aware,
            ReadinessFilter::Ready | ReadinessFilter::NotChecked => true,
        }
    }
}

/// What a finished launch check said. Unknown is never stored: a game with no
/// entry is Not checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CheckedReadiness {
    Ready,
    /// A finished negative result, with the card's own label for the reason.
    NotReady(&'static str),
}

impl CheckedReadiness {
    /// The finished answer on a compact readiness card, or `None` when the
    /// card is still checking, stale or partial (unknown is never a result).
    pub fn from_compact(view: &super::launch_readiness_summary::CompactReadiness) -> Option<Self> {
        use super::launch_readiness_summary::ReadinessPresentationState as State;
        // A disc in an archive is asked when "Play from archive" is pressed:
        // neither ready nor a problem until then.
        if view.pending || view.spinner || view.tone == State::InArchive {
            return None;
        }
        Some(match view.tone {
            State::Ready | State::ReadyWithWarnings => Self::Ready,
            _ => Self::NotReady(view.badge),
        })
    }
}

/// The file facts a result was taken against. A result whose facts no longer
/// match the catalogue row describes an older file and is ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fingerprint {
    size: Option<u64>,
    modified: Option<i64>,
    health: String,
}

impl Fingerprint {
    fn of(game: &Game) -> Self {
        Self {
            size: game.archive.size_bytes,
            modified: game.archive.modified_time_unix_seconds,
            health: game.archive.last_known_health.clone(),
        }
    }
}

/// Finished per-game launch-check results, kept while browsing.
#[derive(Clone, Debug, Default)]
pub(super) struct ReadinessCache {
    entries: std::collections::HashMap<i64, (CheckedReadiness, Fingerprint)>,
    version: u64,
}

impl ReadinessCache {
    /// Record a finished answer for `game`, or forget it with `None` when the
    /// latest answer is unknown (checking, stale, partial).
    pub fn record(&mut self, game: &Game, result: Option<CheckedReadiness>) {
        let id = game.archive.id;
        let entry = result.map(|result| (result, Fingerprint::of(game)));
        if self.entries.get(&id) == entry.as_ref() {
            return;
        }
        match entry {
            Some(entry) => self.entries.insert(id, entry),
            None => self.entries.remove(&id),
        };
        self.version += 1;
    }
    /// Record a background answer only where no current answer exists, so a
    /// background check never replaces a foreground one.
    pub fn record_background(&mut self, game: &Game, result: CheckedReadiness) {
        if self.get(game).is_none() {
            self.record(game, Some(result));
        }
    }
    pub fn clear(&mut self) {
        if !self.entries.is_empty() {
            self.entries.clear();
            self.version += 1;
        }
    }
    /// The stored answer, only while it still matches the catalogue row.
    pub fn get(&self, game: &Game) -> Option<CheckedReadiness> {
        self.entries
            .get(&game.archive.id)
            .filter(|(_, print)| *print == Fingerprint::of(game))
            .map(|(result, _)| *result)
    }
    /// The reason label of a current Not ready result for a game the catalogue
    /// does not already flag.
    pub fn not_ready_reason(&self, game: &Game) -> Option<&'static str> {
        match self.get(game) {
            Some(CheckedReadiness::NotReady(reason)) if !game.attention => Some(reason),
            _ => None,
        }
    }
    pub fn version(&self) -> u64 {
        self.version
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// The four-way readiness view. A catalogue problem is always Needs
/// attention. Otherwise a cached Ready is Ready, a cached Not ready is Needs
/// attention, and a game with no current answer is Not checked.
pub(super) fn matches(game: &Game, filter: &Filter, cache: &ReadinessCache) -> bool {
    let checked = if game.attention {
        None
    } else {
        cache.get(game)
    };
    match filter.readiness {
        ReadinessFilter::All => true,
        ReadinessFilter::NeedsAttention => {
            game.attention
                || (filter.cache_aware && matches!(checked, Some(CheckedReadiness::NotReady(_))))
        }
        ReadinessFilter::Ready => checked == Some(CheckedReadiness::Ready),
        ReadinessFilter::NotChecked => !game.attention && checked.is_none(),
    }
}

pub(super) type SharedLibrary = Arc<Library>;

impl Library {
    /// Hands the launch side this library's multi-disc sets, the scan record
    /// of their discs and the verified files of their CUE discs. Call it on
    /// the UI thread whenever the shown library is replaced.
    pub(super) fn publish_launch_media(&self) {
        crate::multidisc_launch_view::publish_blue_library_media(
            crate::multidisc_launch_view::LibraryMedia::new(
                self.saved_media_sets.clone(),
                self.games.iter().map(|game| &game.archive),
                &self.saved_disc_files,
            ),
        );
    }
}

/// The one file a record stands for: its current exact match's SHA-1 and size, otherwise the SHA-1
/// and size it was recorded with when it is Previously matched (or verified this session) on
/// storage that cannot show a replaced file. Never a name, a size or a date alone; none when a
/// SHA-1 is missing. This is what the grouping of copies and the sharing of covers go by.
pub(super) fn copy_key(game: &Game) -> Option<(String, u64)> {
    use archivefs_core::WeakStorageOutcome as O;
    if let Some(key) = super::media_sources::exact_file_key(game.dat_exact_hashes.as_ref()) {
        return Some(key);
    }
    let weak = game.weak_storage.as_ref()?;
    match weak.outcome {
        O::PreviouslyMatched | O::VerifiedThisSession => {
            super::media_sources::exact_file_key(weak.recorded.as_ref())
        }
        O::NotMatched | O::NeedsReview => None,
    }
}

/// Records of one system that are the same file, each group sorted with the lead first (the lowest
/// id, so the loose file that was catalogued first stands for the rest).
pub(super) fn identical_copy_groups(games: &[Game]) -> Vec<Vec<i64>> {
    let mut by_file: HashMap<(String, String, u64), Vec<i64>> = HashMap::new();
    for game in games.iter().filter(|game| !game.may_be_missing()) {
        if let Some((sha1, size)) = copy_key(game) {
            by_file
                .entry((game.platform.clone(), sha1, size))
                .or_default()
                .push(game.archive.id);
        }
    }
    let mut groups: Vec<Vec<i64>> = by_file
        .into_values()
        .filter(|ids| ids.len() > 1)
        .map(|mut ids| {
            ids.sort_unstable();
            ids
        })
        .collect();
    groups.sort_unstable();
    groups
}

/// "in the collection" for a file inside a mounted collection, otherwise "in the folder".
fn copy_place(game: &Game) -> &'static str {
    let path = game.archive.absolute_path.to_string_lossy().to_lowercase();
    if path.contains("/ratarmount/") || game.archive.archive_kind.contains("mount") {
        "in the collection"
    } else {
        "in the folder"
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Filter, Game, Library, NOT_MATCHED, PREVIOUSLY_MATCHED, VERIFIED_THIS_SESSION,
        VerificationCounts, canonical_platform_name, identical_copy_groups,
    };
    use archivefs_core::PersistedArchive;

    #[test]
    fn the_breakdown_lines_always_add_up_to_every_record() {
        let mut library = super::Library::default();
        for id in 0..10 {
            let mut archive = fixture_archive();
            archive.id = id;
            library.games.push(Game::from_archive(archive));
        }
        for id in 10..13 {
            let mut archive = fixture_archive();
            archive.id = id;
            library.historical.push(Game::from_archive(archive));
        }
        let mut removed = fixture_archive();
        removed.id = 20;
        library.retired.push(Game::from_archive(removed));
        library.known_missing.insert("NES".into(), 2);
        library.unavailable.insert("NES".into(), 1);
        // Missing hidden (2), search/system hid 3, grouping folded 1, 4 shown.
        let hidden = library.breakdown(5, 4, false);
        assert_eq!(hidden.records, 14);
        assert_eq!(hidden.missing_hidden, 2);
        assert_eq!(hidden.filtered, 3);
        assert_eq!(hidden.grouped, 1);
        assert_eq!(hidden.shown, 4);
        assert_eq!(hidden.accounted(), hidden.records);
        // Two of the three hidden are second copies of a file with its own card.
        library.copy_of.insert(2, 1);
        library.copy_of.insert(3, 1);
        let with_copies = library.breakdown(5, 4, false);
        assert_eq!((with_copies.copies, with_copies.filtered), (2, 1));
        assert_eq!(with_copies.accounted(), with_copies.records);
        library.copy_of.clear();
        // Showing missing games: nothing is hidden for that reason.
        let listed = library.breakdown(10, 10, true);
        assert_eq!(
            (listed.missing_hidden, listed.filtered, listed.grouped),
            (0, 0, 0)
        );
        assert_eq!(listed.accounted(), listed.records);
        // The number of games every page names is what is left of the records.
        let kept_aside = hidden.missing_hidden + hidden.older_versions + hidden.removed_locations;
        assert_eq!(library.total(), hidden.records - kept_aside);
        assert_eq!(listed.unreachable, 1);
        // Impossible inputs never make a line negative or break the sum.
        let odd = library.breakdown(99, 200, false);
        assert_eq!(odd.accounted(), odd.records);
    }

    #[test]
    fn card_titles_lose_extensions_tags_and_whdload_versions_only() {
        for (title, platform, shown) in [
            ("Turbo Comet.md", "MegaDrive", "Turbo Comet"),
            (
                "Star Harbour (USA) (Rev A).BIN",
                "Atari 2600",
                "Star Harbour",
            ),
            ("Moss Kingdom [FD] [Set 2]", "Sharp X68000", "Moss Kingdom"),
            ("CloudRacers_v1.1_1644.hdf", "Amiga", "Cloud Racers"),
            ("1000ccComet_v1.0", "Amiga", "1000cc Comet"),
            ("RobotGarden2_v2.0_AGA", "Amiga", "Robot Garden 2"),
            // Not touched: no such ending, or nothing would be left.
            ("Dr. Comet", "SNES", "Dr. Comet"),
            ("(Untitled)", "SNES", "(Untitled)"),
            ("Comet_v2 demo", "SNES", "Comet_v2 demo"),
            ("Smile :)", "SNES", "Smile :)"),
            (
                "000400000015CE00 Gunman Clive 2 (CTR-N-JWGP) (v1.1.0) (E)",
                "Nintendo 3DS",
                "Gunman Clive 2",
            ),
            // The ID stays when there is no name after it, or on other systems.
            ("000400000015CE00", "Nintendo 3DS", "000400000015CE00"),
            ("000400000015CE00 Name", "SNES", "000400000015CE00 Name"),
        ] {
            assert_eq!(super::clean_title(title, platform), shown);
        }
    }

    #[test]
    fn a_3ds_list_title_drops_only_the_leading_title_id() {
        let mut archive = PersistedArchive {
            display_name: "000400000015CE00 Gunman Clive 2 (CTR-N-JWGP) (E)".into(),
            platform: Some("Nintendo 3DS".into()),
            ..crate::gui_v2::tests::archive(1, "x", Some("Nintendo 3DS"))
        };
        archive.display_name = "000400000015CE00 Gunman Clive 2 (CTR-N-JWGP) (E)".into();
        let game = Game::from_archive(archive);
        // Tags stay in a list row; the stored title, which renames and
        // comparisons use, keeps the ID.
        assert_eq!(game.list_title(), "Gunman Clive 2 (CTR-N-JWGP) (E)");
        assert_eq!(
            game.title,
            "000400000015CE00 Gunman Clive 2 (CTR-N-JWGP) (E)"
        );
        assert_eq!(game.shown_title(), "Gunman Clive 2");
    }

    #[test]
    fn scummvm_aliases_project_to_the_canonical_selector_identity() {
        for alias in ["scumm", "scummvm", "sci", "sierrasci"] {
            assert_eq!(canonical_platform_name(Some(alias)), "ScummVM");
        }
    }

    #[test]
    fn dos_does_not_project_as_scummvm() {
        assert_eq!(canonical_platform_name(Some("DOS")), "DOS");
    }

    fn fixture_archive() -> PersistedArchive {
        PersistedArchive {
            id: 7,
            source_folder_id: 1,
            relative_path: "unknown.zip".into(),
            absolute_path: "/fixture/unknown.zip".into(),
            archive_kind: "zip".into(),
            display_name: "Unknown".into(),
            normalized_name: "unknown".into(),
            size_bytes: Some(1),
            modified_time_unix_seconds: Some(1),
            platform: Some("SNES".into()),
            platform_source: Some("fixture".into()),
            last_known_health: "pending".into(),
            last_seen_at: "fixture".into(),
            last_verified_missing_at: None,
            identity_report: None,
        }
    }

    /// The real NightFire shape: the loose file has a current exact match, the same ROM inside a
    /// mounted collection is only Previously matched with the same recorded SHA-1 and size.
    fn recorded_pair(
        loose_sha1: Option<&str>,
        recorded_sha1: Option<&str>,
        recorded_size: Option<u64>,
        outcome: archivefs_core::WeakStorageOutcome,
        recorded_platform: &str,
    ) -> Vec<Game> {
        use archivefs_core::WeakStorageMatch;
        use archivefs_core::dat::library_identity_summary::LibraryItemHashes;
        let hashes = |sha1: Option<&str>, size: Option<u64>| LibraryItemHashes {
            size_bytes: size,
            sha1: sha1.map(str::to_string),
            ..Default::default()
        };
        let mut loose_archive = fixture_archive();
        loose_archive.id = 1;
        loose_archive.absolute_path = "/g/gba/007 - NightFire (NA).gba".into();
        loose_archive.platform = Some("Game Boy Advance".into());
        let mut loose = Game::from_archive(loose_archive);
        loose.dat_exact_hashes = loose_sha1.map(|s| hashes(Some(s), Some(8_388_608)));
        let mut mounted_archive = fixture_archive();
        mounted_archive.id = 2;
        mounted_archive.absolute_path =
            "/g/gba/ratarmount/Collection/007 - NightFire (NA).gba".into();
        mounted_archive.platform = Some(recorded_platform.into());
        let mut mounted = Game::from_archive(mounted_archive);
        mounted.weak_storage = Some(WeakStorageMatch {
            outcome,
            checked_at: "2026-12-22T17:12:50Z".into(),
            recorded: Some(hashes(recorded_sha1, recorded_size)),
        });
        vec![loose, mounted]
    }

    #[test]
    fn a_previously_matched_copy_with_the_same_recorded_hash_and_size_joins_the_card() {
        use archivefs_core::WeakStorageOutcome as O;
        let sha1 = "f4363923181b71448ddd6e28ac72d30b3ecfc019";
        let games = recorded_pair(
            Some(sha1),
            Some(sha1),
            Some(8_388_608),
            O::PreviouslyMatched,
            "Game Boy Advance",
        );
        assert_eq!(identical_copy_groups(&games), vec![vec![1, 2]]);
        // Neither record is changed or shown as verified because of the grouping.
        let mut library = Library::default();
        for game in games {
            library.by_id.insert(game.archive.id, library.games.len());
            library.games.push(game);
        }
        library.group_identical_copies();
        let lead = &library.games[library.by_id[&1]];
        let other = &library.games[library.by_id[&2]];
        assert_eq!(lead.copies, 2);
        assert!(lead.dat_exact_hashes.is_some());
        assert!(other.dat_exact_hashes.is_none());
        assert_eq!(other.status(), PREVIOUSLY_MATCHED);
        let copies = library.other_copies(1);
        assert_eq!(copies.len(), 1);
        assert_eq!(copies[0].0, 2);
        assert!(copies[0].1.contains("in the collection"));
        assert!(copies[0].1.contains(PREVIOUSLY_MATCHED));
    }

    #[test]
    fn copies_are_not_grouped_on_a_different_hash_a_missing_hash_another_size_or_system() {
        use archivefs_core::WeakStorageOutcome as O;
        let sha1 = "f4363923181b71448ddd6e28ac72d30b3ecfc019";
        let other = "0123456789abcdef0123456789abcdef01234567";
        let none = Vec::<Vec<i64>>::new();
        let pair = |recorded: Option<&str>, size, platform, outcome| {
            identical_copy_groups(&recorded_pair(
                Some(sha1),
                recorded,
                size,
                outcome,
                platform,
            ))
        };
        let gba = "Game Boy Advance";
        assert_eq!(
            pair(Some(other), Some(8_388_608), gba, O::PreviouslyMatched),
            none
        );
        assert_eq!(pair(None, Some(8_388_608), gba, O::PreviouslyMatched), none);
        assert_eq!(pair(Some(sha1), None, gba, O::PreviouslyMatched), none);
        assert_eq!(
            pair(Some(sha1), Some(4_194_304), gba, O::PreviouslyMatched),
            none
        );
        assert_eq!(
            pair(
                Some(sha1),
                Some(8_388_608),
                "Game Boy Color",
                O::PreviouslyMatched
            ),
            none
        );
        // A file whose last check found no match, or needs review, is not grouped on its hash.
        assert_eq!(pair(Some(sha1), Some(8_388_608), gba, O::NotMatched), none);
        assert_eq!(pair(Some(sha1), Some(8_388_608), gba, O::NeedsReview), none);
    }

    /// The record shapes of "007 - NightFire (NA)" on GBA, as fixture data: the loose file and the
    /// same ROM inside a mounted collection (one exact match), a record of a removed folder marked
    /// missing, a different release, and the same title on another system.
    #[test]
    fn the_loose_file_and_the_same_rom_in_a_collection_are_one_card_with_two_copies() {
        use archivefs_core::dat::library_identity_summary::LibraryItemHashes;
        let exact = |sha1: &str| LibraryItemHashes {
            size_bytes: Some(8_388_608),
            sha1: Some(sha1.into()),
            ..Default::default()
        };
        let game = |id, path: &str, platform: &str, sha1: Option<&str>, missing: bool| {
            let mut archive = fixture_archive();
            archive.id = id;
            archive.absolute_path = path.into();
            archive.platform = Some(platform.into());
            archive.last_verified_missing_at = missing.then(|| "2026-08-29T22:12:51Z".into());
            let mut game = Game::from_archive(archive);
            game.dat_exact_hashes = sha1.map(exact);
            game
        };
        let nightfire = "f4363923181b71448ddd6e28ac72d30b3ecfc019";
        let japan = "0123456789abcdef0123456789abcdef01234567";
        let games = vec![
            game(
                1,
                "/g/gba/007 - NightFire (NA).gba",
                "Game Boy Advance",
                Some(nightfire),
                false,
            ),
            game(
                2,
                "/g/gba/ratarmount/Collection/007 - NightFire (NA).gba",
                "Game Boy Advance",
                Some(nightfire),
                false,
            ),
            game(
                3,
                "/g/old/007 - NightFire (NA).gba",
                "Game Boy Advance",
                Some(nightfire),
                true,
            ),
            game(
                4,
                "/g/gba/007 - NightFire (Japan).gba",
                "Game Boy Advance",
                Some(japan),
                false,
            ),
            game(
                5,
                "/g/ngc/007 - Nightfire (USA).rvz",
                "GameCube",
                Some(nightfire),
                false,
            ),
            game(
                6,
                "/g/gba/James Bond 007 - Nightfire # GBA.zip",
                "Game Boy Advance",
                None,
                false,
            ),
        ];
        assert_eq!(identical_copy_groups(&games), vec![vec![1, 2]]);
        let mut library = Library {
            by_id: games
                .iter()
                .enumerate()
                .map(|(i, g)| (g.archive.id, i))
                .collect(),
            games,
            ..Library::default()
        };
        library.group_identical_copies();
        assert_eq!(library.copy_of.get(&2), Some(&1));
        assert_eq!(library.games[0].copies, 2);
        assert_eq!(
            library.copy_places(1),
            vec![(1, "in the folder"), (2, "in the collection")]
        );
        let listed = library.filter(&Filter::default());
        let ids: Vec<i64> = listed
            .iter()
            .map(|&i| library.games[i].archive.id)
            .collect();
        assert!(ids.contains(&1) && !ids.contains(&2), "{ids:?}");
        assert!(ids.contains(&4) && ids.contains(&5) && ids.contains(&6));
        assert!(
            library.by_id.contains_key(&2),
            "the second copy keeps its own page"
        );
    }

    #[test]
    fn identity_summary_does_not_promote_missing_evidence_to_verified() {
        let game = Game::from_archive(fixture_archive());
        assert_eq!(
            game.identity_summary(),
            "Platform recognised · Game not yet identified"
        );
        assert_eq!(
            game.status(),
            "Platform recognised · Game not yet identified"
        );
    }

    /// Owner: show the titles found by saved checksums; never as verified,
    /// never over a title the person chose.
    #[test]
    fn a_title_known_without_a_read_is_shown_and_searched_and_never_verified() {
        let known = archivefs_core::dat::title_without_read::TitleWithoutRead {
            title: "Fighter, The (Europe)".into(),
            list: "Sony - PlayStation Portable (PSN) (Encrypted)".into(),
            made_for: Some("PSP"),
            source: archivefs_core::dat::title_without_read::SAVED_CHECKSUM_UNDATED,
        };
        let mut package = game(1, "ok");
        package.archive.absolute_path = "/library/ps3/EP0000-NPEH00000.pkg".into();
        package.title = "EP0000-NPEH00000".into();
        assert!(package.shown_title().contains("NPEH00000"));
        package.know_title_without_read(known.clone());
        assert!(package.shown_title().contains("Fighter"));
        assert!(package.list_title().contains("(Europe)"));
        assert!(package.search.contains("fighter"));
        assert_eq!(package.title, "EP0000-NPEH00000", "the stored title stays");
        assert_eq!(package.made_for, None, "nothing is looked up by it");
        assert_eq!(package.dat_identity_summary(), "Title known");
        assert!(!package.has_current_dat_verification());
        let note = package.title_without_read_note().unwrap();
        assert!(note.contains("not yet verified"), "{note}");
        let counts = VerificationCounts::of(std::slice::from_ref(&package));
        let mut unknown = package.clone();
        unknown.title_without_read = None;
        // Only its own figure differs.
        assert_eq!((counts.title_known, counts.verified), (1, 0));
        let counts = VerificationCounts {
            title_known: 0,
            ..counts
        };
        assert_eq!(
            format!("{counts:?}"),
            format!(
                "{:?}",
                VerificationCounts::of(std::slice::from_ref(&unknown))
            ),
            "everything else counts as it did before"
        );

        // A real result says more, and has its own label.
        let mut bad_dump = package.clone();
        bad_dump.dat_state = Some(archivefs_core::LibraryDatState::KnownBadDump);
        assert_eq!(bad_dump.title_to_read(), "EP0000-NPEH00000");
        assert_eq!(bad_dump.title_without_read_note(), None);

        let mut chosen = package.clone();
        chosen.title = "My own title".into();
        assert!(chosen.shown_title().contains("My own title"));
        package.mark_dat_exact(None);
        assert_eq!(package.title_without_read_note(), None);
        assert_eq!(package.dat_identity_summary(), "Verified");
    }

    /// The owner's case: an Amiga hard-disk image no catalogue lists. Its own
    /// title is shown and searched, also after a check that found nothing,
    /// with where it came from, and it is never verified by it.
    #[test]
    fn a_title_from_inside_an_image_is_shown_also_when_no_catalogue_lists_it() {
        let mut image = game(1, "ok");
        image.archive.absolute_path = "/library/amiga/StuntTrackRacer_v1.0_1142.hdf".into();
        image.title = "StuntTrackRacer_v1.0_1142".into();
        image.dat_state = Some(archivefs_core::LibraryDatState::NoMatch);
        image.know_title_without_read(
            archivefs_core::dat::title_without_read::TitleWithoutRead::from_inside(
                &archivefs_core::ingestion::InsideTitle {
                    title: "Stunt Track Racer".into(),
                    publisher: Some("1989 Somebody".into()),
                    install_version: Some("Version 1.0".into()),
                    source: archivefs_core::ingestion::InsideTitleSource::WhdloadSlave,
                    cd32: false,
                    slave_sha1: None,
                    file_key: "1:1".into(),
                },
            ),
        );
        assert_eq!(image.title_to_read(), "Stunt Track Racer");
        assert_eq!(image.title_from_inside(), Some("Stunt Track Racer"));
        let mut verified = image.clone();
        verified.mark_dat_exact(None);
        assert_eq!(
            verified.title_from_inside(),
            None,
            "its verified name counts"
        );
        assert!(image.search.contains("stunt track racer"));
        assert_eq!(image.dat_identity_summary(), "Title known");
        // Counted once, and never as verified.
        let counts = VerificationCounts::of(std::slice::from_ref(&image));
        assert_eq!((counts.title_known, counts.verified), (1, 0));
        assert!(!image.has_current_dat_verification());
        let note = image.title_without_read_note().unwrap();
        for said in [
            "inside the game's own file",
            "1989 Somebody",
            "Version 1.0",
            "Not verified",
        ] {
            assert!(note.contains(said), "{note}");
        }
        assert_eq!(
            image.title, "StuntTrackRacer_v1.0_1142",
            "nothing is renamed"
        );

        for state in [
            archivefs_core::LibraryDatState::KnownBadDump,
            archivefs_core::LibraryDatState::Ambiguous,
        ] {
            let mut other = image.clone();
            other.dat_state = Some(state);
            assert_eq!(other.title_without_read_note(), None, "{state:?}");
            assert_eq!(VerificationCounts::of(&[other]).title_known, 0);
        }
        image.title = "My own title".into();
        assert_eq!(image.title_to_read(), "My own title");
    }

    #[test]
    fn a_file_only_identity_is_never_shown_as_plain_verified() {
        let folder = tempfile::tempdir().unwrap();
        let mut wii = vec![0u8; 0x100];
        wii[..6].copy_from_slice(b"SMNE01");
        wii[0x18..0x1c].copy_from_slice(&[0x5D, 0x1C, 0x9E, 0xA3]);
        let mut cube = vec![0u8; 0x100];
        cube[..6].copy_from_slice(b"GALE01");
        cube[0x1c..0x20].copy_from_slice(&[0xC2, 0x33, 0x9F, 0x3D]);
        for (name, bytes, platform) in [
            ("Fixture [SMNE01].iso", wii, "Nintendo Wii"),
            ("Fixture [GALE01].iso", cube, "Nintendo GameCube"),
        ] {
            let path = folder.path().join(name);
            std::fs::write(&path, &bytes).unwrap();
            let mut archive = fixture_archive();
            archive.platform = Some(platform.into());
            archive.identity_report = Some(archivefs_core::game_identity::inspect_game_identity(
                &path,
                Some(platform),
            ));
            let game = Game::from_archive(archive);
            assert!(!game.has_current_dat_verification());
            assert_eq!(
                game.identity_summary(),
                super::IDENTIFIED_FROM_FILE_ONLY,
                "{platform}"
            );
            assert_ne!(game.identity_summary(), "Verified");
        }
    }

    #[test]
    fn a_weak_storage_match_is_never_shown_as_plain_verified() {
        use archivefs_core::{WeakStorageMatch, WeakStorageOutcome as O};
        let with = |outcome| {
            let mut game = Game::from_archive(fixture_archive());
            game.weak_storage = Some(WeakStorageMatch {
                outcome,
                checked_at: "2026-11-20T10:00:00Z".into(),
                recorded: None,
            });
            game
        };
        let mut games = Vec::new();
        for (outcome, label, says) in [
            (
                O::VerifiedThisSession,
                VERIFIED_THIS_SESSION,
                "not a guarantee",
            ),
            (O::PreviouslyMatched, PREVIOUSLY_MATCHED, "Re-check"),
            (O::NotMatched, NOT_MATCHED, "no entry"),
            (O::NeedsReview, super::AMBIGUOUS_MATCH, "Review"),
        ] {
            let game = with(outcome);
            assert_eq!(game.dat_identity_summary(), label);
            assert_eq!(game.identity_summary(), label);
            assert!(!game.identified && !game.has_current_dat_verification());
            let note = game.weak_storage_note().unwrap();
            assert!(note.contains("2026-11-20") && note.contains(says), "{note}");
            games.push(game);
        }
        // A current result always speaks instead.
        let mut exact = with(O::PreviouslyMatched);
        exact.mark_dat_exact(None);
        assert_eq!(exact.dat_identity_summary(), "Verified");
        assert!(exact.weak_storage_note().is_none());
        games.push(exact);
        let counts = VerificationCounts::of(&games);
        assert_eq!(
            counts.text(),
            "1 verified · 1 verified this session · 1 previously matched"
        );
    }

    /// A game without a saved answer says on its card what the collection's one
    /// count says of it; an answer saved since goes before an older count.
    #[test]
    fn a_game_without_an_answer_says_what_the_count_says() {
        use archivefs_core::LibraryDatState::NoMatch;
        use archivefs_core::dat::collection_counts::{Placed, RecheckCause, WaitingFor};
        use archivefs_core::dat::game_check::{GameFacts, GameState};
        let one = |placed| {
            let game = Game::from_archive(fixture_archive());
            let id = game.archive.id;
            let mut library = super::Library {
                games: vec![game],
                ..Default::default()
            };
            let state = GameState {
                placed,
                facts: GameFacts::default(),
            };
            library.take_counted(7, &[(id, state)].into());
            assert_eq!(library.counted_from, 7);
            library.games.remove(0)
        };
        let again = || Placed::NeedsCheckingAgain {
            later: false,
            cause: RecheckCause::CatalogueChanged,
        };
        for (placed, label) in [
            (Placed::Ready, "Awaiting first check"),
            (again(), "Checked before"),
            (
                Placed::Waiting(WaitingFor::NetworkStorage),
                "On network storage",
            ),
            (
                Placed::Waiting(WaitingFor::KindNotListed),
                "Kind of file not listed",
            ),
            (Placed::Waiting(WaitingFor::FileAccess), "Cannot be reached"),
            // A count never makes a game verified.
            (Placed::Verified, "Not checked"),
        ] {
            assert_eq!(one(placed).dat_identity_summary(), label);
        }
        let mut answered = one(Placed::Ready);
        answered.dat_state = Some(NoMatch);
        assert_eq!(answered.dat_identity_summary(), "No catalogue match");
        answered.mark_dat_exact(None);
        assert_eq!(answered.dat_identity_summary(), "Verified");
        let mut before = one(again());
        before.dat_state = Some(NoMatch);
        assert_eq!(before.dat_identity_summary(), "Checked before");
        before.forget_dat_evidence();
        assert_eq!(before.dat_identity_summary(), "Not checked");
    }

    /// (id, title, platform, size, mtime, release year)
    type SortRow<'a> = (
        i64,
        &'a str,
        Option<&'a str>,
        Option<u64>,
        Option<i64>,
        Option<u16>,
    );

    fn sort_fixture() -> super::Library {
        let rows: [SortRow<'_>; 5] = [
            (1, "Bravo", Some("snes"), Some(300), Some(30), Some(1994)),
            (2, "alpha", Some("nes"), None, Some(10), None),
            (3, "Charlie", None, Some(100), None, Some(1990)),
            (4, "Alpha", Some("snes"), Some(300), Some(30), Some(1994)),
            (5, "delta", Some("nes"), Some(200), Some(20), None),
        ];
        let archives = rows
            .iter()
            .map(|(id, title, platform, size, mtime, _)| PersistedArchive {
                id: *id,
                source_folder_id: 1,
                relative_path: format!("{id}.zip").into(),
                absolute_path: format!("/fixture/{id}.zip").into(),
                archive_kind: "zip".into(),
                display_name: (*title).into(),
                normalized_name: title.to_lowercase(),
                size_bytes: *size,
                modified_time_unix_seconds: *mtime,
                platform: platform.map(Into::into),
                platform_source: platform.map(|_| "fixture".into()),
                last_known_health: "healthy".into(),
                last_seen_at: "fixture".into(),
                last_verified_missing_at: None,
                identity_report: None,
            })
            .collect();
        let mut library = super::Library::new(archives);
        for (id, .., year) in rows {
            let index = library.by_id[&id];
            library.games[index].screenscraper = year.map(|year| {
                archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment {
                    archive_id: id,
                    values:
                        archivefs_core::screenscraper_enrichment::AcceptedScreenScraperMetadata {
                            release_year: Some(year),
                            ..Default::default()
                        },
                    receipt:
                        archivefs_core::screenscraper_enrichment::ScreenScraperEnrichmentReceipt {
                            undo: None,
                            provider: "ScreenScraper".into(),
                            provider_record_id: "fixture".into(),
                            retrieved_at_unix_seconds: 1,
                            match_basis: "fixture".into(),
                            before: Default::default(),
                            accepted: Default::default(),
                            media_reference_count: 0,
                            field_sources: Default::default(),
                        },
                }
            });
        }
        library
    }

    fn sorted_ids(library: &super::Library, sort: super::SortOrder, platform: &str) -> Vec<i64> {
        library
            .filter(&super::Filter {
                sort,
                platform: platform.into(),
                ..Default::default()
            })
            .into_iter()
            .map(|index| library.games[index].archive.id)
            .collect()
    }

    #[test]
    fn every_sort_order_is_stable_and_puts_missing_values_last() {
        use super::SortOrder::*;
        let library = sort_fixture();
        // Title order ignores case; equal titles keep id order.
        assert_eq!(sorted_ids(&library, TitleAsc, ""), [2, 4, 1, 3, 5]);
        assert_eq!(sorted_ids(&library, TitleDesc, ""), [5, 3, 1, 2, 4]);
        // Unknown system last; within a system, title order.
        assert_eq!(sorted_ids(&library, System, ""), [2, 5, 4, 1, 3]);
        // Equal years keep title order; no year comes last in either direction.
        assert_eq!(sorted_ids(&library, YearNewest, ""), [4, 1, 3, 2, 5]);
        assert_eq!(sorted_ids(&library, YearOldest, ""), [3, 4, 1, 2, 5]);
        assert_eq!(sorted_ids(&library, FileNewest, ""), [4, 1, 5, 2, 3]);
        assert_eq!(sorted_ids(&library, LargestFirst, ""), [4, 1, 5, 3, 2]);
        // The same order applies inside one system, and repeats exactly.
        let nes = library.game(5).unwrap().platform.clone();
        assert_eq!(sorted_ids(&library, LargestFirst, &nes), [5, 2]);
        for sort in super::SortOrder::ALL {
            assert_eq!(
                sorted_ids(&library, sort, ""),
                sorted_ids(&library, sort, "")
            );
        }
    }

    #[test]
    fn missing_sort_values_are_counted_for_the_shown_list() {
        use super::SortOrder::*;
        let library = sort_fixture();
        let all = library.filter(&super::Filter::default());
        assert_eq!(library.missing_sort_value(&all, TitleAsc), 0);
        assert_eq!(library.missing_sort_value(&all, System), 1);
        assert_eq!(library.missing_sort_value(&all, YearNewest), 2);
        assert_eq!(library.missing_sort_value(&all, FileNewest), 1);
        assert_eq!(library.missing_sort_value(&all, LargestFirst), 1);
        assert!(TitleAsc.missing_noun().is_none());
    }

    #[test]
    fn the_sort_note_explains_games_placed_last() {
        use crate::gui_v2::browse_play::sort_missing_note;
        assert_eq!(sort_missing_note(0, 5, "no release year"), None);
        assert_eq!(
            sort_missing_note(2, 5, "no release year").as_deref(),
            Some("2 of 5 games have no release year; they are listed after the rest, by title.")
        );
        assert_eq!(
            sort_missing_note(5, 5, "no release year").as_deref(),
            Some("None of these 5 games has a release year yet, so they stay in title order.")
        );
    }

    #[test]
    fn the_sort_order_is_saved_and_older_views_open_in_title_order() {
        let older: super::Filter = serde_json::from_str(r#"{"search":"x","list":true}"#).unwrap();
        assert_eq!(older.sort, super::SortOrder::TitleAsc);
        let saved = super::Filter {
            sort: super::SortOrder::YearNewest,
            ..Default::default()
        };
        let restored: super::Filter =
            serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!(restored.sort, super::SortOrder::YearNewest);
    }

    fn game(id: i64, health: &str) -> Game {
        Game::from_archive(PersistedArchive {
            id,
            source_folder_id: 1,
            relative_path: format!("{id}.zip").into(),
            absolute_path: format!("/fixture/{id}.zip").into(),
            archive_kind: "zip".into(),
            display_name: format!("Game {id}"),
            normalized_name: format!("game {id}"),
            size_bytes: Some(1),
            modified_time_unix_seconds: Some(1),
            platform: Some("SNES".into()),
            platform_source: Some("fixture".into()),
            last_known_health: health.into(),
            last_seen_at: "fixture".into(),
            last_verified_missing_at: None,
            identity_report: None,
        })
    }

    fn filter(readiness: super::ReadinessFilter) -> super::Filter {
        super::Filter {
            readiness,
            cache_aware: true,
            ..Default::default()
        }
    }

    #[test]
    fn readiness_views_partition_games_by_finished_results() {
        use super::{CheckedReadiness as C, ReadinessCache, ReadinessFilter as F, matches};
        let games = [
            game(1, "ok"),
            game(2, "ok"),
            game(3, "missing"),
            game(4, "ok"),
            game(5, "ok"),
        ];
        let mut cache = ReadinessCache::default();
        cache.record(&games[0], Some(C::Ready));
        // A cached Ready never hides a catalogue problem.
        cache.record(&games[2], Some(C::Ready));
        cache.record(&games[3], Some(C::NotReady("Needs emulator")));
        let hits = |readiness| -> Vec<i64> {
            games
                .iter()
                .filter(|g| matches(g, &filter(readiness), &cache))
                .map(|g| g.archive.id)
                .collect()
        };
        assert_eq!(hits(F::All), [1, 2, 3, 4, 5]);
        assert_eq!(hits(F::Ready), [1]);
        assert_eq!(hits(F::NeedsAttention), [3, 4]);
        assert_eq!(hits(F::NotChecked), [2, 5]);
        for g in &games {
            let n = [F::Ready, F::NeedsAttention, F::NotChecked]
                .into_iter()
                .filter(|f| matches(g, &filter(*f), &cache))
                .count();
            assert_eq!(n, 1, "game {}", g.archive.id);
        }
    }

    #[test]
    fn selection_switching_keeps_earlier_results_and_unknown_forgets() {
        use super::{CheckedReadiness as C, ReadinessCache};
        let (a, b) = (game(1, "ok"), game(2, "ok"));
        let mut cache = ReadinessCache::default();
        cache.record(&a, Some(C::Ready));
        cache.record(&b, Some(C::NotReady("Needs emulator")));
        assert_eq!(cache.get(&a), Some(C::Ready));
        assert_eq!(cache.get(&b), Some(C::NotReady("Needs emulator")));
        let version = cache.version();
        cache.record(&a, Some(C::Ready));
        assert_eq!(cache.version(), version, "same answer is not a change");
        // The latest answer is unknown (checking/stale): never a stale success.
        cache.record(&a, None);
        assert_eq!(cache.get(&a), None);
        assert_eq!(cache.get(&b), Some(C::NotReady("Needs emulator")));
    }

    #[test]
    fn a_changed_file_invalidates_its_cached_result() {
        use super::{CheckedReadiness as C, ReadinessCache};
        let mut g = game(1, "ok");
        let mut cache = ReadinessCache::default();
        cache.record(&g, Some(C::Ready));
        assert_eq!(cache.get(&g), Some(C::Ready));
        g.archive.modified_time_unix_seconds = Some(2);
        assert_eq!(cache.get(&g), None, "newer file");
        g.archive.modified_time_unix_seconds = Some(1);
        g.archive.last_known_health = "corrupt".into();
        assert_eq!(cache.get(&g), None, "health changed");
        cache.clear();
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn library_filter_is_a_superset_for_cache_views_and_exact_for_classic() {
        use super::{Filter, Library, ReadinessFilter as F};
        let library = Library::new(vec![game(1, "ok").archive, game(2, "missing").archive]);
        let n = |readiness, cache_aware| {
            library
                .filter(&Filter {
                    readiness,
                    cache_aware,
                    ..Default::default()
                })
                .len()
        };
        assert_eq!(n(F::All, false), 2);
        assert_eq!(n(F::NeedsAttention, false), 1, "classic stays exact");
        assert_eq!(n(F::NeedsAttention, true), 2);
        assert_eq!(n(F::Ready, true), 1);
        assert_eq!(n(F::NotChecked, true), 1);
    }

    #[test]
    fn a_large_catalogue_filters_without_per_game_work_beyond_a_lookup() {
        use super::{CheckedReadiness as C, ReadinessCache, ReadinessFilter as F, matches};
        let games: Vec<Game> = (0..20_000).map(|i| game(i, "ok")).collect();
        let mut cache = ReadinessCache::default();
        for g in games.iter().step_by(100) {
            cache.record(g, Some(C::Ready));
        }
        let ready = games
            .iter()
            .filter(|g| matches(g, &filter(F::Ready), &cache))
            .count();
        let unchecked = games
            .iter()
            .filter(|g| matches(g, &filter(F::NotChecked), &cache))
            .count();
        assert_eq!((ready, unchecked), (200, 19_800));
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Detail {
    pub game: i64,
    pub file_present: bool,
    pub unchanged: bool,
    pub saved_checks: usize,
    pub installed: Vec<String>,
    pub technical: String,
    /// Region and catalogue from a saved exact DAT match of this same file.
    pub dat_region: Option<(String, String)>,
    /// Which kind of Amiga disk image a ZIP holds, read from the ZIP.
    pub disk_format: Option<archivefs_core::amiga_disk_format::DiskFormat>,
    /// Other systems the disk image itself says it is for.
    pub other_systems: Option<archivefs_core::ipf_info::OtherSystems>,
    /// What a PlayStation 4 package says about itself; its picture is below.
    pub package: Option<archivefs_core::ps4_package::Ps4PackageFacts>,
    pub package_picture: Option<eframe::egui::ColorImage>,
    /// What an extracted PlayStation 4 game lacks to be played.
    pub missing_files: Vec<String>,
    /// The shared explanation of that format, for the emulators found here.
    pub format_about: Option<String>,
}

impl Detail {
    pub fn emulator_status(&self) -> String {
        if self.installed.is_empty() {
            "Needs setup · no matching emulator found by discovery".into()
        } else {
            format!(
                "Found: {} · Play checks game and firmware readiness",
                self.installed.join(", ")
            )
        }
    }
}

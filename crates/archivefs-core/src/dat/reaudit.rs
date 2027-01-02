//! Bounded, resumable re-check of saved DAT evidence (issue #279).
//!
//! Saved rows that are not current evidence (see
//! [`crate::database::SavedDatEvidenceStatus`]) are only ever a list of what
//! to check again. Nothing here copies, back-fills or promotes a saved row:
//! every result that is written comes from reading the game's content now,
//! against the catalogue's bytes now, through the ordinary verification
//! engine ([`super::library_verification`]).
//!
//! Work is cut into bounded sets. Each set is hashed and saved in one
//! database transaction, so the saved rows themselves are the checkpoint:
//! after a stop, a crash or a restart, a new plan lists exactly the rows
//! that still lack current evidence. No "in progress" marker is ever read
//! as a result.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::catalogue_selection::{CatalogueResolveError, ResolvedCatalogue};
use super::configured_catalogues::ConfiguredCatalogue;
use super::library_identity_summary::{
    CatalogueListing, DatVerificationState, PersistedLibraryDatIdentity,
};
use super::library_verification::{
    FrozenCatalogue, LibraryView, VerificationExclusion, VerificationFindingKind,
    VerificationTotals, preview_rows_verification, preview_rows_verification_frozen,
};
use super::rule_changes::{Answer, Earlier, RuleDates, answered_under_an_earlier_rule};
use super::sources::DatSourceKind;
use super::sources::audit_run::DatAuditProgress;
use super::sources::audit_targets::{RemoteCount, remote_cost};
use crate::Database;
use crate::database::{SavedDatEvidenceRow, SavedDatEvidenceStatus};
use crate::safe_read::TrustedRoots;

mod answered;
pub use answered::{AnsweredBefore, AnsweredLookup, answered_before};

/// One saved row that needs checking again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReauditItem {
    pub archive_id: i64,
    pub path: PathBuf,
    /// The size the library last recorded; used only to bound a set.
    pub size_bytes: Option<u64>,
    /// The saved verdict column. A hint about what to expect, never a result.
    /// Empty for a game with no saved result.
    pub saved_verdict: String,
    /// Why the saved result is not current; `None` for a game with no saved
    /// result yet (first-time matching, [`plan_first_matching`]).
    pub status: Option<SavedDatEvidenceStatus>,
    /// On network or archive-mounted storage, planned because the person
    /// asked for such games (all of them, or this one).
    pub remote: bool,
}

/// Rows that can be checked together: one catalogue, one system.
///
/// A group with a `pool` is first-time matching against every eligible
/// catalogue for one system at once (see [`plan_first_matching`]): then
/// `source_id` is [`catalogue_set_key`] for the system, never a catalogue,
/// and results are saved under each catalogue that matched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReauditGroup {
    pub source_id: String,
    pub catalogue_name: String,
    pub platform: String,
    pub items: Vec<ReauditItem>,
    pub pool: Vec<PoolCatalogue>,
    /// The person chose these catalogues out of the system's lists (the
    /// catalogue selector, [`crate::dat::catalogue_trial`]). A game none of
    /// them lists is noted as tried with each ([`TRIED_NOT_LISTED`]), never
    /// saved as "listed in no catalogue" of the system: the lists left out
    /// were not asked.
    pub chosen_only: bool,
}

/// The re-check note for a game a catalogue the person chose to try does
/// not list.
pub const TRIED_NOT_LISTED: &str = "Tried with this catalogue: not listed in it";

/// One catalogue of a system's catalogue set, as planned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolCatalogue {
    pub source_id: String,
    pub display_name: String,
    pub sha256: String,
    /// See [`super::release_names::naming_rank`].
    pub rank: u8,
    /// Lower-case file extensions of the entries the list holds.
    pub kinds: BTreeSet<String>,
    /// A list of another PlayStation's packages, in a set for packages only.
    /// It decides only where no list of the system itself names the game.
    pub packages_only: bool,
}

/// At most this many catalogues are matched together for one system. A
/// larger set waits (it is never cut down to some of its catalogues).
pub const MAX_CATALOGUES_PER_SYSTEM: usize = 512;

/// A set holds at most this many bytes when it is read against a catalogue
/// set: every catalogue reads the set again, so it stays small enough to be
/// served from memory after the first read.
pub const MAX_BYTES_PER_POOL_SET: u64 = 512 * 1024 * 1024;

/// The key re-check notes for a system's catalogue set are kept under.
pub fn catalogue_set_key(platform: &str) -> String {
    format!("catalogue-set:{platform}")
}

/// The same for the packages of a PlayStation: they are compared with more
/// lists than its discs ([`with_package_lists`]), so they are a set apart.
pub fn package_set_key(platform: &str) -> String {
    format!("catalogue-set:{platform}:packages")
}

/// Whether a file of `platform` is compared with the package lists of every
/// PlayStation as well as with the lists of its own system.
pub(crate) fn asks_package_lists(platform: &str, path: &Path) -> bool {
    super::catalogue_recognition::is_package(path)
        && super::catalogue_recognition::is_playstation(platform)
}

/// Why a saved row cannot be checked again right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReauditBlock {
    /// The catalogue is not configured, is a folder of several files, or has
    /// no content digest: no check against it could record proof.
    CatalogueUnavailable,
    /// The game has no known system, so no catalogue can be chosen for it.
    SystemUnknown,
    /// The file is missing or its storage is not connected.
    FileUnavailable,
    /// The saved result does not apply to this game.
    DoesNotApply,
    /// The person limited this run to fewer games; this one waits for the
    /// next run.
    LeftOutOfThisRun,
    /// The file is on network or archive-mounted storage, which a check of
    /// many games does not read unless the person includes such games. A
    /// check of that one game reads it.
    RemoteStorage,
    /// Verified by an older revision of its list. Only all the lists of its
    /// system together can answer for it ([`plan_first_matching`]): a "no"
    /// from one of them would take it out of the verified games too early.
    AsksAllLists,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReauditBlocked {
    pub archive_id: i64,
    pub source_id: String,
    pub path: PathBuf,
    pub saved_verdict: String,
    pub status: Option<SavedDatEvidenceStatus>,
    pub size_bytes: Option<u64>,
    pub block: ReauditBlock,
}

/// What a re-check would do. Built from saved rows and file metadata only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReauditPlan {
    pub groups: Vec<ReauditGroup>,
    pub blocked: Vec<ReauditBlocked>,
    /// Saved rows that already are current evidence; never re-read.
    pub current: usize,
    pub saved_rows: usize,
}

/// One count per saved DAT result. Every saved result is in exactly one of
/// `current`, `not_applicable`, `skipped` and `eligible`; every eligible one
/// is in exactly one of `verified`, `no_match`, `need_choice`, `failed` and
/// `not_reached`. `completed` is the sum of the first three of those.
///
/// Built from a plan (and, after a run, its report), never from stored
/// totals: the counts are what was found when the plan was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReauditTally {
    /// Every saved DAT result in the library.
    pub saved_results: usize,
    /// Already backed by current proof. Not read again.
    pub current: usize,
    /// Historical results that say nothing about the game they are saved
    /// for (a "not in this catalogue" result from a catalogue for another
    /// system, typically). Kept exactly as they are; there is nothing to
    /// check again.
    pub not_applicable: usize,
    /// Could be checked, but not now: the catalogue is unavailable, the
    /// game's system is not known, or the file cannot be reached.
    pub skipped: usize,
    /// Those of `skipped` that are only left out because they are on network
    /// or archive-mounted storage.
    pub skipped_remote: usize,
    /// What a check will read: saved results that lost their proof, for a
    /// game whose system the catalogue covers.
    pub eligible: usize,
    /// Eligible games for which a definitive result was reached and saved.
    pub completed: usize,
    pub verified: usize,
    pub no_match: usize,
    /// More than one catalogue entry fits; the person has to choose.
    pub need_choice: usize,
    /// Eligible games the check looked at and could save no result for
    /// (each has a reason). They stay as they were.
    pub failed: usize,
    /// Eligible games the run stopped before.
    pub not_reached: usize,
}

impl ReauditTally {
    /// Whether every saved result is counted exactly once.
    pub fn is_consistent(&self) -> bool {
        self.saved_results == self.current + self.not_applicable + self.skipped + self.eligible
            && self.completed == self.verified + self.no_match + self.need_choice
            && self.eligible == self.completed + self.failed + self.not_reached
    }
}

impl ReauditPlan {
    /// Saved results that do not apply to the game they are saved for.
    pub fn not_applicable(&self) -> usize {
        self.blocked
            .iter()
            .filter(|blocked| blocked.block == ReauditBlock::DoesNotApply)
            .count()
    }

    /// Games left out only because they are on network or archive-mounted
    /// storage, and the size of reading them. Not failed, not unmatched.
    pub fn remote_skipped(&self) -> RemoteCount {
        // A game can have results from several catalogues; it is one game.
        let mut games = BTreeMap::new();
        for blocked in &self.blocked {
            if blocked.block == ReauditBlock::RemoteStorage {
                games.insert(blocked.archive_id, blocked.size_bytes.unwrap_or(0));
            }
        }
        RemoteCount {
            games: games.len(),
            bytes: games.values().sum(),
        }
    }

    /// Games on such storage this plan reads, and how much: what the
    /// person has to confirm. Matching against a set of catalogues can read
    /// a game twice for each of them (once to compare, once to save).
    pub fn remote_included(&self) -> RemoteCount {
        let mut games = BTreeSet::new();
        let mut bytes = 0u64;
        for group in &self.groups {
            let reads = (2 * group.pool.len() as u64).max(1);
            for item in group.items.iter().filter(|item| item.remote) {
                games.insert(item.archive_id);
                bytes = bytes.saturating_add(item.size_bytes.unwrap_or(0).saturating_mul(reads));
            }
        }
        RemoteCount {
            games: games.len(),
            bytes,
        }
    }

    /// Saved results that cannot be checked now, for a reason that can change.
    pub fn skipped(&self) -> usize {
        self.blocked.len() - self.not_applicable()
    }

    /// The counts before anything has been checked.
    pub fn tally(&self) -> ReauditTally {
        ReauditTally {
            saved_results: self.saved_rows,
            current: self.current,
            not_applicable: self.not_applicable(),
            skipped: self.skipped(),
            // Saved results here, like the other counts; a game can have several.
            skipped_remote: self
                .blocked
                .iter()
                .filter(|blocked| blocked.block == ReauditBlock::RemoteStorage)
                .count(),
            eligible: self.games(),
            not_reached: self.games(),
            ..Default::default()
        }
    }

    pub fn games(&self) -> usize {
        self.groups.iter().map(|group| group.items.len()).sum()
    }

    /// Recorded sizes of the games to read. Unknown sizes count as zero.
    pub fn bytes(&self) -> u64 {
        self.groups
            .iter()
            .flat_map(|group| &group.items)
            .filter_map(|item| item.size_bytes)
            .sum()
    }

    /// Games to check for each reason they are not current.
    pub fn by_status(&self) -> BTreeMap<SavedDatEvidenceStatus, usize> {
        let mut counts = BTreeMap::new();
        for status in self
            .groups
            .iter()
            .flat_map(|group| &group.items)
            .filter_map(|item| item.status)
        {
            *counts.entry(status).or_insert(0) += 1;
        }
        counts
    }

    /// Keeps at most `limit` games, in plan order. The games left out stay
    /// counted, as skipped: they are simply not part of this run.
    pub fn truncated(mut self, limit: usize) -> Self {
        let mut left = limit;
        for group in &mut self.groups {
            for item in group.items.drain(left.min(group.items.len())..) {
                self.blocked.push(ReauditBlocked {
                    archive_id: item.archive_id,
                    source_id: group.source_id.clone(),
                    path: item.path,
                    saved_verdict: item.saved_verdict,
                    status: item.status,
                    size_bytes: item.size_bytes,
                    block: ReauditBlock::LeftOutOfThisRun,
                });
            }
            left -= group.items.len();
        }
        self.groups.retain(|group| !group.items.is_empty());
        self
    }
}

impl ReauditPlan {
    /// For automatic runs: drops the saved rows whose last re-check saved
    /// nothing and that [`prior_attempt`] says not to read again yet, with the
    /// file unchanged since. Returns (settled, retry later). A catalogue set's
    /// digest is not known here, so its rows are only ever held back for a
    /// day, never as settled.
    pub fn for_automatic_run(
        &mut self,
        database_path: &Path,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
    ) -> Result<(usize, usize), String> {
        let notes: HashMap<(i64, String), crate::database::DatRecheckAttempt> =
            Database::open_read_only(database_path)
                .and_then(|db| db.dat_recheck_attempts())
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|note| ((note.archive_id, note.dat_source_id.clone()), note))
                .collect();
        let now_unix = planning_now();
        let rules = RuleDates::read(database_path);
        let (mut settled, mut later) = (0, 0);
        let mut again = BTreeSet::new();
        for group in &mut self.groups {
            let sha = catalogues
                .get(&group.source_id)
                .and_then(|catalogue| catalogue.sha256.as_deref())
                .map(|sha| super::dim_contents::answer_digest(&group.platform, sha));
            let source_id = group.source_id.clone();
            group.items.retain(|item| {
                let note = notes
                    .get(&(item.archive_id, source_id.clone()))
                    .filter(|note| !rules.outdated_note(&group.platform, note));
                match note
                    .and_then(|note| prior_attempt(note, sha.as_deref(), &item.path, now_unix))
                {
                    Some(PriorAttempt::RetryDue)
                        if note.is_some_and(answered_under_an_earlier_rule) =>
                    {
                        return true;
                    }
                    Some(PriorAttempt::Settled) => settled += 1,
                    Some(PriorAttempt::RetryLater) => later += 1,
                    Some(PriorAttempt::RetryDue) => {
                        again.insert((source_id.clone(), item.archive_id));
                        return true;
                    }
                    None => return true,
                }
                false
            });
        }
        self.last(|source_id, id| again.contains(&(source_id.to_string(), id)));
        Ok((settled, later))
    }
}

impl ReauditPlan {
    /// Moves the games `tried` names behind all others: one that failed before
    /// may fail again, and slowly. Groups without games are dropped.
    fn last(&mut self, tried: impl Fn(&str, i64) -> bool) {
        let mut behind = Vec::new();
        for group in &mut self.groups {
            let (again, new): (Vec<_>, Vec<_>) = std::mem::take(&mut group.items)
                .into_iter()
                .partition(|item| tried(&group.source_id, item.archive_id));
            if !again.is_empty() {
                behind.push(ReauditGroup {
                    items: again,
                    ..group.clone()
                });
            }
            group.items = new;
        }
        self.groups.append(&mut behind);
        self.groups.retain(|group| !group.items.is_empty());
    }
}

/// Lists the saved rows that are not current evidence and groups the ones a
/// check can cover. Opens the library read-only; reads no game content.
/// Games on network or archive-mounted storage are left out
/// ([`ReauditPlan::remote_skipped`]).
pub fn plan_reaudit(
    database_path: &Path,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
) -> Result<ReauditPlan, String> {
    plan_reaudit_of(database_path, catalogues, false, None)
}

/// [`plan_reaudit`] that gives up (with [`PLANNING_STOPPED`]) once `stop` is
/// raised.
pub(super) fn plan_reaudit_unless_stopped(
    database_path: &Path,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<ReauditPlan, String> {
    plan_reaudit_of(database_path, catalogues, false, Some(stop))
}

/// [`plan_reaudit`] with the games on network and archive-mounted storage.
/// Running it reads them, so it is only for a person who was shown
/// [`ReauditPlan::remote_included`] and confirmed it.
pub fn plan_reaudit_with_remote(
    database_path: &Path,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
) -> Result<ReauditPlan, String> {
    plan_reaudit_of(database_path, catalogues, true, None)
}

fn plan_reaudit_of(
    database_path: &Path,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    include_remote: bool,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<ReauditPlan, String> {
    let db = Database::open_read_only(database_path).map_err(|e| e.to_string())?;
    let rows = db
        .saved_dat_evidence_status_unless_stopped(catalogues, stop)
        .map_err(|e| e.to_string());
    // Being asked to stop is the answer, whatever the reader made of it.
    unless_stopped(stop)?;
    plan_from_rows(rows?, catalogues, include_remote, false, stop)
}

/// [`plan_reaudit`] for one library game: its own saved rows only.
pub fn plan_reaudit_for_game(
    database_path: &Path,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    archive_id: i64,
) -> Result<ReauditPlan, String> {
    let db = Database::open_read_only(database_path).map_err(|e| e.to_string())?;
    let rows = db
        .saved_dat_evidence_status_for(catalogues, archive_id)
        .map_err(|e| e.to_string())?;
    plan_from_rows(rows, catalogues, true, false, None)
}

/// [`plan_reaudit_for_game`] for several library games, read once. With
/// `read_again` also the results that are current.
pub fn plan_reaudit_for_games(
    database_path: &Path,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    archive_ids: &BTreeSet<i64>,
    read_again: bool,
) -> Result<ReauditPlan, String> {
    let db = Database::open_read_only(database_path).map_err(|e| e.to_string())?;
    let mut rows = Vec::new();
    for id in archive_ids {
        rows.extend(
            db.saved_dat_evidence_status_for(catalogues, *id)
                .map_err(|e| e.to_string())?,
        );
    }
    plan_from_rows(rows, catalogues, true, read_again, None)
}

fn plan_from_rows(
    rows: Vec<crate::database::SavedDatEvidenceRow>,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    include_remote: bool,
    read_again: bool,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<ReauditPlan, String> {
    let mut plan = ReauditPlan {
        saved_rows: rows.len(),
        ..Default::default()
    };
    let mut groups: BTreeMap<(String, String), Vec<ReauditItem>> = BTreeMap::new();
    for row in rows {
        unless_stopped(stop)?;
        use SavedDatEvidenceStatus as S;
        let catalogue = catalogues.get(&row.dat_source_id);
        let block = match row.status {
            S::Current if read_again => None,
            S::Current => {
                plan.current += 1;
                continue;
            }
            S::DoesNotApply => Some(ReauditBlock::DoesNotApply),
            S::FileUnavailable => Some(ReauditBlock::FileUnavailable),
            S::CatalogueUnavailable => Some(ReauditBlock::CatalogueUnavailable),
            // A title the person chose is kept by the check of its own list;
            // all lists together would only say that several entries fit.
            S::OlderRevision | S::OlderRevisionUnconfirmed
                if row.person_chose && catalogue.is_some_and(|list| !list.needs_system) =>
            {
                None
            }
            S::OlderRevision | S::OlderRevisionUnconfirmed => Some(ReauditBlock::AsksAllLists),
            S::ContentUnconfirmed | S::MissingProof | S::FileChanged | S::CatalogueChanged => None,
        };
        let block = block.or_else(|| {
            catalogue
                .is_none_or(|c| c.kind != DatSourceKind::File || c.sha256.is_none())
                .then_some(ReauditBlock::CatalogueUnavailable)
        });
        let platform = row
            .platform
            .as_deref()
            .and_then(crate::canonical_platform_for_alias);
        let block = block.or(platform.is_none().then_some(ReauditBlock::SystemUnknown));
        // Disconnected storage or a deleted file: nothing can be read now, and
        // the saved row is left exactly as it is.
        let on_disk = std::fs::symlink_metadata(&row.path).ok();
        let block = block.or(on_disk.is_none().then_some(ReauditBlock::FileUnavailable));
        let size_bytes = row.size_bytes.or(on_disk.map(|m| m.len()));
        // Last, so what is left out here is exactly what including it reads.
        // A local disc sheet with a remote track is a remote read too.
        let cost = block
            .is_none()
            .then(|| remote_cost(&row.path, include_remote))
            .flatten();
        let remote = cost.is_some();
        let size_bytes = cost.or(size_bytes);
        let block = block.or((remote && !include_remote).then_some(ReauditBlock::RemoteStorage));
        if let Some(block) = block {
            plan.blocked.push(ReauditBlocked {
                archive_id: row.archive_id,
                source_id: row.dat_source_id,
                path: row.path,
                saved_verdict: row.saved_verdict,
                status: Some(row.status),
                size_bytes,
                block,
            });
            continue;
        }
        // A chosen title is asked of its own list alone, whose answer ends
        // nothing that stands by another list: a changed list, no more.
        let status = match row.status {
            S::OlderRevision | S::OlderRevisionUnconfirmed => S::CatalogueChanged,
            status => status,
        };
        groups
            .entry((row.dat_source_id, platform.unwrap_or_default().to_string()))
            .or_default()
            .push(ReauditItem {
                archive_id: row.archive_id,
                path: row.path,
                size_bytes,
                saved_verdict: row.saved_verdict,
                status: Some(status),
                remote,
            });
    }
    plan.groups = groups
        .into_iter()
        .map(|((source_id, platform), items)| ReauditGroup {
            catalogue_name: catalogues
                .get(&source_id)
                .map(|c| c.display_name.clone())
                .unwrap_or_default(),
            source_id,
            platform,
            items,
            pool: Vec::new(),
            chosen_only: false,
        })
        .collect();
    Ok(plan)
}

/// Why games with no saved DAT result are not matched for the first time now.
/// Nothing is guessed: each of these waits for the person or for storage.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FirstMatchWait {
    /// The game has no known system, so no catalogue can be chosen for it.
    SystemUnknown,
    /// No usable catalogue is installed for the system.
    NoCatalogue,
    /// Catalogues are installed for the system, but none of them lists this
    /// kind of file (a hard-disk or disk image where the lists hold flux
    /// dumps only). The file is not read: it could only end undecided.
    KindNotListed,
    /// More than one usable catalogue fits the system. The person chooses
    /// one (Check Games); none is ranked or picked here.
    NeedsChoice { catalogues: Vec<String> },
    /// The system's one catalogue cannot be used for this now (why).
    CatalogueUnusable(String),
    /// The file is missing or its storage is not connected.
    FileUnavailable,
    /// Looking at the file got no answer in time, or an error that proves
    /// nothing (the drive is busy or not answering). Never "missing": it is
    /// planned again next time.
    StorageNotAnswering,
    /// The file is on network or archive-mounted storage, which a check of
    /// many games does not read unless the person includes such games.
    RemoteStorage,
}

/// Which games first-time matching looks at.
#[derive(Clone, Copy, Debug, Default)]
pub struct FirstMatchScope<'a> {
    /// Canonical platform id; games of every other system, and games with no
    /// known system, are not looked at and not counted anywhere.
    pub platform: Option<&'a str>,
    /// Only this library game. The person chose it, so it is read wherever
    /// it is, and although an earlier run listed it in no catalogue.
    pub game: Option<i64>,
    /// Only these library games, chosen by the person (so read wherever they
    /// are). Unlike `game`, a game already listed in no catalogue of the
    /// current set, unchanged since, is not read again.
    pub games: Option<&'a BTreeSet<i64>>,
    /// Of these games, also the ones already listed in no catalogue: the
    /// person asked for their files to be read again.
    pub read_again: bool,
    /// Plan games on network and archive-mounted storage too: only for a
    /// person who then confirms [`ReauditPlan::remote_included`].
    pub include_remote: bool,
    /// Also plan games inside archive mounts (Ratarmount) that are backed by
    /// local archives. Real network storage and other FUSE mounts stay out.
    pub archive_mounts: bool,
    /// Raised to give planning up (it then fails with [`PLANNING_STOPPED`]).
    pub stop: Option<&'a std::sync::atomic::AtomicBool>,
    /// Only these catalogues (source IDs) of each system, chosen by the
    /// person in the catalogue selector; the others are left out, not
    /// counted as unusable. `None`: every catalogue of the system.
    pub sources: Option<&'a BTreeSet<String>>,
}

/// What a planning call that was asked to stop answers. Nothing was saved.
pub const PLANNING_STOPPED: &str = "stopped while getting ready; nothing was changed";

thread_local! {
    static PROGRESS: std::cell::RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicU64>>> =
        const { std::cell::RefCell::new(None) };
}

/// From now on `counter` goes up with every game and catalogue this thread
/// looks at while it plans or counts. One that stands still for long means the
/// thread waits for storage that does not answer, where no stop reaches it.
pub fn show_progress_in(counter: std::sync::Arc<std::sync::atomic::AtomicU64>) {
    PROGRESS.with_borrow_mut(|progress| *progress = Some(counter));
}

pub(crate) fn note_progress() {
    PROGRESS.with_borrow(|progress| {
        if let Some(counter) = progress {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });
}

/// Fails once `stop` is raised: planning a large library reads for minutes,
/// and a person's Pause must not wait for it.
pub(super) fn unless_stopped(stop: Option<&std::sync::atomic::AtomicBool>) -> Result<(), String> {
    note_progress();
    match stop {
        Some(stop) if stop.load(std::sync::atomic::Ordering::Relaxed) => {
            Err(PLANNING_STOPPED.into())
        }
        _ => Ok(()),
    }
}

/// Games that wait for the same reason on the same system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FirstMatchWaiting {
    pub platform: Option<String>,
    pub wait: FirstMatchWait,
    pub games: usize,
}

/// What first-time matching would do. Built from library rows, saved-row
/// ids and file metadata only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FirstMatchPlan {
    /// The games to check, one group per system and its one catalogue. Run
    /// it with [`run_reaudit`], exactly like a re-check.
    pub plan: ReauditPlan,
    /// Library games that already have a saved DAT result for the catalogue
    /// that would be used (or that cannot be planned now and have any saved
    /// result). Left alone here; [`plan_reaudit`] is what checks those again.
    pub already_checked: usize,
    /// Planned games that a check against several lists can settle without
    /// reading them: EmuWiz's own checksum of the unchanged file is saved
    /// ([`super::saved_checksum`]). They are looked up first
    /// ([`Self::saved_checksums_first`]).
    pub checksum_saved: BTreeSet<i64>,
    /// Planned games with an earlier answer from the lists of their own
    /// system, whatever those lists held then. The same games the collection
    /// counts call "checked before, to be checked again"; a game only another
    /// system's list was asked about is not one of them.
    pub asked_before: BTreeSet<i64>,
    /// Planned games whose only saved results are from other catalogues
    /// (another system's, or one since removed). Those rows are kept as they
    /// are; the game is matched against its own system's catalogue.
    pub checked_elsewhere: usize,
    /// Planned games a previous run already tried against these same
    /// catalogue bytes without saving a result. A limited run takes them
    /// last, so it always reaches games never tried.
    pub retry: BTreeSet<i64>,
    /// Of [`Self::retry`]: games whose earlier answer was definitive
    /// ([`PriorAttempt::Settled`]).
    pub settled_before: BTreeSet<i64>,
    /// Planned games whose earlier check gave a definitive answer (the
    /// catalogues disagreed, none listed it …) against catalogues that have
    /// changed since, the file unchanged. They are checked again (from stored
    /// hashes where there are some), but meanwhile they are "checked before;
    /// the catalogues changed", never "not checked yet".
    pub checked_before_catalogues_changed: BTreeSet<i64>,
    /// Of [`Self::retry`]: games that failed for a reason that can pass, too
    /// recently to try again automatically ([`PriorAttempt::RetryLater`]).
    pub retry_later: BTreeSet<i64>,
    /// Games without a saved result that cannot be matched now, by system
    /// and reason, in a stable order.
    pub waiting: Vec<FirstMatchWaiting>,
    /// The same games one by one: `(system if known, reason)` per library id.
    pub waiting_games: BTreeMap<i64, (Option<String>, FirstMatchWait)>,
    /// The games counted in [`Self::not_listed`], by library id.
    pub not_listed_games: BTreeSet<i64>,
    /// Games already checked against every catalogue of their system's
    /// current catalogue set and listed in none, unchanged since. Not read.
    pub not_listed: usize,
    /// Rows the Library does not list as games: old locations another row
    /// replaces, and absent rows of a source no longer configured (the same
    /// rule as the Library's). Never planned and never "waiting"; the rows
    /// are kept as they are.
    pub old_locations: usize,
    /// The [`FirstMatchWait::RemoteStorage`] games, and the size of reading
    /// them. Not failed, not unmatched.
    pub remote_skipped: RemoteCount,
    /// Catalogues installed for a system that the check cannot use for it
    /// (not a game list for that system, say), with why: `(system,
    /// catalogue, reason)`. The rest of the system's catalogues are used.
    pub not_eligible: Vec<(String, String, String)>,
}

impl FirstMatchPlan {
    pub fn waiting_games(&self) -> usize {
        self.waiting.iter().map(|waiting| waiting.games).sum()
    }

    /// Puts the games before all others that are only looked up, not read: when
    /// lists were added or replaced, every game the earlier lists did not name
    /// gets its answer at once, for the cost of a look. Nothing has to ask for
    /// it: a changed set of lists makes the earlier answers lapse, and the
    /// next plan has those games again.
    ///
    /// The others follow with the games never checked ahead of those that
    /// were: a game that has to be read a second time never keeps one waiting
    /// that has no answer at all.
    pub fn saved_checksums_first(&mut self) {
        let mut rest = ReauditPlan {
            groups: std::mem::take(&mut self.plan.groups),
            ..Default::default()
        };
        let saved = &self.checksum_saved;
        rest.last(|_, id| !saved.contains(&id));
        rest.last(|_, id| self.read_a_second_time(id));
        self.plan.groups = rest.groups;
    }

    /// Whether the planned game was checked before and has to be read again.
    fn read_a_second_time(&self, id: i64) -> bool {
        !self.checksum_saved.contains(&id)
            && (self.asked_before.contains(&id)
                || self.checked_before_catalogues_changed.contains(&id)
                || self.retry.contains(&id))
    }

    /// The games of the plan that go before saved results to check again
    /// (answered without a read, or never checked), and those that go after.
    /// Both in the order they have here.
    pub(super) fn around_rechecks(&self) -> (ReauditPlan, ReauditPlan) {
        let (mut before, mut after) = (ReauditPlan::default(), ReauditPlan::default());
        for group in &self.plan.groups {
            let (late, soon): (Vec<_>, Vec<_>) = group.items.iter().cloned().partition(|item| {
                item.status.is_some() || self.read_a_second_time(item.archive_id)
            });
            for (plan, items) in [(&mut before, soon), (&mut after, late)] {
                if !items.is_empty() {
                    plan.groups.push(ReauditGroup {
                        items,
                        ..group.clone()
                    });
                }
            }
        }
        (before, after)
    }

    /// How many games go before them.
    pub(super) fn games_before_rechecks(&self) -> usize {
        (self.plan.groups.iter().flat_map(|group| &group.items))
            .filter(|item| item.status.is_none() && !self.read_a_second_time(item.archive_id))
            .count()
    }

    /// Puts the games that are verified by an older revision behind all others.
    pub fn older_revisions_last(&mut self) {
        let older: BTreeSet<i64> = (self.plan.groups.iter().flat_map(|group| &group.items))
            .filter(|item| item.status.is_some())
            .map(|item| item.archive_id)
            .collect();
        self.plan.last(|_, id| older.contains(&id));
    }

    /// Keeps at most `limit` games to check; the rest wait for a later run
    /// (counted as left out of this run). Games never tried come first, in
    /// plan order, then games tried before without a result; so repeating a
    /// limited run always moves on instead of retrying the same games.
    pub fn truncated(mut self, limit: usize) -> Self {
        let mut budget = limit;
        let mut keep: Vec<Vec<bool>> = self
            .plan
            .groups
            .iter()
            .map(|group| vec![false; group.items.len()])
            .collect();
        for retried in [false, true] {
            for (group, kept) in self.plan.groups.iter().zip(keep.iter_mut()) {
                for (item, kept) in group.items.iter().zip(kept.iter_mut()) {
                    if budget > 0 && self.retry.contains(&item.archive_id) == retried {
                        *kept = true;
                        budget -= 1;
                    }
                }
            }
        }
        for (group, kept) in self.plan.groups.iter_mut().zip(keep) {
            let items = std::mem::take(&mut group.items);
            for (item, kept) in items.into_iter().zip(kept) {
                if kept {
                    group.items.push(item);
                } else {
                    self.plan.blocked.push(ReauditBlocked {
                        archive_id: item.archive_id,
                        source_id: group.source_id.clone(),
                        path: item.path,
                        saved_verdict: item.saved_verdict,
                        status: item.status,
                        size_bytes: item.size_bytes,
                        block: ReauditBlock::LeftOutOfThisRun,
                    });
                }
            }
        }
        self.plan.groups.retain(|group| !group.items.is_empty());
        let planned: BTreeSet<i64> = self
            .plan
            .groups
            .iter()
            .flat_map(|group| group.items.iter().map(|item| item.archive_id))
            .collect();
        self.retry.retain(|id| planned.contains(id));
        self.settled_before.retain(|id| planned.contains(id));
        self.checked_before_catalogues_changed
            .retain(|id| planned.contains(id));
        self.retry_later.retain(|id| planned.contains(id));
        self.checksum_saved.retain(|id| planned.contains(id));
        self
    }

    /// For automatic runs: drops the games an earlier run already answered
    /// definitively against these catalogue bytes, and the ones that failed
    /// for a reason that can pass less than a day ago; both with the file
    /// unchanged since. Returns how many of each. A person's own check reads
    /// them all.
    pub fn for_automatic_run(&mut self) -> (usize, usize) {
        let settled = std::mem::take(&mut self.settled_before);
        let later = std::mem::take(&mut self.retry_later);
        for group in &mut self.plan.groups {
            group.items.retain(|item| {
                !settled.contains(&item.archive_id) && !later.contains(&item.archive_id)
            });
        }
        self.retry
            .retain(|id| !settled.contains(id) && !later.contains(id));
        let retry = &self.retry;
        self.plan.last(|_, id| retry.contains(&id));
        (settled.len(), later.len())
    }

    /// Games left out of this run by a limit.
    pub fn left_out(&self) -> usize {
        self.plan
            .blocked
            .iter()
            .filter(|blocked| blocked.block == ReauditBlock::LeftOutOfThisRun)
            .count()
    }
}

/// The rows the Library lists elsewhere than as games: superseded old
/// locations and retired rows of sources no longer configured (see
/// `Library::with_history_retiring` in the GUI, which applies the same two
/// rules). Reads EmuWiz's own rename journals beside the database and, for
/// rows of removed sources only, whether their old path still exists. Every
/// page that lists or counts games leaves these out by this one rule.
pub(crate) fn old_location_rows(
    db: &Database,
    database_path: &Path,
    archives: &[crate::PersistedArchive],
) -> Result<std::collections::HashSet<i64>, String> {
    Ok(
        crate::record_standing::library_record_standings(db, database_path, archives)
            .map_err(|e| e.to_string())?
            .iter()
            .filter(|(_, standing)| !standing.is_current_game())
            .map(|(id, _)| *id)
            .collect(),
    )
}

/// A planned group: catalogue name, catalogue set (if any) and games.
type PlannedGroup = (String, Vec<PoolCatalogue>, Vec<ReauditItem>);

/// Lists the library games that have no saved DAT result at all and groups
/// the ones a check can cover: a known system with usable installed
/// catalogues. `for_platform` is the catalogue rule Check Games uses
/// ([`ReauditCatalogues::for_platform`]). When it finds several, none is
/// ranked or picked: the game is matched against every one of them that can
/// be used for the system (a catalogue set; see [`run_reaudit`]), and only a
/// single identity they agree on is ever saved. `resolve` reads one of them
/// by source id, to tell whether the check can use it for the system.
///
/// Opens the library read-only and reads no game content. Writes nothing but
/// its own notes on what the zips hold, beside the library.
pub fn plan_first_matching(
    database_path: &Path,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    for_platform: &dyn Fn(&str) -> Result<ResolvedCatalogue, CatalogueResolveError>,
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
) -> Result<FirstMatchPlan, String> {
    plan_first_matching_for(database_path, catalogues, for_platform, resolve, None)
}

/// [`plan_first_matching`] limited to one system: `only` is a canonical
/// platform id ([`crate::canonical_platform_for_alias`]). Games of every
/// other system, and games with no known system, are not looked at and are
/// not counted anywhere in the plan, so the plan describes that system
/// alone. `None` is exactly [`plan_first_matching`].
pub fn plan_first_matching_for(
    database_path: &Path,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    for_platform: &dyn Fn(&str) -> Result<ResolvedCatalogue, CatalogueResolveError>,
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    only: Option<&str>,
) -> Result<FirstMatchPlan, String> {
    plan_first_matching_in(
        database_path,
        catalogues,
        for_platform,
        resolve,
        FirstMatchScope {
            platform: only,
            ..Default::default()
        },
    )
}

/// [`plan_first_matching`] for the games `scope` names.
pub fn plan_first_matching_in(
    database_path: &Path,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    for_platform: &dyn Fn(&str) -> Result<ResolvedCatalogue, CatalogueResolveError>,
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    scope: FirstMatchScope<'_>,
) -> Result<FirstMatchPlan, String> {
    // Where planning spends its time, logged once at the end (owner r9: the
    // count's planning took 90-150 s with nothing read from disk).
    let mut spent = PlanTimes::default();
    let began = std::time::Instant::now();
    let db = Database::open_read_only(database_path).map_err(|e| e.to_string())?;
    let saved = db.saved_dat_result_sources().map_err(|e| e.to_string())?;
    let unlisted = db.saved_dat_unlisted_sources().map_err(|e| e.to_string())?;
    let older = db
        .verified_by_other_content(catalogues)
        .map_err(|e| e.to_string())?;
    let before_dim = db
        .unlisted_before_raw_disks_as_dim()
        .map_err(|e| e.to_string())?;
    // (game, catalogue): what a previous run that saved nothing found.
    let tried: HashMap<(i64, String), crate::database::DatRecheckAttempt> = db
        .dat_recheck_attempts()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|note| ((note.archive_id, note.dat_source_id.clone()), note))
        .collect();
    let now_unix = planning_now();
    // What EmuWiz learned since makes some of those answers say nothing now.
    let rules = RuleDates::read_and_add(database_path);
    let not_listed = db.catalogue_set_no_matches().map_err(|e| e.to_string())?;
    spent.saved_rows = began.elapsed();
    let at = std::time::Instant::now();
    let mut archives = db.load_archives().map_err(|e| e.to_string())?;
    archives.sort_by_key(|archive| archive.id);
    spent.games_loaded = at.elapsed();
    let mut first = FirstMatchPlan::default();
    let at = std::time::Instant::now();
    let old_locations = old_location_rows(&db, database_path, &archives)?;
    spent.old_locations = at.elapsed();
    archives.retain(|archive| {
        let old = old_locations.contains(&archive.id);
        if old
            && scope.game.is_none_or(|only| only == archive.id)
            && scope.games.is_none_or(|only| only.contains(&archive.id))
        {
            first.old_locations += 1;
        }
        !old
    });
    // Archive mounts backed by local archives, looked at once for this plan.
    let archive_mounts = scope.archive_mounts.then(|| {
        let mut mounts = super::archive_mounts::ArchiveMounts::load();
        mounts.probe(std::time::Duration::from_secs(3));
        mounts
    });
    let zip_kinds = super::zip_kinds::SaveAtEnd(super::zip_kinds::ZipKinds::beside(database_path));
    // The archives behind each local archive collection, looked at once.
    let mut backings: HashMap<Vec<PathBuf>, Option<u64>> = HashMap::new();
    // Every look at a game's file is bounded: a collection mount that stops
    // answering makes its games wait, never stops planning.
    let gate = crate::bounded_paths::PathGate::new();
    // By system, and whether for its packages: only those are compared with
    // the package lists of the other PlayStations.
    let mut choice: BTreeMap<(&'static str, bool), Result<Choice, FirstMatchWait>> =
        BTreeMap::new();
    let mut groups: BTreeMap<(String, &'static str), PlannedGroup> = BTreeMap::new();
    let mut waiting: BTreeMap<(Option<String>, FirstMatchWait), usize> = BTreeMap::new();
    for archive in archives {
        unless_stopped(scope.stop)?;
        let platform = archive
            .platform
            .as_deref()
            .and_then(crate::canonical_platform_for_alias);
        if scope.platform.is_some_and(|only| platform != Some(only))
            || scope.game.is_some_and(|only| archive.id != only)
            || scope.games.is_some_and(|only| !only.contains(&archive.id))
        {
            continue;
        }
        let saved_here = saved.get(&archive.id);
        // A game with any saved result that cannot be planned now is left to
        // the re-check; it is not "waiting" for a first match.
        let game_id = archive.id;
        let mut wait = |key: (Option<String>, FirstMatchWait)| {
            if saved_here.is_some() {
                first.already_checked += 1;
            } else {
                first.waiting_games.insert(game_id, key.clone());
                *waiting.entry(key).or_insert(0) += 1;
            }
        };
        let Some(platform) = platform else {
            wait((None, FirstMatchWait::SystemUnknown));
            continue;
        };
        let at = std::time::Instant::now();
        let package = asks_package_lists(platform, &archive.absolute_path);
        let fresh = !choice.contains_key(&(platform, package));
        let own = choice.entry((platform, false)).or_insert_with(|| {
            catalogues_for(
                platform,
                catalogues,
                for_platform,
                resolve,
                &mut first.not_eligible,
                scope.stop,
                scope.sources,
            )
        });
        let catalogue = if package {
            let own = own.clone();
            choice.entry((platform, true)).or_insert_with(|| {
                with_package_lists(
                    platform,
                    own,
                    catalogues,
                    resolve,
                    scope.stop,
                    scope.sources,
                )
            })
        } else {
            own
        };
        if fresh {
            spent.catalogues += at.elapsed();
        }
        // Borrowed: most games are skipped below, and a system can have many
        // catalogues.
        let Choice {
            source_id,
            name: catalogue_name,
            sha256: catalogue_sha,
            pool,
            kinds,
        } = match &*catalogue {
            Ok(choice) => choice,
            Err(why) => {
                wait((Some(platform.to_string()), why.clone()));
                continue;
            }
        };
        // Already has a result from this very catalogue (or one of the set):
        // the re-check's job. But "not in this catalogue" from one of several
        // is no answer from the others (one may have been added since), so
        // that game is matched against the whole set; the set's own "listed
        // in none" record below then stops it being read again. The same for
        // an X68000 "not in this catalogue" from before raw disks were
        // compared with DIM images: read once more, then it is marked. And for
        // a match by an older revision of a list, which stands until all the
        // lists of its system were asked.
        let by_older = |source: &String| older.contains(&(archive.id, source.clone()));
        if saved_here.is_some_and(|sources| {
            (sources.contains(source_id)
                && !by_older(source_id)
                && !before_dim.contains(&(archive.id, source_id.clone(), catalogue_sha.clone())))
                || pool.iter().any(|c| {
                    sources.contains(&c.source_id)
                        && !unlisted.contains(&(archive.id, c.source_id.clone()))
                        && !by_older(&c.source_id)
                })
        }) {
            first.already_checked += 1;
            continue;
        }
        // Before the kind check: a file that is gone from this place is an old
        // location, not a game that needs a catalogue.
        // Disconnected storage, a deleted file, or a row the last scan found
        // missing: nothing can be read now.
        let at = std::time::Instant::now();
        // The look and, for a file not found, the look at its folder that
        // tells missing from away both run inside the bounded look: a
        // collection that stops answering makes the game wait, and Stop
        // still works.
        let looked = {
            let path = archive.absolute_path.clone();
            gate.ask(&archive.absolute_path, move || {
                std::fs::symlink_metadata(&path)
                    .map_err(|error| crate::storage_state::error_kind(&path, &error))
            })
        };
        spent.looks += at.elapsed();
        spent.looked += 1;
        if archive.last_verified_missing_at.is_some() {
            wait((Some(platform.to_string()), FirstMatchWait::FileUnavailable));
            continue;
        }
        let on_disk = match looked {
            Some(Ok(metadata)) => Some(metadata),
            Some(Err(
                crate::storage_state::ErrorKind::Missing
                | crate::storage_state::ErrorKind::CollectionAway
                | crate::storage_state::ErrorKind::Offline,
            )) => {
                wait((Some(platform.to_string()), FirstMatchWait::FileUnavailable));
                continue;
            }
            // No answer in time, or an error that proves nothing.
            _ => {
                wait((
                    Some(platform.to_string()),
                    FirstMatchWait::StorageNotAnswering,
                ));
                continue;
            }
        };
        // Nothing is read when no installed catalogue of the system could
        // match this kind of file (a hard-disk image or an Amiga archive when
        // the lists hold floppy images only): it waits as 'no catalogue
        // available', with the import action, instead of costing a read.
        let backing = archive_mounts.as_ref().and_then(|mounts| {
            if !mounts.readable(&archive.absolute_path) {
                return None;
            }
            let sources = mounts.answering_sources(&archive.absolute_path)?;
            *backings
                .entry(sources.clone())
                .or_insert_with(|| super::zip_kinds::backing_digest(&sources))
        });
        let notes = on_disk.as_ref().map(|seen| (&*zip_kinds.0, seen, backing));
        // Decided before the ZIP is opened: a ZIP on network storage this plan
        // leaves out is not opened just to learn its kind (it can never be
        // noted for later, so every count opened it again). Its kind stays
        // unknown and it waits below as remote storage, not read: never as
        // 'no catalogue available', never as missing.
        let include_remote = scope.include_remote
            || scope.game.is_some()
            || scope.games.is_some()
            || archive_mounts
                .as_ref()
                .is_some_and(|mounts| mounts.readable(&archive.absolute_path));
        let at = std::time::Instant::now();
        let unread_remote_zip = !include_remote
            && is_zip(&archive.absolute_path)
            && crate::identity_source::hashing::is_remote(&archive.absolute_path);
        let kind_not_listed =
            !unread_remote_zip && no_catalogue_lists_kind(&archive.absolute_path, kinds, notes);
        spent.kinds += at.elapsed();
        if kind_not_listed {
            wait((Some(platform.to_string()), FirstMatchWait::KindNotListed));
            continue;
        }
        // Read against this very catalogue set before, listed in none, and
        // nothing about the game, its system or the set has changed since.
        if !pool.is_empty()
            && scope.game.is_none()
            && !scope.read_again
            && not_listed.get(&archive.id).is_some_and(|record| {
                record.holds(
                    &archive.absolute_path,
                    archive.size_bytes,
                    platform,
                    catalogue_sha,
                    archive.last_verified_missing_at.is_some(),
                ) && !rules.outdated(
                    &Earlier {
                        platform,
                        path: &archive.absolute_path,
                        answer: Answer::InNoList,
                    },
                    &record.checked_at,
                )
            })
        {
            first.not_listed += 1;
            first.not_listed_games.insert(archive.id);
            continue;
        }
        // Listed in none of the lists there were then, and the file is the
        // one that was read: it is asked again, and was checked before.
        if not_listed.get(&archive.id).is_some_and(|record| {
            record.platform == platform
                && record.is_of_this_file(&archive.absolute_path, archive.size_bytes)
        }) {
            first.checked_before_catalogues_changed.insert(archive.id);
        }
        // Last, so what is left out here is exactly what including it reads.
        let at = std::time::Instant::now();
        let cost = remote_cost(&archive.absolute_path, include_remote);
        spent.storage += at.elapsed();
        let remote = cost.is_some();
        let size_bytes = cost.or(archive.size_bytes).or(on_disk.map(|m| m.len()));
        if remote && !include_remote {
            first.remote_skipped.add(size_bytes.unwrap_or(0));
            first.waiting_games.insert(
                archive.id,
                (Some(platform.to_string()), FirstMatchWait::RemoteStorage),
            );
            *waiting
                .entry((Some(platform.to_string()), FirstMatchWait::RemoteStorage))
                .or_insert(0) += 1;
            continue;
        }
        let stands = saved_here.is_some_and(|sources| sources.iter().any(by_older));
        if stands {
            first.checked_before_catalogues_changed.insert(archive.id);
        } else if saved_here.is_some() {
            first.checked_elsewhere += 1;
        }
        // A game that stands by an older revision goes last whatever is saved
        // for it: after an update of many lists that is most of the library,
        // so nothing is asked for those.
        if !stands
            && saved_here.is_some()
            && db
                .saved_dat_evidence_status_for(catalogues, archive.id)
                .is_ok_and(|rows| rows.iter().any(answered_for_its_system))
        {
            first.asked_before.insert(archive.id);
        }
        // Only a check against several lists looks a saved checksum up, and it
        // is the file's own: for a file compared by what is inside it, or in
        // another form, it answers nothing and the game has to be read. A ZIP
        // that was in no list is asked through its directory; the few the new
        // lists could have are read after all, so a large one waits its turn.
        let by_checksum =
            super::carried_answers::own_checksum_answers(platform, &archive.absolute_path);
        let zip = is_zip(&archive.absolute_path);
        let small = size_bytes.is_some_and(|size| size <= SMALL_ZIP);
        if !stands && !pool.is_empty() && by_checksum && (!zip || small) {
            let usable = |saved: &PersistedLibraryDatIdentity| {
                super::saved_checksum::reason_to_read(&archive.absolute_path, saved).is_none()
            };
            let in_no_list = not_listed.get(&archive.id);
            if in_no_list.is_some_and(|record| usable(&record.facts))
                || (!zip
                    && saved_here.is_some()
                    && db
                        .library_dat_identities_for_item(archive.id)
                        .is_ok_and(|saved| saved.iter().any(usable)))
            {
                first.checksum_saved.insert(archive.id);
            }
        }
        let note = tried.get(&(archive.id, source_id.clone()));
        let note = if note.is_some_and(|note| rules.outdated_note(platform, note)) {
            // Checked before, and asked again in the usual order.
            first.checked_before_catalogues_changed.insert(archive.id);
            None
        } else {
            note
        };
        let digest = note.map(|_| {
            if pool.is_empty() {
                super::dim_contents::answer_digest(platform, catalogue_sha)
            } else {
                catalogue_sha.clone()
            }
        });
        let prior = note.zip(digest.as_deref()).and_then(|(note, digest)| {
            prior_attempt(note, Some(digest), &archive.absolute_path, now_unix)
        });
        if !matches!(prior, Some(PriorAttempt::Settled))
            && let Some((note, digest)) = note.zip(digest.as_deref())
            && checked_before_other_catalogues(note, digest, &archive.absolute_path)
        {
            first.checked_before_catalogues_changed.insert(archive.id);
        }
        if let Some(prior) = prior {
            let earlier_rule = note.is_some_and(answered_under_an_earlier_rule);
            if prior != PriorAttempt::RetryDue || !earlier_rule {
                first.retry.insert(archive.id);
            }
            match prior {
                PriorAttempt::Settled => first.settled_before.insert(archive.id),
                PriorAttempt::RetryLater => first.retry_later.insert(archive.id),
                PriorAttempt::RetryDue => false,
            };
        }
        groups
            .entry((source_id.clone(), platform))
            .or_insert_with(|| (catalogue_name.clone(), pool.clone(), Vec::new()))
            .2
            .push(ReauditItem {
                archive_id: archive.id,
                path: archive.absolute_path,
                size_bytes,
                saved_verdict: if stands {
                    "verified_single_match".into()
                } else {
                    String::new()
                },
                status: stands.then_some(SavedDatEvidenceStatus::OlderRevision),
                remote,
            });
    }
    first.plan.groups = groups
        .into_iter()
        .map(
            |((source_id, platform), (catalogue_name, pool, items))| ReauditGroup {
                catalogue_name,
                source_id,
                platform: platform.to_string(),
                items,
                pool,
                chosen_only: false,
            },
        )
        .collect();
    first.waiting = waiting
        .into_iter()
        .map(|((platform, wait), games)| FirstMatchWaiting {
            platform,
            wait,
            games,
        })
        .collect();
    // A stop while the last system's catalogues were read left a reason that
    // is not true of them: no such plan is ever returned.
    unless_stopped(scope.stop)?;
    spent.all = began.elapsed();
    log::info!("first-match plan: {}", spent.words());
    Ok(first)
}

/// Where [`plan_first_matching_in`] spent its time (a log line only).
#[derive(Default)]
struct PlanTimes {
    all: std::time::Duration,
    saved_rows: std::time::Duration,
    games_loaded: std::time::Duration,
    old_locations: std::time::Duration,
    catalogues: std::time::Duration,
    looks: std::time::Duration,
    looked: usize,
    kinds: std::time::Duration,
    storage: std::time::Duration,
}

impl PlanTimes {
    fn words(&self) -> String {
        let s = |d: std::time::Duration| format!("{:.1} s", d.as_secs_f64());
        let rest = self.all.saturating_sub(
            self.saved_rows
                + self.games_loaded
                + self.old_locations
                + self.catalogues
                + self.looks
                + self.kinds
                + self.storage,
        );
        format!(
            "{} in all: saved results and notes {}, games loaded {}, old locations {}, catalogues chosen {}, \
             files looked at {} ({} games), file kinds {}, storage kind {}, the rest {}",
            s(self.all),
            s(self.saved_rows),
            s(self.games_loaded),
            s(self.old_locations),
            s(self.catalogues),
            s(self.looks),
            self.looked,
            s(self.kinds),
            s(self.storage),
            s(rest)
        )
    }
}

/// A ZIP up to this size is read in about a second.
const SMALL_ZIP: u64 = 64 * 1024 * 1024;

/// Whether a saved result is an answer, or what is left of one, from a list
/// of the game's own system: what the collection counts call checked before.
fn answered_for_its_system(row: &SavedDatEvidenceRow) -> bool {
    use SavedDatEvidenceStatus as S;
    match row.status {
        S::Current | S::CatalogueUnavailable => row.about_its_system,
        S::MissingProof | S::FileChanged | S::ContentUnconfirmed | S::CatalogueChanged => true,
        S::OlderRevision | S::OlderRevisionUnconfirmed => true,
        S::DoesNotApply | S::FileUnavailable => false,
    }
}

/// The catalogue(s) first-time matching uses for one system.
#[derive(Clone, Debug)]
struct Choice {
    /// The one catalogue, or [`catalogue_set_key`] for a set.
    source_id: String,
    name: String,
    /// Of the one catalogue, or the [`crate::database::CatalogueSet`] digest.
    sha256: String,
    /// The set: two or more, sorted by source id. Empty for one catalogue.
    pool: Vec<PoolCatalogue>,
    /// The kinds of file any of them lists.
    kinds: BTreeSet<String>,
}

impl Choice {
    /// The catalogues it is made of.
    fn source_ids(&self) -> Vec<&str> {
        if self.pool.is_empty() {
            return vec![&self.source_id];
        }
        self.pool.iter().map(|one| one.source_id.as_str()).collect()
    }
}

/// A catalogue a re-check can resolve again by id, with a content digest to
/// bind the results to: (source id, display name, digest).
fn bindable(
    source_id: &str,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
) -> Option<(String, String, String)> {
    catalogues
        .get(source_id)
        .filter(|c| c.kind == DatSourceKind::File)
        .and_then(|c| {
            c.sha256
                .clone()
                .map(|sha| (source_id.to_string(), c.display_name.clone(), sha))
        })
}

/// The catalogue(s) the packages of `platform` are compared with: the
/// system's own (`own`, of [`catalogues_for`]) and, for a PlayStation, the
/// package lists of the others. A package is kept under the PlayStation it
/// is played on, which is often not the one its game was made for; the list
/// that names it gives its title and never its system. Its discs keep `own`
/// alone: a package list says nothing about them, so one that is added or
/// renewed never has them checked again.
fn with_package_lists(
    platform: &str,
    own: Result<Choice, FirstMatchWait>,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    stop: Option<&std::sync::atomic::AtomicBool>,
    sources: Option<&BTreeSet<String>>,
) -> Result<Choice, FirstMatchWait> {
    if !matches!(&own, Ok(_) | Err(FirstMatchWait::NoCatalogue)) {
        return own;
    }
    let used: BTreeSet<&str> = own.iter().flat_map(Choice::source_ids).collect();
    let mut packages = package_lists(platform, catalogues, resolve, &used, stop, sources)?;
    if packages.is_empty() {
        return own;
    }
    match own {
        Ok(own) if own.pool.is_empty() => {
            let resolved = resolve(&own.source_id).map_err(|why| {
                FirstMatchWait::CatalogueUnusable(format!("{} cannot be read now: {why}", own.name))
            })?;
            packages.push(PoolCatalogue {
                rank: super::release_names::naming_rank(resolved.ecosystem, &own.name),
                source_id: own.source_id,
                display_name: own.name,
                sha256: own.sha256,
                kinds: own.kinds,
                packages_only: false,
            });
        }
        Ok(own) => packages.extend(own.pool),
        Err(_) => {}
    }
    packages.sort_by(|a, b| a.source_id.cmp(&b.source_id));
    Ok(Choice {
        source_id: package_set_key(platform),
        name: format!("{} catalogues for {platform}", packages.len()),
        sha256: pool_set(platform, &packages).sha256(),
        kinds: packages
            .iter()
            .flat_map(|c| c.kinds.iter().cloned())
            .collect(),
        pool: packages,
    })
}

/// [`super::release_names::naming_rank`], after every other list where it is
/// only what is left of an older revision.
fn rank_of(ecosystem: super::model::DatEcosystem, name: &str, older_part: bool) -> u8 {
    let rank = super::release_names::naming_rank(ecosystem, name);
    if older_part {
        super::release_names::rank_of_older_part(rank)
    } else {
        rank
    }
}

/// The installed lists of PlayStation packages that are none of `platform`'s
/// own. One that cannot be used now is left out: the system's own lists work
/// without it.
fn package_lists(
    platform: &str,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    used: &BTreeSet<&str>,
    stop: Option<&std::sync::atomic::AtomicBool>,
    sources: Option<&BTreeSet<String>>,
) -> Result<Vec<PoolCatalogue>, FirstMatchWait> {
    let mut lists = Vec::new();
    for one in catalogues.values() {
        if super::catalogue_recognition::playstation_package_list(&one.display_name).is_none()
            || used.contains(one.source_id.as_str())
            || sources.is_some_and(|only| !only.contains(&one.source_id))
        {
            continue;
        }
        if let Err(why) = unless_stopped(stop) {
            return Err(FirstMatchWait::CatalogueUnusable(why));
        }
        let Some((source_id, display_name, sha256)) = bindable(&one.source_id, catalogues) else {
            continue;
        };
        let Ok(resolved) = resolve(&source_id) else {
            continue;
        };
        if !super::library_verification::is_for_packages_only(
            &resolved.parsed,
            resolved.assigned_platform.as_deref(),
            resolved.chosen_platform(),
            platform,
        ) || super::library_verification::catalogue_fits_platform(&resolved, platform).is_err()
        {
            continue;
        }
        lists.push(PoolCatalogue {
            rank: rank_of(resolved.ecosystem, &display_name, one.older_part),
            kinds: rom_kinds(&resolved, platform),
            source_id,
            display_name,
            sha256,
            packages_only: true,
        });
    }
    Ok(lists)
}

/// What `for_platform` answers, and Arcade's lists for an arcade-machine
/// system without one of its own. A MAME arcade list lists every arcade
/// machine, so it is the catalogue of all of them (a laserdisc arcade game is
/// a MAME machine listed under its own set name). It stays assigned to Arcade;
/// it is used for the others through this rule, matched by member hashes like
/// any list. With several lists for Arcade all are handed on: those that are
/// not for `platform` are left out where each is looked at.
fn with_the_arcade_lists(
    platform: &str,
    for_platform: &dyn Fn(&str) -> Result<ResolvedCatalogue, CatalogueResolveError>,
) -> Result<ResolvedCatalogue, CatalogueResolveError> {
    let own = for_platform(platform);
    if !super::library_verification::is_arcade_machine_system(platform)
        || !matches!(
            own,
            Err(CatalogueResolveError::NoCatalogueForPlatform { .. })
        )
    {
        return own;
    }
    match for_platform("Arcade") {
        Ok(mame) if mame.ecosystem == super::model::DatEcosystem::MAMEArcade => Ok(mame),
        several @ Err(CatalogueResolveError::MultipleCandidates { .. }) => several,
        _ => own,
    }
}

/// The catalogue first-time matching may use for `platform`, or every
/// catalogue of the system when there are several, or why there is none.
///
/// Of several, a catalogue the verification itself would refuse for the
/// system before reading any game (another system's list, a list that is
/// not games, one without content hashes) is left out and reported in
/// `not_eligible`. One that could be used but cannot be bound to its bytes
/// (a folder, no digest) or cannot be read now makes the whole system wait:
/// matching against only some of a system's usable catalogues could miss
/// the one that disagrees.
fn catalogues_for(
    platform: &str,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    for_platform: &dyn Fn(&str) -> Result<ResolvedCatalogue, CatalogueResolveError>,
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    not_eligible: &mut Vec<(String, String, String)>,
    stop: Option<&std::sync::atomic::AtomicBool>,
    sources: Option<&BTreeSet<String>>,
) -> Result<Choice, FirstMatchWait> {
    let unbindable = || {
        FirstMatchWait::CatalogueUnusable(
            "the catalogue is not a single readable file with a content digest".into(),
        )
    };
    let arcade_machines = super::library_verification::is_arcade_machine_system(platform);
    let first = with_the_arcade_lists(platform, for_platform);
    let candidates = match first {
        Ok(resolved) => {
            if resolved.ecosystem == super::model::DatEcosystem::MAMEArcade && !arcade_machines {
                return Err(FirstMatchWait::CatalogueUnusable(
                    "arcade sets are checked with the MAME collection tools".into(),
                ));
            }
            if super::library_verification::is_extras_list(
                &resolved.parsed,
                resolved.assigned_platform.as_deref(),
            ) {
                return Err(FirstMatchWait::CatalogueUnusable(
                    "only a list of extras names this system; extras are used together with its game lists, never alone".into(),
                ));
            }
            let (source_id, name, sha256) =
                bindable(&resolved.source_id, catalogues).ok_or_else(unbindable)?;
            return Ok(Choice {
                source_id,
                name,
                sha256,
                pool: Vec::new(),
                kinds: rom_kinds(&resolved, platform),
            });
        }
        Err(CatalogueResolveError::NoCatalogueForPlatform { .. }) => {
            return Err(FirstMatchWait::NoCatalogue);
        }
        Err(CatalogueResolveError::MultipleCandidates { mut candidates, .. }) => {
            // What is left of older revisions is never what makes them too many.
            if candidates.len() > MAX_CATALOGUES_PER_SYSTEM {
                candidates.retain(|candidate| {
                    !catalogues
                        .values()
                        .any(|one| one.older_part && one.reference == candidate.reference)
                });
            }
            candidates
        }
        Err(CatalogueResolveError::PlatformAmbiguity { candidates }) => {
            return Err(FirstMatchWait::CatalogueUnusable(format!(
                "the catalogue names several systems ({}); choose its system first",
                candidates.join(", ")
            )));
        }
        Err(other) => return Err(FirstMatchWait::CatalogueUnusable(other.to_string())),
    };
    if candidates.len() > MAX_CATALOGUES_PER_SYSTEM {
        return Err(FirstMatchWait::CatalogueUnusable(format!(
            "{} catalogues describe this system; at most {MAX_CATALOGUES_PER_SYSTEM} are matched together",
            candidates.len()
        )));
    }
    let mut pool = Vec::new();
    // Lists that are more than extras: a pool of extras alone is never used.
    let mut game_lists = 0_usize;
    for candidate in candidates {
        // The caller stops at the next game; no other catalogue is read.
        if let Err(why) = unless_stopped(stop) {
            return Err(FirstMatchWait::CatalogueUnusable(why));
        }
        let configured = catalogues
            .values()
            .find(|c| c.reference == candidate.reference);
        // Left out by the person's choice: not asked, and not a fault.
        if let (Some(only), Some(one)) = (sources, configured)
            && !only.contains(&one.source_id)
        {
            continue;
        }
        let Some((source_id, name, sha256)) =
            configured.and_then(|c| bindable(&c.source_id, catalogues))
        else {
            return Err(FirstMatchWait::CatalogueUnusable(format!(
                "{} is not a single readable file with a content digest",
                candidate.display_name
            )));
        };
        let resolved = resolve(&source_id).map_err(|why| {
            FirstMatchWait::CatalogueUnusable(format!("{name} cannot be read now: {why}"))
        })?;
        if resolved.ecosystem == super::model::DatEcosystem::MAMEArcade && !arcade_machines {
            return Err(FirstMatchWait::CatalogueUnusable(
                "arcade sets are checked with the MAME collection tools".into(),
            ));
        }
        if let Err(why) = super::library_verification::catalogue_fits_platform(&resolved, platform)
        {
            not_eligible.push((platform.to_string(), name, why));
            continue;
        }
        let older = configured.is_some_and(|one| one.older_part);
        let rank = rank_of(resolved.ecosystem, &name, older);
        let kinds = rom_kinds(&resolved, platform);
        game_lists += usize::from(!super::library_verification::is_extras_list(
            &resolved.parsed,
            resolved.assigned_platform.as_deref(),
        ));
        pool.push(PoolCatalogue {
            source_id,
            display_name: name,
            sha256,
            rank,
            kinds,
            packages_only: false,
        });
    }
    pool.sort_by(|a, b| a.source_id.cmp(&b.source_id));
    if game_lists == 0 && !pool.is_empty() {
        return Err(FirstMatchWait::CatalogueUnusable(
            "only lists of extras name this system; extras are used together with its game lists, never alone".into(),
        ));
    }
    match pool.len() {
        0 => Err(FirstMatchWait::CatalogueUnusable(
            "none of the system's catalogues is a game list this check can use".into(),
        )),
        1 => {
            let only = pool.remove(0);
            Ok(Choice {
                source_id: only.source_id,
                name: only.display_name,
                sha256: only.sha256,
                pool: Vec::new(),
                kinds: only.kinds,
            })
        }
        _ => Ok(Choice {
            source_id: catalogue_set_key(platform),
            name: format!("{} catalogues for {platform}", pool.len()),
            sha256: pool_set(platform, &pool).sha256(),
            kinds: pool.iter().flat_map(|c| c.kinds.iter().cloned()).collect(),
            pool,
        }),
    }
}

fn pool_set(platform: &str, pool: &[PoolCatalogue]) -> crate::database::CatalogueSet {
    crate::database::CatalogueSet::new(
        platform,
        pool.iter()
            .map(|c| (c.source_id.clone(), c.sha256.clone()))
            .collect(),
    )
}

/// The system each of the person's lists is for, by list id.
pub fn systems_of_lists(registry: &super::sources::DatSourceRegistry) -> HashMap<String, String> {
    registry
        .entries()
        .iter()
        .filter_map(|entry| Some((entry.id.clone(), entry.platform.clone()?)))
        .collect()
}

/// Keeps saved results whose list got a new id but kept its content (a newer
/// TOSEC pack names every list again): each moves to the installed list with
/// the very same content digest, with no game read, one transaction and a
/// history row for each. A result whose list changed or is unknown stays as
/// it was and is checked again; it is never promoted here.
///
/// `systems` are the systems the person's lists are for, by list id
/// ([`systems_of_lists`]).
pub fn relink_saved_results(
    database_path: &Path,
    configured: &HashMap<String, ConfiguredCatalogue>,
    systems: &HashMap<String, String>,
) -> Result<crate::database::RelinkReport, String> {
    let installed: Vec<crate::database::InstalledList> = configured
        .values()
        .filter_map(|list| {
            Some(crate::database::InstalledList {
                source_id: list.source_id.clone(),
                sha256: list.sha256.clone()?,
                path: list.path.clone(),
            })
        })
        .collect();
    let mut database = Database::open_or_create(database_path).map_err(|e| e.to_string())?;
    let mut report = database
        .relink_results_to_unchanged_lists(&installed)
        .map_err(|e| e.to_string())?;
    // A list without a system may have lost it by the person's own Undo: what
    // was checked with that choice stays marked.
    let with_system: Vec<_> = installed
        .iter()
        .filter(|list| {
            configured
                .get(&list.source_id)
                .is_some_and(|row| !row.needs_system)
        })
        .cloned()
        .collect();
    match database.clear_marks_of_moved_lists(&with_system, systems) {
        Ok(cleared) => report.relinked += cleared,
        Err(error) => {
            report.incomplete = true;
            log::warn!("results of moved lists were not kept: {error}");
        }
    }
    // A list with new content (a newer release of the same list): a
    // verified result is kept when the entry it matched is in the new list
    // unchanged. Results without a match are not carried: the new list may
    // list the game now.
    // A list that kept its id first. What it no longer has may be in another
    // one: the ids of a No-Intro pack begin anew with each pack, so the same id
    // can be another list now.
    let mut left = Vec::new();
    match keep_results_of_updated_lists(&mut database, configured, &installed) {
        Ok((kept, others)) => {
            report.relinked += kept.relinked;
            report.changed_meanwhile += kept.changed_meanwhile;
            left = others;
        }
        Err(error) => {
            report.incomplete = true;
            log::warn!("results of updated lists were not kept by their entries: {error}");
        }
    }
    match relink_by_matched_entry(&mut database, configured, &installed, left) {
        Ok(by_entry) => {
            report.relinked += by_entry.relinked;
            report.changed_meanwhile += by_entry.changed_meanwhile;
            report.already_there += by_entry.already_there;
            report.no_equal_list = report.no_equal_list.saturating_sub(by_entry.relinked);
        }
        Err(error) => {
            report.incomplete = true;
            log::warn!("results were not carried over by their entries: {error}");
        }
    }
    let now = (installed.iter())
        .map(|list| (list.source_id.as_str(), list.sha256.as_str()))
        .collect();
    match database.end_kept_results_matched_since(&now) {
        Ok(0) => {}
        Ok(ended) => log::info!("results of replaced lists ended, answered since: {ended}"),
        // Nothing depends on it; the next start looks again.
        Err(error) => log::warn!("results already answered were not ended: {error}"),
    }
    Ok(report)
}

/// Whether a list shown as `display` is the one that calls itself `name`.
fn is_list_named(display: &str, name: &str) -> bool {
    let shown = display.split(" \u{b7} release ").next().unwrap_or(display);
    let shown = shown.split(" (older revision").next().unwrap_or(shown);
    shown.trim() == name || (shown.split_once(": ")).is_some_and(|(_, shown)| shown.trim() == name)
}

/// The list in use that a replaced one is now: the one with the very same
/// content, or its newer form. `None`: no list in use is that one.
fn list_now<'a>(
    replaced: &crate::database::ReplacedList,
    configured: &'a HashMap<String, ConfiguredCatalogue>,
) -> Option<&'a str> {
    let in_use = || configured.values().filter(|list| list.sha256.is_some());
    let mut same = in_use().filter(|list| list.sha256.as_ref() == Some(&replaced.sha256));
    if let (Some(one), None) = (same.next(), same.next()) {
        return Some(&one.source_id);
    }
    let named = |list: &ConfiguredCatalogue| {
        (replaced.name.as_deref()).is_some_and(|name| is_list_named(&list.display_name, name))
    };
    let at_its_id = in_use().find(|list| list.source_id == replaced.source_id);
    if let Some(list) = at_its_id
        && named(list)
    {
        return Some(&list.source_id);
    }
    // The dated and the numbered form have the same name.
    let numbered = is_numbered(replaced.revision.as_deref());
    let other_form = |list: &ConfiguredCatalogue| {
        let label = list.display_name.split(" \u{b7} release ").nth(1);
        label.is_some_and(|label| is_numbered(Some(label)) != numbered)
    };
    let newer = in_use()
        .filter(|list| named(list))
        .min_by_key(|list| (other_form(list), list.older_part, &list.source_id));
    // A list of a pack shows its own name, so this id is another list now. One
    // the person named is taken by its id.
    let a_packs = |list: &&ConfiguredCatalogue| list.display_name.starts_with("No-Intro: ");
    newer
        .or_else(|| at_its_id.filter(|list| !a_packs(list)))
        .map(|list| list.source_id.as_str())
}

/// For lists that were just saved: first every result that still holds is
/// carried over ([`relink_saved_results`]). Of the others of the `changed`
/// lists and of those an import let go (`gone`), the verified ones stand by
/// the older revision until their next check, and the rest is marked for it.
/// Of lists that were `taken_back` (Undo) none stands by them. So the library never shows a
/// game as unverified that is only waiting to be carried over, and when this is
/// cut off, doing it again finishes it.
pub fn carry_over_then_mark(
    database_path: &Path,
    configured: &HashMap<String, ConfiguredCatalogue>,
    systems: &HashMap<String, String>,
    changed: &[String],
    gone: &[String],
    taken_back: &BTreeSet<String>,
) -> Result<crate::database::RelinkReport, String> {
    use crate::database::InstalledList;
    let report = relink_saved_results(database_path, configured, systems)?;
    if report.incomplete {
        // Marking now would mark what only waits to be carried over.
        return Err("some saved results could not be carried over yet".into());
    }
    let content = |id: &String| {
        let list = configured.get(id)?;
        Some((list, list.sha256.clone()?))
    };
    let places: Vec<InstalledList> = changed
        .iter()
        .filter_map(|id| {
            let (list, sha256) = content(id)?;
            Some(InstalledList {
                source_id: id.clone(),
                sha256,
                path: list.path.clone(),
            })
        })
        .collect();
    let lists: Vec<(String, Option<String>)> = changed
        .iter()
        .map(|id| (id.clone(), content(id).map(|(_, sha256)| sha256)))
        .collect();
    let mut database = Database::open_or_create(database_path).map_err(|e| e.to_string())?;
    database
        .name_the_place_of_moved_lists(&places)
        .and_then(|_| {
            let content: HashMap<&str, &str> = configured
                .values()
                .filter_map(|list| Some((list.source_id.as_str(), list.sha256.as_deref()?)))
                .collect();
            let ids: Vec<String> = (changed.iter().chain(gone))
                .filter(|id| !taken_back.contains(*id))
                .cloned()
                .collect();
            let moves: Vec<_> = database
                .lists_replaced(&ids, &content)?
                .into_iter()
                .filter_map(|list| {
                    // Of a list new under its id nothing found before stands:
                    // what comes from another id must not be taken for that.
                    let now = list_now(&list, configured)
                        .filter(|id| !taken_back.contains(*id))
                        .map(str::to_string);
                    (now.as_ref() != Some(&list.source_id)).then_some((list, now))
                })
                .collect();
            database.let_results_follow(&moves)
        })
        .and_then(|_| database.mark_results_of_other_content(&lists, taken_back))
        .map_err(|e| e.to_string())?;
    Ok(report)
}

/// `SHA-1` and `sha1` alike.
fn algorithm_key(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase()
}

/// See [`relink_saved_results`]. Reads only the installed lists that are a
/// newer form of a list a result names, each once; no game.
fn relink_by_matched_entry(
    database: &mut Database,
    configured: &HashMap<String, ConfiguredCatalogue>,
    installed: &[crate::database::InstalledList],
    left: Vec<crate::database::GoneResult>,
) -> Result<crate::database::RelinkReport, String> {
    let known: std::collections::HashSet<&str> = installed
        .iter()
        .map(|list| list.source_id.as_str())
        .collect();
    let mut gone = database
        .verified_results_of_gone_lists(&known)
        .map_err(|e| e.to_string())?;
    gone.extend(left);
    if gone.is_empty() {
        return Ok(Default::default());
    }
    let mut by_list: BTreeMap<(String, String), Vec<&crate::database::GoneResult>> =
        BTreeMap::new();
    for result in &gone {
        by_list
            .entry((result.ecosystem.clone(), result.list.clone()))
            .or_default()
            .push(result);
    }
    let mut moves: Vec<crate::database::EntryMove<'_>> = Vec::new();
    for ((ecosystem, name), results) in by_list {
        let lower = name.to_ascii_lowercase();
        // Only lists whose name or file says they are this list are read.
        let mut same: Vec<(&crate::database::InstalledList, Option<String>, Entries)> = Vec::new();
        for list in installed {
            let Some(row) = configured.get(&list.source_id) else {
                continue;
            };
            let file = list
                .path
                .file_name()
                .map(|f| f.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if !row.display_name.to_ascii_lowercase().contains(&lower) && !file.contains(&lower) {
                continue;
            }
            let Ok(parsed) =
                super::parsers::parse_dat_file(&list.path, super::limits::DatLimits::default())
            else {
                continue;
            };
            let parsed = parsed.dat;
            let its_ecosystem = serde_json::to_value(parsed.source.ecosystem)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string));
            if parsed.source.name.as_deref() != Some(name.as_str())
                || its_ecosystem.as_deref() != Some(ecosystem.as_str())
            {
                continue;
            }
            let entries = entries_of(&parsed);
            // What a check would record: the list's own version.
            same.push((list, parsed.source.version.clone(), entries));
        }
        let mut before = ListsBefore::default();
        for result in results {
            if let Some(chosen) = list_for(&same, result, &mut before) {
                moves.push(chosen);
            }
        }
    }
    let report = database
        .relink_results_by_entry(&moves)
        .map_err(|e| e.to_string())?;
    log::info!(
        "saved results kept by their unchanged entries in a newer list: {} of {} ({} already had a result from it)",
        report.relinked,
        gone.len(),
        report.already_there
    );
    Ok(report)
}

/// Whether `one` is the newer form of a list; when that cannot be said, a dated
/// one before a numbered one, and then always the same one.
fn is_newer(
    one: &(&crate::database::InstalledList, Option<String>),
    than: &(&crate::database::InstalledList, Option<String>),
) -> bool {
    use std::cmp::Ordering;
    let (a, b) = (one.1.as_deref(), than.1.as_deref());
    let dated = |text: Option<&str>| text.is_some() && !is_numbered(text);
    match a
        .zip(b)
        .and_then(|(a, b)| super::catalogue_import::compare_revisions(a, b))
    {
        Some(Ordering::Greater) => true,
        Some(Ordering::Less) => false,
        _ if dated(a) != dated(b) => dated(a),
        _ => one.0.source_id < than.0.source_id,
    }
}

/// Whether a version is one of the numbered form of a No-Intro list, in which
/// every name begins with a release number.
fn is_numbered(version: Option<&str>) -> bool {
    version.is_some_and(|version| version.starts_with('#'))
}

/// A revision of a list, with its version and what it says.
type Revision<'a> = (&'a crate::database::InstalledList, Option<String>, Entries);

/// The newest of these revisions, and what it says.
fn newest_of<'a, 'b>(
    having: &[&'b Revision<'a>],
) -> Option<(
    (&'a crate::database::InstalledList, Option<String>),
    &'b Entries,
)> {
    having
        .iter()
        .map(|(list, version, entries)| ((*list, version.clone()), entries))
        .reduce(
            |best, one| {
                if is_newer(&one.0, &best.0) { one } else { best }
            },
        )
}

/// The form of its list a result goes to, with what that calls the dump.
///
/// The dated and the numbered form name every game differently: a result stays
/// with the form it was found in, and where that is not known the one without
/// numbers comes first. Within a form every revision that has the dump gives it
/// the very same entry, and the newest counts (an older one may be kept for what
/// the newer lacks); or the newest has a corrected name for the very same dump.
fn list_for<'a>(
    same: &[Revision<'a>],
    result: &'a crate::database::GoneResult,
    before: &mut ListsBefore,
) -> Option<crate::database::EntryMove<'a>> {
    let key = before.dump_key(result)?;
    let mut forms = vec![false, true];
    if result.revision.is_some() {
        let its = is_numbered(result.revision.as_deref());
        forms.sort_by_key(|form| *form != its);
    }
    let forms: Vec<Vec<_>> = forms
        .into_iter()
        .map(|numbered| {
            same.iter()
                .filter(|(_, version, entries)| {
                    is_numbered(version.as_deref()) == numbered
                        && !entries.named(&key, result).is_empty()
                })
                .collect()
        })
        .filter(|having: &Vec<_>| !having.is_empty())
        .collect();
    for having in &forms {
        if having
            .iter()
            .all(|(.., entries)| still_the_only_entry(entries, &key, result, before))
        {
            let ((list, revision), _) = newest_of(having)?;
            return Some((result, list, revision, None));
        }
    }
    let ((list, revision), entries) = newest_of(forms.first()?)?;
    let named = entries.named(&key, result);
    let [(game, rom)] = named.as_slice() else {
        return None;
    };
    // A game of several files is looked at again as a whole.
    let same_form = result.revision.is_none()
        || is_numbered(result.revision.as_deref()) == is_numbered(revision.as_deref());
    (same_form && !entries.sets.contains_key(game.as_str()))
        .then(|| (result, list, revision, Some((game.clone(), rom.clone()))))
}

/// An algorithm and a checksum.
type Dump = (String, String);
/// A file of a game: name, size, SHA-1, MD5, CRC32.
type SetMember = (
    String,
    Option<u64>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// What a list says, for comparing saved results with it.
struct Entries {
    /// Every (game, file, size) a list gives a dump.
    dumps: HashMap<Dump, BTreeSet<(String, String, Option<u64>)>>,
    /// The files of each game that has more than one.
    sets: HashMap<String, BTreeSet<SetMember>>,
}

impl Entries {
    /// What the list calls the dump a result matched. A CRC32 is no proof
    /// without the size; a full hash needs none, and the size saved with the
    /// result is that of the file, which for a zipped game is the ZIP.
    fn named(&self, key: &Dump, result: &crate::database::GoneResult) -> Vec<(String, String)> {
        let any_size = key.0 != "crc32";
        let named: BTreeSet<_> = (self.dumps.get(key).into_iter().flatten())
            .filter(|(.., size)| any_size || *size == Some(result.entry.size))
            .map(|(game, rom, _)| (game.clone(), rom.clone()))
            .collect();
        named.into_iter().collect()
    }
}

fn entries_of(parsed: &super::model::ParsedDat) -> Entries {
    let lower = |value: &Option<String>| value.as_ref().map(|value| value.to_ascii_lowercase());
    let mut entries = Entries {
        dumps: HashMap::new(),
        sets: HashMap::new(),
    };
    for game in &parsed.games {
        for rom in &game.roms {
            for (algorithm, value) in [
                ("sha1", &rom.sha1),
                ("md5", &rom.md5),
                ("crc32", &rom.crc32),
                ("sha256", &rom.sha256),
            ] {
                if let Some(value) = lower(value) {
                    entries
                        .dumps
                        .entry((algorithm.into(), value))
                        .or_default()
                        .insert((game.name.clone(), rom.name.clone(), rom.size_bytes));
                }
            }
        }
        if game.roms.len() > 1 {
            let set = entries.sets.entry(game.name.clone()).or_default();
            set.extend(game.roms.iter().map(|rom| {
                (
                    rom.name.clone(),
                    rom.size_bytes,
                    lower(&rom.sha1),
                    lower(&rom.md5),
                    lower(&rom.crc32),
                )
            }));
        }
    }
    entries
}

/// The lists as they were when results were found in them, where their files
/// are still there unchanged (a pack used before is kept for Undo). Each is
/// read once, and only when a result needs it.
#[derive(Default)]
struct ListsBefore(HashMap<(PathBuf, String), Option<Entries>>);

impl ListsBefore {
    fn list_of(&mut self, result: &crate::database::GoneResult) -> Option<&Entries> {
        let its = result.its_list.as_ref()?;
        if !self.0.contains_key(its) {
            let limits = super::limits::DatLimits::default();
            let (path, digest) = its;
            let unchanged = super::catalogue_selection::bounded_sha256(path, limits.max_file_size)
                .is_ok_and(|now| now == *digest);
            let read = unchanged
                .then(|| super::parsers::parse_dat_file(path, limits).ok())
                .flatten()
                .map(|parsed| entries_of(&parsed.dat));
            self.0.insert(its.clone(), read);
        }
        self.0.get(its)?.as_ref()
    }

    /// The dump a result matched. One found after its file's header was taken
    /// off was saved without the checksum: the list it was found in has it.
    fn dump_key(&mut self, result: &crate::database::GoneResult) -> Option<Dump> {
        let entry = &result.entry;
        if !entry.value.is_empty() {
            return Some((algorithm_key(&entry.algorithm), entry.value.clone()));
        }
        let algorithm = algorithm_key(entry.algorithm.split(' ').next()?);
        let list = self.list_of(result)?;
        let mut keys = list.dumps.iter().filter(|(key, named)| {
            key.0 == algorithm
                && named
                    .iter()
                    .any(|(game, rom, _)| *game == entry.game && *rom == entry.rom)
        });
        let key = keys.next()?.0.clone();
        keys.next().is_none().then_some(key)
    }
}

/// Whether `entries` still gives the dump exactly the entry the result matched,
/// and no other: a second game with the same dump would make a new check say
/// "several matches", never one. Of a game with several files (a disc with its
/// tracks) all must be as they were: its saved tracks or its earlier list say.
fn still_the_only_entry(
    entries: &Entries,
    key: &Dump,
    result: &crate::database::GoneResult,
    before: &mut ListsBefore,
) -> bool {
    let entry = &result.entry;
    if entries.named(key, result) != [(entry.game.clone(), entry.rom.clone())] {
        return false;
    }
    match entries.sets.get(&entry.game) {
        None => true,
        Some(files) => match &result.tracks {
            // A loose disc was saved with what every track of it is.
            Some(tracks) => {
                let listed = files
                    .iter()
                    .filter(|(name, ..)| !name.to_ascii_lowercase().ends_with(".cue"));
                let mut listed: Vec<_> = listed.map(|(_, _, sha1, ..)| sha1.as_ref()).collect();
                listed.sort();
                listed == tracks.iter().map(Some).collect::<Vec<_>>()
            }
            None => before
                .list_of(result)
                .is_some_and(|then| then.sets.get(&entry.game) == Some(files)),
        },
    }
}

/// A list that kept its id and got new content (a managed list updated in
/// place): a verified result is kept, with no game read, when the very entry
/// it matched is in the new content unchanged. It then names the new digest.
/// Every other result of the list is returned; nothing is promoted.
fn keep_results_of_updated_lists(
    database: &mut Database,
    configured: &HashMap<String, ConfiguredCatalogue>,
    installed: &[crate::database::InstalledList],
) -> Result<
    (
        crate::database::RelinkReport,
        Vec<crate::database::GoneResult>,
    ),
    String,
> {
    let outdated = database
        .verified_results_of_updated_lists(installed, &|id| {
            configured.get(id).and_then(|list| list.revision.clone())
        })
        .map_err(|e| e.to_string())?;
    if outdated.is_empty() {
        return Ok(Default::default());
    }
    let mut by_list: BTreeMap<&str, Vec<&crate::database::GoneResult>> = BTreeMap::new();
    for result in &outdated {
        by_list
            .entry(result.old_id.as_str())
            .or_default()
            .push(result);
    }
    let mut keeps: Vec<(
        &crate::database::GoneResult,
        &crate::database::InstalledList,
        Option<String>,
    )> = Vec::new();
    for (id, results) in by_list {
        let Some(list) = installed.iter().find(|list| list.source_id == id) else {
            continue;
        };
        let Ok(parsed) =
            super::parsers::parse_dat_file(&list.path, super::limits::DatLimits::default())
        else {
            continue;
        };
        let parsed = parsed.dat;
        let its_ecosystem = serde_json::to_value(parsed.source.ecosystem)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string));
        let entries = entries_of(&parsed);
        let mut before = ListsBefore::default();
        let revision = parsed.source.version.clone();
        for result in results {
            // Still the same list: its own name and kind, as the result saw it.
            if parsed.source.name.as_deref() == Some(result.list.as_str())
                && its_ecosystem.as_deref() == Some(result.ecosystem.as_str())
                && before
                    .dump_key(result)
                    .is_some_and(|key| still_the_only_entry(&entries, &key, result, &mut before))
            {
                keeps.push((result, list, revision.clone()));
            }
        }
    }
    let report = database
        .keep_results_in_updated_lists(&keeps)
        .map_err(|e| e.to_string())?;
    log::info!(
        "saved results kept by their unchanged entries in a list updated in place: {} of {}",
        report.relinked,
        outdated.len()
    );
    let kept: std::collections::HashSet<i64> = keeps.iter().map(|(result, ..)| result.id).collect();
    let left = outdated
        .into_iter()
        .filter(|result| !kept.contains(&result.id))
        .collect();
    Ok((report, left))
}

/// The configured catalogue stores, loaded once for a plan and its run.
pub struct ReauditCatalogues {
    local: super::sources::DatSourceRegistry,
    managed: super::managed_sources::ManagedDatSources,
    managed_root: PathBuf,
    naming: super::naming_preference::NamingPreference,
}

impl ReauditCatalogues {
    /// Loads the person's own DAT sources and the managed catalogues from
    /// their usual places. Reads configuration only.
    pub fn load_default() -> Result<Self, String> {
        let path = super::sources::default_dat_sources_config_path().map_err(|e| e.to_string())?;
        let config =
            super::sources::load_dat_sources_config_from(&path).map_err(|e| e.to_string())?;
        let (local, _) = super::sources::DatSourceRegistry::from_config(&config);
        Ok(Self {
            naming: super::naming_preference::NamingPreference::beside(&path),
            local,
            managed: super::managed_sources::load_managed_dat_sources_default()
                .map_err(|e| e.to_string())?,
            managed_root: super::updates::managed_dat_root().map_err(|e| e.to_string())?,
        })
    }

    pub fn inputs(&self) -> super::catalogue_selection::CatalogueInventoryInputs<'_> {
        super::catalogue_selection::CatalogueInventoryInputs {
            local_registry: &self.local,
            managed_sources: &self.managed,
            managed_root: &self.managed_root,
            limits: super::limits::DatLimits::default(),
        }
    }

    /// Every usable catalogue with its current content digest.
    pub fn configured(&self) -> HashMap<String, ConfiguredCatalogue> {
        super::configured_catalogues::named_as_chosen(
            super::configured_catalogues::configured_catalogues(self.inputs()),
            self.naming.clone(),
        )
    }

    /// The catalogue saved rows name by `source_id`, as it is right now.
    pub fn resolve(&self, source_id: &str) -> Result<ResolvedCatalogue, String> {
        super::configured_catalogues::resolve_configured_catalogue(source_id, self.inputs())
    }

    /// [`Self::resolve`] with the list from [`Self::configured`], for a run that
    /// looks up many catalogues. One whose file changed since is looked up afresh.
    pub fn resolve_in(
        &self,
        configured: &HashMap<String, ConfiguredCatalogue>,
        source_id: &str,
    ) -> Result<ResolvedCatalogue, String> {
        super::configured_catalogues::resolve_configured_catalogue_in(
            configured,
            source_id,
            self.inputs(),
        )
    }

    /// The one usable game catalogue for a system, by the rule Check Games
    /// uses: none, exactly one, or several for the person to choose from.
    pub fn for_platform(&self, platform: &str) -> Result<ResolvedCatalogue, CatalogueResolveError> {
        super::catalogue_selection::resolve_catalogue_for_platform(platform, self.inputs())
    }

    /// Catalogues set to a system that [`Self::for_platform`] leaves out
    /// until they are validated: `(system, catalogue name)`.
    pub fn needing_validation(&self) -> Vec<(String, String)> {
        super::catalogue_selection::catalogues_needing_validation(self.inputs())
    }
}

/// The most one set may hold. A set is saved as a whole, and is the unit one
/// changed file can send back for a retry. Sets are usually smaller: see
/// [`Pace`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReauditLimits {
    pub max_games_per_set: usize,
    /// By recorded size. One game larger than this still forms its own set.
    pub max_bytes_per_set: u64,
}

impl Default for ReauditLimits {
    fn default() -> Self {
        Self {
            max_games_per_set: 250,
            max_bytes_per_set: 8 * 1024 * 1024 * 1024,
        }
    }
}

/// A game the run looked at and saved nothing for, with the reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReauditNote {
    pub archive_id: i64,
    pub source_id: String,
    pub path: PathBuf,
    pub reason: String,
}

/// A saved match that the content no longer supports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReauditContradiction {
    pub archive_id: i64,
    pub source_id: String,
    pub path: PathBuf,
    pub saved_verdict: String,
    pub now: VerificationFindingKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReauditStop {
    /// Stopped on request. Sets saved before the stop stay saved.
    Cancelled,
    /// A set could not be saved twice running for a reason that is not one
    /// game's or one catalogue's fault (the library is changing, cannot be
    /// read, or the database is busy). Nothing from that set was saved.
    Interrupted(String),
}

#[derive(Clone, Debug, Default)]
pub struct ReauditReport {
    pub planned: usize,
    pub verified: usize,
    pub no_match: usize,
    pub ambiguous: usize,
    /// Rows written (inserted or replaced) across all saved sets.
    pub saved: usize,
    pub sets_saved: usize,
    pub not_checked: Vec<ReauditNote>,
    pub contradictions: Vec<ReauditContradiction>,
    /// Planned games the run never reached because it stopped.
    pub not_reached: usize,
    /// (catalogue, game) of every set whose results were saved: what a
    /// stopped run need not read again.
    pub finished: Vec<(String, i64)>,
    /// Every game of a set that saved results, also of a set the run was
    /// stopped in: what a list of games has to show again.
    pub saved_games: Vec<i64>,
    pub stopped: Option<ReauditStop>,
    /// The one disc-order refresh after the last saved set.
    pub disc_order: Option<Result<crate::DatDiscOrderOutcome, String>>,
    /// Things that went wrong beside the checks themselves (a reason that
    /// could not be recorded, results a save withheld). Never a result.
    pub warnings: Vec<String>,
}

impl ReauditReport {
    /// Adds what a later run of the same pass did.
    pub(super) fn add(&mut self, later: Self) {
        self.planned += later.planned;
        self.verified += later.verified;
        self.no_match += later.no_match;
        self.ambiguous += later.ambiguous;
        self.saved += later.saved;
        self.sets_saved += later.sets_saved;
        self.not_checked.extend(later.not_checked);
        self.contradictions.extend(later.contradictions);
        self.not_reached += later.not_reached;
        self.finished.extend(later.finished);
        self.saved_games.extend(later.saved_games);
        self.stopped = later.stopped.or(self.stopped.take());
        self.disc_order = later.disc_order.or(self.disc_order.take());
        self.warnings.extend(later.warnings);
    }

    /// The counts after this run of `plan` (the plan that was run).
    pub fn tally(&self, plan: &ReauditPlan) -> ReauditTally {
        let planned = plan.tally();
        // Moved to remote storage since they were planned: skipped, not failed.
        let remote = self
            .not_checked
            .iter()
            .filter(|note| note.reason == super::library_verification::REMOTE_NOT_READ)
            .count();
        ReauditTally {
            eligible: planned.eligible.saturating_sub(remote),
            skipped: planned.skipped + remote,
            skipped_remote: planned.skipped_remote + remote,
            completed: self.verified + self.no_match + self.ambiguous,
            verified: self.verified,
            no_match: self.no_match,
            need_choice: self.ambiguous,
            failed: self.not_checked.len() - remote,
            not_reached: self.not_reached,
            ..planned
        }
    }
}

#[derive(Clone, Debug)]
pub enum ReauditProgress {
    SetStarted {
        source_id: String,
        platform: String,
        games: usize,
        /// Games in sets already finished, saved or not.
        done: usize,
        planned: usize,
    },
    Audit(DatAuditProgress),
    SetSaved {
        verified: usize,
        no_match: usize,
        ambiguous: usize,
        not_checked: usize,
    },
    SetNotSaved {
        reason: String,
        retrying: bool,
    },
    /// A set is being read against catalogue `index` (from 1) of `of` in its
    /// system's catalogue set.
    CatalogueOfSet {
        index: usize,
        of: usize,
        catalogue: String,
    },
}

/// Held for a whole run so two re-checks of one library never interleave.
struct RunLock {
    _file: File,
    background: bool,
    path: PathBuf,
}

/// Per library (by its run-lock path): whether an automatic background run
/// ([`run_reaudit_in_background`]) of this process holds the run lock, and
/// how many runs someone asked for are waiting for it to let go. Keyed by
/// library so a re-check of one library never stops a background run of
/// another, and one background run ending never clears another's flag.
#[derive(Default)]
struct YieldState {
    background_holding: bool,
    foreground_waiting: usize,
}
static YIELD: std::sync::Mutex<Option<HashMap<PathBuf, YieldState>>> = std::sync::Mutex::new(None);
/// The system each running check is reading now, by its run-lock path.
static READING: std::sync::Mutex<BTreeMap<PathBuf, String>> =
    std::sync::Mutex::new(BTreeMap::new());

fn reading_now() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, String>> {
    READING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
/// How long a run someone asked for waits for a background run to stop.
const FOREGROUND_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

fn with_yield<T>(lock_path: &Path, f: impl FnOnce(&mut YieldState) -> T) -> T {
    let mut all = YIELD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let map = all.get_or_insert_with(HashMap::new);
    let state = map.entry(lock_path.to_path_buf()).or_default();
    let out = f(state);
    if !state.background_holding && state.foreground_waiting == 0 {
        map.remove(lock_path);
    }
    out
}

/// Whether a run someone asked for is waiting for this library's background
/// run: that run should finish the small set it is on, save it and try again
/// later.
pub fn background_yield_requested(database_path: &Path) -> bool {
    RunLock::lock_path(database_path)
        .is_ok_and(|path| with_yield(&path, |state| state.foreground_waiting > 0))
}

impl Drop for RunLock {
    fn drop(&mut self) {
        reading_now().remove(&self.path);
        if self.background {
            with_yield(&self.path, |state| state.background_holding = false);
        }
    }
}

impl RunLock {
    fn lock_path(database_path: &Path) -> Result<PathBuf, String> {
        let mut name = database_path
            .file_name()
            .ok_or("The library database path has no file name.")?
            .to_os_string();
        name.push(".recheck.lock");
        Ok(database_path.with_file_name(name))
    }

    /// A background run never waits. A run someone asked for waits (at most
    /// [`FOREGROUND_WAIT`]) only for a background run of this process on the
    /// same library, which stops as soon as it sees
    /// [`background_yield_requested`]; any other holder is refused at once,
    /// as before.
    fn acquire_as(database_path: &Path, background: bool) -> Result<Self, String> {
        let first = Self::acquire(database_path, background);
        if first.is_ok() || background {
            return first;
        }
        let path = Self::lock_path(database_path)?;
        let waiting = with_yield(&path, |state| {
            state.background_holding && {
                state.foreground_waiting += 1;
                true
            }
        });
        if !waiting {
            return first;
        }
        let deadline = std::time::Instant::now() + FOREGROUND_WAIT;
        let result = loop {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let attempt = Self::acquire(database_path, false);
            if attempt.is_ok() || std::time::Instant::now() >= deadline {
                break attempt;
            }
        };
        with_yield(&path, |state| state.foreground_waiting -= 1);
        result
    }

    fn acquire(database_path: &Path, background: bool) -> Result<Self, String> {
        let path = Self::lock_path(database_path)?;
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
            .map_err(|e| format!("Could not open the re-check lock {}: {e}", path.display()))?;
        // SAFETY: `file` is an open descriptor owned by this function.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(match reading_now().get(&path) {
                Some(system) => format!(
                    "Not started: {} is being checked now. Press Check again when it has finished.",
                    crate::platform::display_name_for(system)
                ),
                None => "Not started: another check of this library is running. Press Check again when it has finished.".into(),
            });
        }
        if background {
            with_yield(&path, |state| state.background_holding = true);
        }
        Ok(Self {
            _file: file,
            background,
            path,
        })
    }
}

/// How many of `items` the next set takes: at least one, whatever its size.
fn next_set(items: &[ReauditItem], limits: ReauditLimits) -> usize {
    let max_games = limits.max_games_per_set.max(1);
    let mut bytes = 0u64;
    for (index, item) in items.iter().enumerate() {
        let size = item.size_bytes.unwrap_or(0);
        if index > 0
            && (index >= max_games || bytes.saturating_add(size) > limits.max_bytes_per_set)
        {
            return index;
        }
        bytes = bytes.saturating_add(size);
    }
    items.len()
}

/// How long one set should take. Its results are saved together, so this is
/// also about the most finished work a killed EmuWiz can lose.
const SET_TIME: std::time::Duration = std::time::Duration::from_secs(5);

/// How much the next set takes: small to begin with, more while sets are
/// quick (many small games must not pay for a save each), less when they are
/// slow (large games, a slow drive). Never more than the run's own limits.
struct Pace {
    games: usize,
    bytes: u64,
}

impl Pace {
    fn new() -> Self {
        Self {
            games: 25,
            bytes: 64 * 1024 * 1024,
        }
    }

    fn limits(&self, most: ReauditLimits) -> ReauditLimits {
        ReauditLimits {
            max_games_per_set: self.games.min(most.max_games_per_set),
            max_bytes_per_set: self.bytes.min(most.max_bytes_per_set),
        }
    }

    /// From one set: how long it took, how much of that went to preparing its
    /// catalogues, and how much of that the next set costs again (catalogues
    /// too large to keep). Preparing says nothing about the games, so it
    /// never makes a set smaller; what it costs again is shared by enough
    /// games to stay a small part of the whole. Such a set may take longer
    /// than [`FINISH_SET_WITHIN`], and a stop can then still lose it.
    fn learn(
        &mut self,
        took: std::time::Duration,
        (preparing, again): (std::time::Duration, std::time::Duration),
    ) {
        let games = took.saturating_sub(preparing);
        let aim = SET_TIME.max(again * 4);
        // Straight towards the aim: every set also has costs of its own, so
        // one that stays well below it makes the whole check longer.
        let change = (aim.as_secs_f64() / games.as_secs_f64().max(0.001)).clamp(0.5, 2.0);
        self.games = ((self.games as f64 * change) as usize).clamp(1, 1_000);
        self.bytes =
            ((self.bytes as f64 * change) as u64).clamp(8 * 1024 * 1024, 8 * 1024 * 1024 * 1024);
    }
}

/// How long a stopped or closing run may go on with the set it is reading, so
/// that the games already read in it are saved and not lost. A set normally
/// ends within [`SET_TIME`]; only a file that takes longer is given up.
pub const FINISH_SET_WITHIN: std::time::Duration = std::time::Duration::from_secs(7);

#[cfg(test)]
thread_local! {
    /// Tests of giving a set up half way set this to zero.
    pub(crate) static FINISH_SET_FOR_TEST: std::cell::Cell<std::time::Duration> =
        const { std::cell::Cell::new(FINISH_SET_WITHIN) };
}

#[cfg(test)]
fn finish_set_within() -> std::time::Duration {
    FINISH_SET_FOR_TEST.get()
}

#[cfg(not(test))]
fn finish_set_within() -> std::time::Duration {
    FINISH_SET_WITHIN
}

static CLOSING: AtomicBool = AtomicBool::new(false);
static SETS_OPEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// EmuWiz is closing: every running check finishes and saves the set it is
/// on, and starts no other. Asking is all this does (see [`set_open`]).
pub fn finish_for_closing() {
    CLOSING.store(true, Ordering::SeqCst);
}

/// Whether [`finish_for_closing`] was asked for.
pub fn closing() -> bool {
    CLOSING.load(Ordering::SeqCst)
}

/// Whether a check still has a set open whose results are not saved yet. A
/// closing EmuWiz waits for it, for a bounded time.
pub fn set_open() -> bool {
    SETS_OPEN.load(Ordering::SeqCst) > 0
}

/// A set being read and saved.
struct OpenSet;

impl OpenSet {
    fn begin() -> Self {
        SETS_OPEN.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for OpenSet {
    fn drop(&mut self) {
        SETS_OPEN.fetch_sub(1, Ordering::SeqCst);
    }
}

fn asked_to_stop(cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::Relaxed) || CLOSING.load(Ordering::SeqCst)
}

/// Runs one set with a stop flag of its own: raised [`FINISH_SET_WITHIN`]
/// after the run was asked to stop, unless the set has ended by then.
fn finishing_the_set<T>(
    cancel: &AtomicBool,
    progress: &dyn Fn(ReauditProgress),
    set: impl FnOnce(&AtomicBool, &dyn Fn(ReauditProgress)) -> T,
) -> (T, bool) {
    let give_up = AtomicBool::new(false);
    let ended = AtomicBool::new(false);
    let within = finish_set_within();
    /// Ends the watcher also when the set panics.
    struct Ended<'a>(&'a AtomicBool);
    impl Drop for Ended<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let result = std::thread::scope(|scope| {
        let _ended = Ended(&ended);
        scope.spawn(|| {
            let mut asked: Option<std::time::Instant> = None;
            while !ended.load(Ordering::SeqCst) {
                if asked_to_stop(cancel) {
                    let asked = asked.get_or_insert_with(std::time::Instant::now);
                    if asked.elapsed() >= within {
                        give_up.store(true, Ordering::SeqCst);
                        return;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });
        set(&give_up, &|event| {
            progress(event);
            if within.is_zero() && asked_to_stop(cancel) {
                give_up.store(true, Ordering::SeqCst);
            }
        })
    });
    (result, give_up.load(Ordering::SeqCst))
}

/// The rows on network or archive-mounted storage the plan was confirmed
/// with. A row that is on such storage by the time it is read, but was not
/// when it was planned, is skipped.
fn remote_rows(group: &ReauditGroup) -> BTreeSet<i64> {
    group
        .items
        .iter()
        .filter(|item| item.remote)
        .map(|item| item.archive_id)
        .collect()
}

/// What the sets of one run share, so that a small set costs only its own
/// games: the places of the library (read and sorted once), and each catalogue read,
/// parsed and frozen once. A set is still checked and saved on its own; a
/// catalogue or library that changed meanwhile is refused by the checks every
/// set already makes (its saved rows, the catalogue's digest), and the next
/// attempt then starts afresh.
struct RunReuse {
    /// The person asked for the files to be read: no checksum saved earlier
    /// stands in for a read, neither when matching nor when saving.
    read_again: bool,
    library: std::cell::RefCell<Option<std::rc::Rc<LibraryView>>>,
    catalogues:
        std::cell::RefCell<HashMap<String, std::rc::Rc<(ResolvedCatalogue, FrozenCatalogue)>>>,
    /// Each catalogue's index, prepared once for all sets that use it.
    prepared: super::sources::audit_run::KeepingCatalogues,
}

impl Default for RunReuse {
    fn default() -> Self {
        Self {
            read_again: false,
            library: Default::default(),
            catalogues: Default::default(),
            prepared: super::sources::audit_run::KeepingCatalogues::begin(),
        }
    }
}

impl RunReuse {
    fn library(&self, database_path: &Path) -> Result<std::rc::Rc<LibraryView>, String> {
        if let Some(kept) = self.library.borrow().as_ref() {
            return Ok(kept.clone());
        }
        let db = Database::open_read_only(database_path).map_err(|e| e.to_string())?;
        let view = std::rc::Rc::new(LibraryView::new(
            db.load_archives_without_reports()
                .map_err(|e| e.to_string())?,
        ));
        *self.library.borrow_mut() = Some(view.clone());
        Ok(view)
    }

    fn catalogue(
        &self,
        source_id: &str,
        resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    ) -> Result<std::rc::Rc<(ResolvedCatalogue, FrozenCatalogue)>, String> {
        if let Some(kept) = self.catalogues.borrow().get(source_id) {
            return Ok(kept.clone());
        }
        let resolved = resolve(source_id)?;
        let frozen = FrozenCatalogue::freeze(&resolved)?;
        let kept = std::rc::Rc::new((resolved, frozen));
        self.catalogues
            .borrow_mut()
            .insert(source_id.to_string(), kept.clone());
        Ok(kept)
    }

    /// A failed set or a new group: nothing kept is carried over.
    fn forget_all(&self) {
        self.catalogues.borrow_mut().clear();
        self.prepared.forget();
        *self.library.borrow_mut() = None;
    }

    /// After a failed attempt: nothing kept is trusted for the next one.
    fn forget(&self, source_id: &str) {
        self.catalogues.borrow_mut().remove(source_id);
        self.prepared.forget();
        // A set that failed may have failed because the library changed.
        *self.library.borrow_mut() = None;
    }
}

struct SetOutcome {
    totals: Option<VerificationTotals>,
    /// Rows dropped before the saved attempt, with the reason.
    dropped: Vec<(i64, PathBuf, String)>,
    catalogue_sha256: Option<String>,
    failure: Option<String>,
    /// The failure is about this catalogue or system only (it cannot be
    /// resolved, or does not fit these rows); other groups can still run.
    group_only: bool,
    /// Why a game got no saved result although it was settled (catalogues
    /// disagree, say). Recorded like the other reasons, so a limited run
    /// takes it last next time, but already counted in the totals.
    settled_notes: Vec<(i64, PathBuf, String)>,
    /// The names the catalogues gave each game they disagree on (id, path,
    /// which file, names): saved so the pages can offer them without
    /// another read.
    name_candidates: Vec<(
        i64,
        PathBuf,
        String,
        Vec<super::name_preference::NameCandidate>,
    )>,
}

/// Runs one set to a single transaction. A file that changes while it is
/// being read refuses the whole save; that file is dropped (and reported)
/// and the rest is tried again. Any other refusal is retried once as is.
#[allow(clippy::too_many_arguments)]
fn run_set(
    database_path: &Path,
    group: &ReauditGroup,
    set: &[ReauditItem],
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    progress: &dyn Fn(ReauditProgress),
    earlier: &HashMap<i64, u32>,
    reuse: &RunReuse,
) -> SetOutcome {
    let mut rows: BTreeMap<i64, PathBuf> = set
        .iter()
        .map(|item| (item.archive_id, item.path.clone()))
        .collect();
    let mut outcome = SetOutcome {
        totals: None,
        dropped: Vec::new(),
        catalogue_sha256: None,
        failure: None,
        group_only: false,
        settled_notes: Vec::new(),
        name_candidates: Vec::new(),
    };
    let remote: BTreeSet<i64> = set
        .iter()
        .filter(|item| item.remote)
        .map(|item| item.archive_id)
        .collect();
    let mut plain_retry_used = false;
    loop {
        if rows.is_empty() {
            return outcome;
        }
        if cancel.load(Ordering::Relaxed) {
            outcome.failure = Some("Cancelled. No verification results saved.".into());
            return outcome;
        }
        let mut catalogue_unusable = false;
        let attempt = reuse
            .catalogue(&group.source_id, resolve)
            .inspect_err(|_| catalogue_unusable = true)
            .and_then(|catalogue| {
                let view = reuse.library(database_path)?;
                preview_rows_verification_frozen(
                    &catalogue.0,
                    &catalogue.1,
                    database_path.to_path_buf(),
                    group.platform.clone(),
                    rows.clone(),
                    remote_rows(group),
                    &view,
                )
            });
        let preview = match attempt {
            Ok(preview) => preview,
            Err(reason) => {
                reuse.forget(&group.source_id);
                // A preview that fails while the library itself can still be
                // read is about this catalogue or system. One that fails
                // because the library cannot be read is everyone's problem.
                // A catalogue that cannot be looked up or read is this
                // catalogue's own problem, whichever attempt of the set found
                // it out (a set tried again after the catalogue went away).
                outcome.group_only = (catalogue_unusable || outcome.catalogue_sha256.is_none())
                    && Database::open_read_only(database_path).is_ok();
                outcome.failure = Some(reason);
                return outcome;
            }
        };
        outcome.catalogue_sha256 = Some(preview.sha256.clone());
        let watch = preview.input_watch();
        let _noting = note_long_reads(
            database_path,
            &rows,
            &group.source_id,
            super::dim_contents::answer_digest(&group.platform, &preview.sha256),
            earlier,
        );
        match preview.execute(trusted, cancel, &|p| progress(ReauditProgress::Audit(p))) {
            Ok(totals) => {
                outcome.totals = Some(totals);
                return outcome;
            }
            Err(reason) => {
                reuse.forget(&group.source_id);
                if cancel.load(Ordering::Relaxed) {
                    outcome.failure = Some(reason);
                    return outcome;
                }
                let changed = watch.changed();
                let mut dropped_now = 0;
                rows.retain(|id, path| {
                    let own = changed.iter().any(|c| c == path);
                    // A changed companion (a disc track, say) belongs to the
                    // row in the same folder that names it; without a cheap
                    // way to tell which, every row beside it is dropped.
                    let beside = !own
                        && changed.iter().any(|c| {
                            !set.iter().any(|i| &i.path == c) && c.parent() == path.parent()
                        });
                    if own || beside {
                        dropped_now += 1;
                        outcome.dropped.push((
                            *id,
                            path.clone(),
                            if own {
                                "The file changed while it was being checked"
                            } else {
                                "Another file in this game's folder changed while it was being checked"
                            }
                            .into(),
                        ));
                    }
                    !(own || beside)
                });
                // Never a second remote read the person did not confirm: when
                // a file changed, only the local games are tried again.
                let retrying = dropped_now > 0 || (remote.is_empty() && !plain_retry_used);
                if dropped_now > 0 {
                    rows.retain(|id, path| {
                        let again = !remote.contains(id);
                        if !again {
                            outcome.dropped.push((
                                *id,
                                path.clone(),
                                "Another file checked with it changed, so it was not read again; check it again later".into(),
                            ));
                        }
                        again
                    });
                }
                if dropped_now == 0 {
                    plain_retry_used = true;
                }
                progress(ReauditProgress::SetNotSaved {
                    reason: reason.clone(),
                    retrying,
                });
                if !retrying {
                    outcome.failure = Some(reason);
                    return outcome;
                }
            }
        }
    }
}

/// What one catalogue of a set said about one game.
#[derive(Clone, Debug)]
enum Seen {
    /// A cryptographic match with exactly one entry, with its proof.
    Verified(Box<PersistedLibraryDatIdentity>),
    /// A CRC-only match: probable, never proof, but it names a game.
    Probable(Option<String>),
    /// Several entries fit, or the evidence conflicts.
    Ambiguous,
    /// Like [`Self::Ambiguous`], because only some of its tracks or files
    /// match: another revision of the same disc does that too.
    SomeOfIt,
    /// Some of the game's disks match, and which; not the whole game.
    Partly(String),
    /// Exact matches only, but maybe not the whole game.
    NotWhole,
    /// A definitive "not in this catalogue", with its proof.
    NoMatch(Box<PersistedLibraryDatIdentity>),
    /// The catalogue was usable and the game was read: no match, but no
    /// negative either.
    NoEntry,
    /// The catalogue names no file of this kind, so the game was set aside
    /// before anything was read. Like [`Self::NoEntry`] beside other answers;
    /// when every catalogue of the system says it, that is the answer
    /// ([`NO_LIST_NAMES_FORMAT`]).
    FormatNotListed,
    /// The game could not be (fully) read or checked against it.
    Unsettled(String),
}

impl Seen {
    fn of(identity: PersistedLibraryDatIdentity) -> Self {
        let name = identity.canonical.canonical_dat_name.clone();
        match identity.verification_state {
            DatVerificationState::VerifiedSingleMatch { .. } => Self::Verified(Box::new(identity)),
            DatVerificationState::Probable => Self::Probable(name),
            DatVerificationState::Conflicting { detail }
                if detail.starts_with(super::dim_contents::PARTLY) =>
            {
                Self::Partly(detail)
            }
            DatVerificationState::Conflicting { detail }
                if detail == super::chd_track_audit::FIRST_TRACK_ONLY =>
            {
                Self::SomeOfIt
            }
            DatVerificationState::AmbiguousMultipleCandidates { .. }
            | DatVerificationState::Conflicting { .. } => Self::Ambiguous,
            DatVerificationState::NoMatch => Self::NoMatch(Box::new(identity)),
            DatVerificationState::FilenameOnlyNotVerified => Self::NoEntry,
            DatVerificationState::NoUsableEvidence => Self::Unsettled(NO_USABLE_EVIDENCE.into()),
        }
    }

    fn of_reason(reason: &str) -> Self {
        use super::library_verification::{
            EXACT_NOT_WHOLE, MEMBERS_WITHOUT_RESULT, NO_DEFINITIVE_RESULT, NOT_IN_CATALOGUE_FORMATS,
        };
        if reason == EXACT_NOT_WHOLE {
            Self::NotWhole
        } else if reason == NOT_IN_CATALOGUE_FORMATS {
            Self::FormatNotListed
        } else if [MEMBERS_WITHOUT_RESULT, NO_DEFINITIVE_RESULT].contains(&reason) {
            Self::NoEntry
        } else {
            Self::Unsettled(reason.to_string())
        }
    }
}

const LISTED_MORE_THAN_ONCE: &str = " lists it more than once, or only in part";
/// A new wording on purpose: a disagreement saved before catalogues that name
/// one exact file differently were settled by hash is not a definitive answer
/// now, so those games are read once more. The same again for lists of one
/// provider that differ by a release number.
const CATALOGUES_DISAGREE: &str = "Catalogues of the system name it differently: ";
const ONLY_CRC_MATCH: &str = "Only a CRC match; not verified";
const NO_CATALOGUE_DEFINITIVE: &str =
    "No catalogue of the system could give a definitive result for it";
/// Every catalogue of the system set the game aside unread, because none
/// names a file of its kind (an Amiga hard-disk image, say). Kept apart from
/// the sentence above (owner, 2027-01-01: "Distinguish unsupported formats
/// from genuinely unchecked games."): nothing was compared and no check of
/// these catalogues can say more, so a page shows "no installed catalogue
/// lists this kind of file", not "could not be settled".
pub(crate) const NO_LIST_NAMES_FORMAT: &str =
    "Format not represented by any catalogue of the system";
/// Reworded, too: 7z archives with a packed list of contents gave this answer
/// before EmuWiz could read them, and are read once more.
const NO_USABLE_EVIDENCE: &str = "it gave nothing to compare with";

/// How long a game whose last check failed for a reason that can pass (a
/// read error, storage, the file changing during the read, a catalogue that
/// could not be read) waits before an automatic run tries it again. Each
/// try records a new time, so an automatic run tries it at most once a day.
pub const TEMPORARY_FAILURE_RETRY_AFTER_SECS: i64 = 24 * 60 * 60;

/// An archive that took too long this often, unchanged, waits a week instead:
/// every try costs minutes.
const TIMEOUTS_BEFORE_A_LONG_WAIT: u32 = 3;
const LONG_WAIT_SECS: i64 = 7 * TEMPORARY_FAILURE_RETRY_AFTER_SECS;

/// How often in a row reading the game took too long, by its saved reason.
fn timeouts(reason: &str) -> u32 {
    if !reason.contains(super::library_verification::TOOK_TOO_LONG) {
        return 0;
    }
    reason
        .strip_suffix(" times)")
        .and_then(|counted| counted.rsplit_once(" (tried "))
        .and_then(|(_, times)| times.parse().ok())
        .unwrap_or(1)
}

/// `reason`, saying after how many tries when it is one more timeout.
fn counting_timeouts(reason: String, before: u32) -> String {
    if before == 0 || timeouts(&reason) == 0 {
        return reason;
    }
    format!("{reason} (tried {} times)", before.saturating_add(1))
}

/// How often reading each game took too long, for the files unchanged since.
fn earlier_timeouts(database_path: &Path) -> HashMap<i64, u32> {
    let notes = Database::open_read_only(database_path)
        .and_then(|db| db.dat_recheck_attempts())
        .unwrap_or_default();
    let mut found = HashMap::new();
    for note in notes {
        let times = timeouts(&note.reason);
        if times > 0 && !changed_since(&note.path, &note.attempted_at) {
            let most = found.entry(note.archive_id).or_insert(0);
            *most = times.max(*most);
        }
    }
    found
}

/// While the result is alive, an archive of `rows` that takes long is noted as
/// tried before it is done: closing EmuWiz in the middle is a try as well. Once
/// the read is over, or was stopped for a pause, a game or another check, the
/// earlier note is back; only one that took too long stays noted.
fn note_long_reads(
    database_path: &Path,
    rows: &BTreeMap<i64, PathBuf>,
    source_id: &str,
    digest: String,
    earlier: &HashMap<i64, u32>,
) -> super::sources::archive_reads::NotingLongReads {
    let notes: HashMap<PathBuf, (i64, String)> = rows
        .iter()
        .map(|(id, path)| {
            let took = super::library_verification::TOOK_TOO_LONG.to_string();
            let before = earlier.get(id).copied().unwrap_or(0);
            (path.clone(), (*id, counting_timeouts(took, before)))
        })
        .collect();
    let (database_path, source_id) = (database_path.to_path_buf(), source_id.to_string());
    // What each note replaced, by game.
    type Replaced = HashMap<i64, Option<crate::database::DatRecheckAttempt>>;
    let replaced = std::sync::Arc::new(std::sync::Mutex::new(Replaced::new()));
    let notes = std::sync::Arc::new(notes);
    let back = (
        database_path.clone(),
        source_id.clone(),
        notes.clone(),
        replaced.clone(),
    );
    super::sources::archive_reads::NotingLongReads::begin(
        move |path| {
            let Some((id, reason)) = notes.get(path) else {
                return;
            };
            let note = [(*id, path.to_path_buf(), reason.clone())];
            // Without the note the archive is only tried again sooner.
            let _ = Database::open_existing(&database_path).and_then(|mut db| {
                let mut before = db.dat_recheck_attempts()?;
                before.retain(|note| note.archive_id == *id && note.dat_source_id == source_id);
                if let Ok(mut replaced) = replaced.lock() {
                    replaced.insert(*id, before.pop());
                }
                db.record_dat_recheck_attempts(&source_id, Some(&digest), &note)
            });
        },
        move |path| {
            let (database_path, source_id, notes, replaced) = &back;
            let Some((id, reason)) = notes.get(path) else {
                return;
            };
            let earlier = replaced.lock().ok().and_then(|mut all| all.remove(id));
            if let Some(earlier) = earlier {
                let _ = Database::open_existing(database_path).and_then(|mut db| {
                    db.take_back_dat_recheck_attempt(*id, source_id, reason, earlier.as_ref())
                });
            }
        },
    )
}

#[cfg(test)]
std::thread_local! {
    /// How much later than now a test plans.
    pub(crate) static PLANNED_LATER_BY: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

/// The time a plan is made at, which decides what is due again.
fn planning_now() -> i64 {
    let now = crate::retroachievements::now_unix_seconds();
    #[cfg(test)]
    let now = now + PLANNED_LATER_BY.with(std::cell::Cell::get);
    now
}

/// What an earlier check that saved nothing means for reading a game again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PriorAttempt {
    /// The answer was definitive (catalogues disagree, one lists it twice,
    /// only a CRC match, formats or evidence the catalogue cannot settle):
    /// the same file against the same catalogue bytes gives it again.
    Settled,
    /// The failure can pass, and it was less than a day ago (a week when the
    /// file keeps taking too long).
    RetryLater,
    /// The failure can pass, and an automatic run may try it again now.
    RetryDue,
}

/// Whether a saved reason is a definitive answer for unchanged inputs.
/// Anything not named here counts as a failure that can pass, so a new
/// reason is retried (at most daily), never given up on.
pub(super) fn reason_is_definitive(reason: &str) -> bool {
    use super::library_verification::{
        EXACT_NOT_WHOLE, GAME_IS_A_FOLDER, MEMBERS_WITHOUT_RESULT, NO_DEFINITIVE_RESULT,
        NOT_IN_CATALOGUE_FORMATS,
    };
    [
        EXACT_NOT_WHOLE,
        GAME_IS_A_FOLDER,
        NOT_IN_CATALOGUE_FORMATS,
        MEMBERS_WITHOUT_RESULT,
        NO_DEFINITIVE_RESULT,
        ONLY_CRC_MATCH,
        NO_CATALOGUE_DEFINITIVE,
        NO_LIST_NAMES_FORMAT,
    ]
    .contains(&reason)
        || super::library_verification::is_too_large_now(reason)
        || reason.starts_with(CATALOGUES_DISAGREE)
        || reason.starts_with(super::dim_contents::PARTLY)
        || reason.ends_with(LISTED_MORE_THAN_ONCE)
        || reason.ends_with(super::rvz_disc::NOT_READ)
        || reason.ends_with(super::rvz_disc::NOT_SUPPORTED)
        || (reason.starts_with("Not settled by ")
            && reason.ends_with(&format!(": {NO_USABLE_EVIDENCE}")))
}

/// Whether the folder of `path` is there with something in it. Not so when its
/// drive was disconnected, also where the empty mount folder stays behind.
pub(super) fn its_folder_is_there(path: &Path) -> bool {
    path.parent()
        .and_then(|folder| std::fs::read_dir(folder).ok())
        .is_some_and(|mut entries| entries.next().is_some())
}

/// Why nothing at all can be saved now, if so: the library cannot be written,
/// or its drive is full. This is what ends a run; whatever concerns only the
/// games of one block does not.
fn library_takes_nothing(database_path: &Path) -> Option<String> {
    const ROOM: u64 = 32 * 1024 * 1024;
    if crate::conversion_queue::available_space(database_path).is_some_and(|free| free < ROOM) {
        return Some("the drive your library is on is full".into());
    }
    let written = rusqlite::Connection::open_with_flags(
        database_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .and_then(|db| {
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch("BEGIN IMMEDIATE; ROLLBACK")
    });
    written
        .err()
        .map(|why| format!("your library cannot be written now ({why})"))
}

/// Whether a block failed for something that has passed by the next try (the
/// library or the lists were being changed): its games stay planned, and no
/// note keeps them waiting.
fn passes_by_itself(reason: &str) -> bool {
    ["database is locked", "changed", "Preview again"]
        .iter()
        .any(|sign| reason.contains(sign))
}

/// The checksums of loose files read for the set being checked.
const LOOSE_HASHES: &str = "loose-hashes.json";

/// This many games failing one after another are not about the games. The run
/// ends and says why; the next one begins with the games after them.
const FAILED_IN_A_ROW: usize = 200;

/// Whether the file at `path` changed (written, replaced, moved in) after
/// `attempted_at` (`YYYY-MM-DDTHH:MM:SSZ`, which sorts as time). Metadata
/// only; a file that cannot be looked at counts as changed.
fn changed_since(path: &Path, attempted_at: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    match std::fs::metadata(path) {
        Ok(meta) => {
            crate::format_unix_timestamp_utc(meta.mtime().max(meta.ctime())).as_str() > attempted_at
        }
        Err(_) => true,
    }
}

/// Notes written before this moment about a CHD were made when a CHD could only
/// be matched with a Redump catalogue, or by its header. A catalogue of files
/// (a TOSEC, No-Intro or libretro list) now settles it too, so a note that
/// called it undecidable then says nothing about now: the game is read again
/// once. The disc is not decoded again when its evidence is already kept.
const CHD_FILE_RULES_FROM: &str = "2026-12-27T00:00:00Z";

/// Whether `note_time` is before [`CHD_FILE_RULES_FROM`] for a `.chd` at `path`.
pub(crate) fn note_predates_chd_file_rules(path: &Path, note_time: &str) -> bool {
    super::disk_audit::is_chd_path(path) && note_time < CHD_FILE_RULES_FROM
}

/// Ends every X68000 "catalogues disagree" note written since a DIM image
/// matched exactly by two lists is named by the primary one.
const DIM_IMAGES_COMPARED: &str = " (disk images compared)";

/// An X68000 "catalogues disagree" note written before that rule (it lacks
/// [`DIM_IMAGES_COMPARED`]): asked again, as a failure that can pass is
/// (after the usual wait), then settled by the marked note it leaves. Only
/// those notes: no other X68000 answer and no other system is touched.
pub(super) fn disagreement_before_dim_naming(note: &crate::database::DatRecheckAttempt) -> bool {
    note.dat_source_id == catalogue_set_key(super::dim_contents::PLATFORM)
        && note.reason.starts_with(CATALOGUES_DISAGREE)
        && !note.reason.ends_with(DIM_IMAGES_COMPARED)
}

/// In every "catalogues disagree" note written since the names themselves
/// are saved for the person to choose from (schema 34).
const NAMES_NOTED: &str = " (names noted)";

/// A "catalogues disagree" note written before that: the names it found
/// were not kept, so a page could only say that the choice is the person's
/// without offering one. Asked again like [`disagreement_before_dim_naming`]
/// (the screen takes the checksums saved by the earlier read where the
/// storage allows, so an unchanged file is not read), then settled by the
/// marked note that leaves.
pub(super) fn disagreement_before_names_were_noted(
    note: &crate::database::DatRecheckAttempt,
) -> bool {
    note.reason.starts_with(CATALOGUES_DISAGREE) && !note.reason.contains(NAMES_NOTED)
}

/// Disagreements saved in the wording used before exact hashes settled names
/// (2026-12-18). They are asked again, and meanwhile they are "checked
/// before", never "not checked yet".
const EARLIER_DISAGREEMENT_WORDINGS: [&str; 2] = [
    "The catalogues disagree: ",
    "The catalogues name it differently: ",
];

/// See [`super::rule_changes`].
pub(super) fn disagreement_in_earlier_words(note: &crate::database::DatRecheckAttempt) -> bool {
    EARLIER_DISAGREEMENT_WORDINGS
        .iter()
        .any(|wording| note.reason.starts_with(wording))
}

/// Whether `reason` is the doubt of a list of unofficial releases: it has the
/// game more than once, or names it differently. Before 2027-01-02 that kept
/// an official match from counting (see [`without_lesser_doubts`]).
pub(super) fn an_unofficial_list_was_in_doubt(reason: &str) -> bool {
    a_list_was_in_doubt(reason, super::release_names::lists_unofficial_releases)
}

/// The same for a list of a part of the system.
pub(super) fn a_part_list_was_in_doubt(reason: &str) -> bool {
    a_list_was_in_doubt(reason, super::catalogue_recognition::lists_part_of_a_system)
}

fn a_list_was_in_doubt(reason: &str, such: fn(&str) -> bool) -> bool {
    reason.strip_suffix(LISTED_MORE_THAN_ONCE).is_some_and(such)
        || reason
            .strip_prefix(CATALOGUES_DISAGREE)
            .is_some_and(|said| {
                // "List says Game; List says Game": the list's name decides.
                // An official list has games with "(Aftermarket)" in theirs.
                said.split("; ")
                    .filter_map(|one| one.split_once(" says "))
                    .any(|(list, _)| such(list))
            })
}

/// Whether `note` gave a definitive answer for the file at `path` as it is
/// now, but against other catalogue bytes than `catalogue_sha256`: the game
/// was checked, and only the catalogues changed since.
fn checked_before_other_catalogues(
    note: &crate::database::DatRecheckAttempt,
    catalogue_sha256: &str,
    path: &Path,
) -> bool {
    let outdated_answer = note
        .catalogue_sha256
        .as_deref()
        .is_some_and(|then| then != catalogue_sha256)
        && reason_is_definitive(&note.reason);
    (outdated_answer || answered_under_an_earlier_rule(note))
        && !note_predates_chd_file_rules(path, &note.attempted_at)
        && !changed_since(path, &note.attempted_at)
}

/// What `note` (an earlier check of the game at `path` that saved nothing)
/// means now, or `None` when it no longer applies: other catalogue bytes, or
/// the file changed since. `catalogue_sha256` is the digest the game would
/// be read against now, when known; without it nothing counts as settled.
pub fn prior_attempt(
    note: &crate::database::DatRecheckAttempt,
    catalogue_sha256: Option<&str>,
    path: &Path,
    now_unix: i64,
) -> Option<PriorAttempt> {
    let then = note.catalogue_sha256.as_deref()?;
    if catalogue_sha256.is_some_and(|now| now != then) || changed_since(path, &note.attempted_at) {
        return None;
    }
    if note_predates_chd_file_rules(path, &note.attempted_at) {
        return None;
    }
    if catalogue_sha256 == Some(then)
        && reason_is_definitive(&note.reason)
        && !answered_under_an_earlier_rule(note)
    {
        return Some(PriorAttempt::Settled);
    }
    let wait = if timeouts(&note.reason) >= TIMEOUTS_BEFORE_A_LONG_WAIT {
        LONG_WAIT_SECS
    } else {
        TEMPORARY_FAILURE_RETRY_AFTER_SECS
    };
    let due = crate::format_unix_timestamp_utc(now_unix - wait);
    Some(if note.attempted_at.as_str() > due.as_str() {
        PriorAttempt::RetryLater
    } else {
        PriorAttempt::RetryDue
    })
}

/// The games whose saved result no longer applies and that no automatic run
/// reads again yet: for each such result [`prior_attempt`] says to wait.
pub(super) fn next_try_waits(
    attempts: &[crate::database::DatRecheckAttempt],
    rows_by_game: &HashMap<i64, Vec<crate::database::SavedDatEvidenceRow>>,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
) -> std::collections::HashSet<i64> {
    let now_unix = planning_now();
    let waiting = attempts.iter().filter_map(|note| {
        let row = rows_by_game
            .get(&note.archive_id)?
            .iter()
            .find(|row| row.dat_source_id == note.dat_source_id)?;
        let sha = catalogues
            .get(&note.dat_source_id)
            .and_then(|catalogue| catalogue.sha256.as_deref())
            .map(|sha| match row.platform.as_deref() {
                Some(platform) => super::dim_contents::answer_digest(platform, sha),
                None => sha.to_string(),
            });
        (prior_attempt(note, sha.as_deref(), &note.path, now_unix)
            == Some(PriorAttempt::RetryLater))
        .then_some((note.archive_id, note.dat_source_id.as_str()))
    });
    let waiting: std::collections::HashSet<(i64, &str)> = waiting.collect();
    waiting
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| {
            rows_by_game[id]
                .iter()
                .filter(|row| row.status != SavedDatEvidenceStatus::Current)
                .all(|row| waiting.contains(&(*id, row.dat_source_id.as_str())))
        })
        .collect()
}

/// The last check of a game that saved no result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedWithoutResult {
    pub source_id: String,
    /// `YYYY-MM-DD`.
    pub date: String,
    /// Whether that was an answer; otherwise the check could not finish.
    pub settled: bool,
    /// The saved words, for the technical details.
    pub reason: String,
}

/// The last check of the game at `path` that saved no result, while the file
/// is still the one it read. Its catalogue may have been replaced since: what
/// was found then stays true, and carries its date.
pub fn checked_without_result(
    database: &Database,
    archive_id: i64,
    path: &Path,
) -> crate::Result<Option<CheckedWithoutResult>> {
    Ok(database
        .dat_recheck_attempts()?
        .into_iter()
        .filter(|note| note.archive_id == archive_id && note.path == path)
        .max_by(|a, b| a.attempted_at.cmp(&b.attempted_at))
        .filter(|note| !changed_since(path, &note.attempted_at))
        .map(|note| CheckedWithoutResult {
            date: note.attempted_at.chars().take(10).collect(),
            settled: reason_is_definitive(&note.reason),
            source_id: note.dat_source_id,
            reason: note.reason,
        }))
}

/// What a system's checks use right now, as (the key its notes of checks
/// without a result are kept under, the digest of that choice): the key of the
/// catalogue set, or the one catalogue's own, as [`ReauditPlan`] chooses. `None`
/// when no catalogue can be chosen or it cannot be told. `path` is a game's:
/// packages have more lists than discs.
///
/// `configured` is the list from [`ReauditCatalogues::configured`]: making it
/// validates and digests every installed catalogue, which a run over many
/// games or systems must do once, never once per system in the middle of its
/// games. `None` also when `stop` was set before the last catalogue was read.
pub fn current_choice_in(
    catalogues: &ReauditCatalogues,
    configured: &HashMap<String, ConfiguredCatalogue>,
    platform: &str,
    path: &Path,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Option<(String, String)> {
    let platform = crate::canonical_platform_for_alias(platform)?;
    let resolve = |id: &str| catalogues.resolve_in(configured, id);
    let mut chosen = catalogues_for(
        platform,
        configured,
        &|p| catalogues.for_platform(p),
        &resolve,
        &mut Vec::new(),
        stop,
        None,
    );
    if asks_package_lists(platform, path) {
        chosen = with_package_lists(platform, chosen, configured, &resolve, stop, None);
    }
    let chosen = chosen.ok()?;
    Some((chosen.source_id, chosen.sha256))
}

/// The last check without a result of every game, read once. A page of
/// thousands of games asks this for each of them, which must not be one query
/// (and one pass over every note) per game.
pub struct CheckedWithoutResultIndex {
    latest: std::collections::HashMap<i64, crate::database::DatRecheckAttempt>,
}

impl CheckedWithoutResultIndex {
    pub fn load(database: &Database) -> crate::Result<Self> {
        let mut latest: std::collections::HashMap<i64, crate::database::DatRecheckAttempt> =
            std::collections::HashMap::new();
        for note in database.dat_recheck_attempts()? {
            match latest.get(&note.archive_id) {
                Some(kept) if kept.attempted_at >= note.attempted_at => {}
                _ => {
                    latest.insert(note.archive_id, note);
                }
            }
        }
        Ok(Self { latest })
    }

    /// The files these notes are about.
    pub fn paths(&self) -> std::collections::HashSet<&Path> {
        (self.latest.values())
            .map(|note| note.path.as_path())
            .collect()
    }

    /// [`Self::get`], but a note made against catalogues other than the ones
    /// the game's system has now says nothing about now: a list added since
    /// was never asked. `current(platform)` is the system's present choice as
    /// (the key its notes are kept under, the digest of the set it was made
    /// against), or `None` when that cannot be told, which leaves the note as
    /// it was. A single catalogue replaced by a newer revision of itself keeps
    /// what it found, with its date, as before.
    pub fn get_now(
        &self,
        archive_id: i64,
        path: &Path,
        platform: &str,
        current: &mut dyn FnMut(&str) -> Option<(String, String)>,
    ) -> Option<CheckedWithoutResult> {
        let found = self.get(archive_id, path)?;
        if !found.settled {
            return Some(found);
        }
        let note = self.latest.get(&archive_id)?;
        let Some((key, digest)) = current(platform) else {
            return Some(found);
        };
        let same_catalogues = key == note.dat_source_id
            && (!key.starts_with("catalogue-set:")
                || note.catalogue_sha256.as_deref() == Some(digest.as_str()));
        same_catalogues.then_some(found)
    }

    /// Same answer as [`checked_without_result`] for this game.
    pub fn get(&self, archive_id: i64, path: &Path) -> Option<CheckedWithoutResult> {
        let note = self.latest.get(&archive_id)?;
        (note.path == path && !changed_since(path, &note.attempted_at)).then(|| {
            CheckedWithoutResult {
                date: note.attempted_at.chars().take(10).collect(),
                settled: reason_is_definitive(&note.reason),
                source_id: note.dat_source_id.clone(),
                reason: note.reason.clone(),
            }
        })
    }
}

/// How one game of a set is settled from what every catalogue of its
/// system's set said (`seen`, in set order, one per catalogue).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Settled {
    /// One game identity; these catalogues (indexes) verified it.
    Match(Vec<usize>),
    /// Catalogues disagree, or one lists several entries. Never resolved.
    Ambiguous(String),
    /// Every catalogue was read and none lists the game.
    NotListed(Box<PersistedLibraryDatIdentity>),
    /// No definitive answer; nothing is saved.
    Unsettled(String),
}

/// The lower-case extensions of the entries a catalogue lists.
fn rom_kinds(resolved: &ResolvedCatalogue, platform: &str) -> BTreeSet<String> {
    let kinds = resolved
        .parsed
        .games
        .iter()
        .flat_map(|game| game.all_roms())
        .filter_map(|rom| {
            Path::new(&rom.name)
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
        })
        .collect();
    if super::dim_contents::is_x68000(Some(platform)) {
        super::dim_contents::with_raw_disks(kinds)
    } else {
        kinds
    }
}

/// File kinds that hold a whole installed game or a set of disks and that no
/// floppy or cartridge list covers: when a system's lists name none of them,
/// reading such a file can only end undecided. Other kinds are never refused
/// here: a list may name a ROM `.gb` where the file is `.gbc`, and matching
/// is by content.
pub(crate) const KINDS_NEEDING_THEIR_OWN_LIST: &[&str] = &[
    "hdf", "lha", "lzh", "dim", "xdf", "d88", "d77", "hdm", "2hd",
];

/// Whether `path` is named as a ZIP (the only kind a plan opens to learn).
fn is_zip(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
}

/// Whether `path` is of a kind no catalogue of its system lists (see
/// [`KINDS_NEEDING_THEIR_OWN_LIST`]); `kinds` are the extensions the lists
/// hold. An empty set (a list read no entries) refuses nothing.
///
/// A zip that cannot be opened or listed is never refused here. `notes` is what
/// is known of the library's zips, with what looking at `path` just now gave;
/// without it the zip is opened.
pub(crate) fn no_catalogue_lists_kind(
    path: &Path,
    kinds: &BTreeSet<String>,
    notes: Option<(&super::zip_kinds::ZipKinds, &std::fs::Metadata, Option<u64>)>,
) -> bool {
    if kinds.is_empty() {
        return false;
    }
    let Some(ext) = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
    else {
        return false;
    };
    if ext == "zip" {
        return match notes {
            Some((notes, seen, backing)) => notes.unlisted_backed(path, seen, kinds, backing),
            None => super::zip_kinds::zip_unlisted(path, kinds),
        };
    }
    KINDS_NEEDING_THEIR_OWN_LIST.contains(&ext.as_str()) && !kinds.contains(&ext)
}

/// When every catalogue that named the file matched it by SHA-1 or SHA-256 on
/// the same read, the file is one exact dump whatever each list calls it: the
/// names differ by naming convention, not identity. Then the catalogue of the
/// best rank names it. Two equally ranked catalogues that name it differently
/// stay a disagreement, unless a release number in front is all that differs
/// (`0123 - Game (Europe)` beside `Game (Europe)`): then the plain name.
///
/// A list that sums a cartridge without its header (No-Intro) and one that
/// sums it with the header (TOSEC) matched the same file too. But the header is
/// then no part of what the first list vouches for, so names that differ in
/// region, revision or a dump flag such as `[b]` stay a disagreement. TOSEC's
/// `[a]` does not: it only says that TOSEC lists another file of that release
/// too, and the first list proves which contents these are. A name with that
/// mark is then never the one chosen.
fn best_named_by_exact_hash(seen: &[Seen], ranks: &[u8]) -> Option<usize> {
    let mut best: Vec<(usize, &str)> = Vec::new();
    let mut best_rank = u8::MAX;
    let mut all: Vec<&str> = Vec::new();
    let mut without_header = false;
    let proven_without_header = seen.iter().any(|answer| {
        matches!(answer, Seen::Verified(identity) if matches!(
            &identity.verification_state,
            DatVerificationState::VerifiedSingleMatch { algorithm }
                if super::header_match::FULL_HASHES_AFTER_HEADER_REMOVAL
                    .contains(&algorithm.as_str())
        ))
    });
    for (index, answer) in seen.iter().enumerate() {
        match answer {
            Seen::Verified(identity) => {
                let DatVerificationState::VerifiedSingleMatch { algorithm } =
                    &identity.verification_state
                else {
                    return None;
                };
                let name = identity.canonical.canonical_dat_name.as_deref()?;
                let headerless = super::header_match::FULL_HASHES_AFTER_HEADER_REMOVAL
                    .contains(&algorithm.as_str());
                if !headerless && !exact_by_full_hash(algorithm) {
                    return None;
                }
                without_header |= headerless;
                all.push(name);
                if proven_without_header && without_alternate_mark(name) != name {
                    continue;
                }
                let rank = *ranks.get(index)?;
                if rank < best_rank {
                    best.clear();
                    best_rank = rank;
                }
                if rank == best_rank {
                    best.push((index, name));
                }
            }
            Seen::Probable(_) => return None,
            _ => {}
        }
    }
    let all: Vec<String> = all.into_iter().map(without_alternate_mark).collect();
    if without_header
        // Each with each: a name that states no region agrees with two that
        // state different ones.
        && all.iter().enumerate().any(|(index, a)| {
            all[index + 1..]
                .iter()
                .any(|b| !super::name_preference::same_release(a, b))
        })
    {
        return None;
    }
    let names: Vec<&str> = best.iter().map(|(_, name)| *name).collect();
    let plain = super::release_names::plain_name(&names)?;
    best.get(plain).map(|(index, _)| *index)
}

/// The name without TOSEC's mark for an alternate file, `[a]` or `[a2]`.
fn without_alternate_mark(name: &str) -> String {
    let mut rest = name;
    let mut kept = String::with_capacity(name.len());
    while let Some(start) = rest.find("[a") {
        let after = &rest[start + 2..];
        let number = after.bytes().take_while(u8::is_ascii_digit).count();
        if after[number..].starts_with(']') {
            kept.push_str(&rest[..start]);
            rest = &after[number + 1..];
        } else {
            kept.push_str(&rest[..start + 2]);
            rest = after;
        }
    }
    kept.push_str(rest);
    kept
}

/// A match by the full SHA-1 or SHA-256 of the contents. An X68000 disk read
/// raw and matched as the DIM image the catalogue lists (the SHA-1 of the
/// whole image with its DIM header, [`super::dim_contents::ALGORITHM`]) is
/// such a match too: it already verifies a game against one list, so lists
/// that name it differently by convention do not make it a disagreement.
fn exact_by_full_hash(algorithm: &str) -> bool {
    ["SHA-1", "SHA-256", super::dim_contents::ALGORITHM].contains(&algorithm)
}

/// `best` and every verified answer that is the same name with a release
/// number in front, or without it: those lists' own results are saved too, so
/// the number stays on record.
fn with_its_release_number(seen: &[Seen], best: usize) -> Vec<usize> {
    let name = |index: usize| match &seen[index] {
        Seen::Verified(identity) => identity.canonical.canonical_dat_name.as_deref(),
        _ => None,
    };
    (0..seen.len())
        .filter(|index| {
            *index == best
                || matches!((name(*index), name(best)), (Some(a), Some(b))
                    if a == b || super::release_names::only_a_number_apart(a, b))
        })
        .collect()
}

/// What every other catalogue that verified the file calls it, for the saved
/// result of `index`. The settled answer already proved that all of them read
/// the same contents by an exact hash.
/// A MAME software list names by short codes and is left out.
fn listed_elsewhere(
    seen: &[Seen],
    names: &[String],
    ranks: &[u8],
    index: usize,
) -> Vec<CatalogueListing> {
    let own = match &seen[index] {
        Seen::Verified(identity) => identity.canonical.canonical_dat_name.as_deref(),
        _ => None,
    };
    let mut listed = Vec::new();
    for (other, answer) in seen.iter().enumerate() {
        let Seen::Verified(identity) = answer else {
            continue;
        };
        let Some(name) = identity.canonical.canonical_dat_name.as_deref() else {
            continue;
        };
        let entry = CatalogueListing {
            catalogue: names[other].clone(),
            provider: identity.source.ecosystem,
            name: name.to_string(),
            file: identity.canonical.canonical_rom_name.clone(),
        };
        if other != index
            && ranks.get(other) != Some(&u8::MAX)
            && Some(name) != own
            && matches!(&identity.verification_state,
                DatVerificationState::VerifiedSingleMatch { algorithm } if exact_by_full_hash(algorithm))
            && !listed.contains(&entry)
        {
            listed.push(entry);
        }
    }
    listed
}

/// What the lists said, with another PlayStation's list of packages set aside
/// where a list of the system itself names the game.
fn own_lists_first(seen: &[Seen], pool: &[PoolCatalogue]) -> Vec<Seen> {
    let borrowed = |index: usize| pool.get(index).is_some_and(|one| one.packages_only);
    let named = seen.iter().enumerate().any(|(index, answer)| {
        !borrowed(index)
            && !matches!(
                answer,
                Seen::NoMatch(_) | Seen::NoEntry | Seen::Unsettled(_)
            )
    });
    seen.iter()
        .enumerate()
        .map(|(index, answer)| match answer {
            _ if named && borrowed(index) => Seen::NoEntry,
            answer => answer.clone(),
        })
        .collect()
}

/// A MAME software list only supports. When a catalogue that is no software
/// list verified the file (a CRC-only "probable" answer does not count: it
/// neither names nor contradicts, so a list that verified by SHA-1 decides), the list's own answer - its
/// short code, "several entries", "maybe not the whole game" - neither names
/// the file nor blocks the match; the list stays only in the same-read check
/// and among the saved rows. Alone, a list decides as it always did. One
/// helper for the one place the answers are judged.
fn settle(seen: &[Seen], names: &[String], ranks: &[u8]) -> Settled {
    let newest = newest_revisions_first(seen, ranks);
    let asked = newest.as_deref().unwrap_or(seen);
    let better = without_lesser_doubts(asked, ranks);
    if newest.is_none() && better.is_none() {
        return settle_better_first(seen, names, ranks);
    }
    // Set aside or not, every match must be about the same read.
    let mut proofs = seen.iter().filter_map(|answer| match answer {
        Seen::Verified(identity) => Some(identity),
        _ => None,
    });
    if let Some(first) = proofs.next()
        && proofs.any(|other| !same_read(other, first))
    {
        return Settled::Unsettled("The file changed while it was being checked".into());
    }
    settle_better_first(better.as_deref().unwrap_or(asked), names, ranks)
}

/// Whether a list matched the file by a full checksum.
fn proves(answer: &Seen) -> bool {
    matches!(answer, Seen::Verified(identity) if matches!(
        &identity.verification_state,
        DatVerificationState::VerifiedSingleMatch { algorithm }
            if exact_by_full_hash(algorithm)
                || super::header_match::FULL_HASHES_AFTER_HEADER_REMOVAL
                    .contains(&algorithm.as_str())
    ))
}

/// What is left of an older revision speaks only where no list in its newest
/// form proves the file: a disc whose second track was corrected shares its
/// first with the old one, and is not doubtful for that. Its own match gives
/// way to a list of the same weight or a better one
/// ([`super::release_names::weight_of`]) that names the file otherwise. The
/// other way round, a file the older revision proves is not doubtful because
/// a newer list of its weight, or a lesser one, knows some of its tracks.
/// `None` when there is no older revision to weigh.
fn newest_revisions_first(seen: &[Seen], ranks: &[u8]) -> Option<Vec<Seen>> {
    use super::release_names::{ranks_as_older_part, weight_of};
    let older = |index: usize| {
        ranks
            .get(index)
            .is_some_and(|rank| ranks_as_older_part(*rank))
    };
    if !(0..seen.len()).any(older) {
        return None;
    }
    // A MAME software list proves a file and never names it: no weight.
    let weight = |index: usize| {
        ranks
            .get(index)
            .filter(|rank| **rank != u8::MAX)
            .map(|rank| weight_of(*rank))
    };
    let name = |index: usize| match &seen[index] {
        Seen::Verified(identity) => identity.canonical.canonical_dat_name.as_deref(),
        _ => None,
    };
    let (by_older, by_newest): (Vec<usize>, Vec<usize>) = (0..seen.len())
        .filter(|index| proves(&seen[*index]))
        .partition(|index| older(*index));
    // Those of `proofs` by a list that weighs no less than the one at `index`.
    let above = |proofs: &[usize], index: usize| -> Vec<usize> {
        let weighs = |one: &usize| weight(*one).is_some_and(|one| Some(one) <= weight(index));
        proofs.iter().copied().filter(weighs).collect()
    };
    let aside = |index: usize| {
        let newest = above(&by_newest, index);
        match &seen[index] {
            Seen::Verified(_) if older(index) => {
                !newest.is_empty() && !newest.iter().any(|one| name(*one) == name(index))
            }
            _ if older(index) => !by_newest.is_empty(),
            Seen::SomeOfIt | Seen::NotWhole => {
                newest.is_empty() && !above(&by_older, index).is_empty()
            }
            _ => false,
        }
    };
    Some(
        seen.iter()
            .enumerate()
            .map(|(index, answer)| {
                if aside(index) {
                    Seen::NoEntry
                } else {
                    answer.clone()
                }
            })
            .collect(),
    )
}

/// The answers with the doubts of lesser lists set aside, when a better one
/// verified the file by a full checksum (owner, 2027-01-02: "protecting
/// verified matches from weaker or unreliable alternatives"). A game list goes
/// before a list of a part of the system (cover disks, collections, demos),
/// both before one of unofficial releases
/// ([`super::release_names::weight_of`]). A lesser list that has the game
/// twice, only in part, by CRC alone or under another name does not make the
/// match doubtful. One that verified it under the same name stays. What it
/// calls the file is still kept beside the match ([`listed_elsewhere`]).
/// `None` when there is nothing to set aside.
fn without_lesser_doubts(seen: &[Seen], ranks: &[u8]) -> Option<Vec<Seen>> {
    // A MAME software list is weighed on its own, in the next step.
    let weight = |index: usize| {
        ranks
            .get(index)
            .filter(|rank| **rank != u8::MAX)
            .map(|rank| super::release_names::weight_of(*rank))
    };
    let name = |answer: &Seen| match answer {
        Seen::Verified(identity) => identity.canonical.canonical_dat_name.clone(),
        _ => None,
    };
    let proving = || (0..seen.len()).filter(|index| proves(&seen[*index]));
    let Some(best) = proving().filter_map(weight).min() else {
        // Only a MAME software list proves the file. It names nothing, so a
        // list that names the file stays; the mere doubts of a list of a
        // part, or of unofficial releases, do not stand against the match.
        proving().next()?;
        let doubts = |index: usize| {
            weight(index).is_some_and(|own| own > 0) && !matches!(seen[index], Seen::Verified(_))
        };
        (0..seen.len()).find(|index| doubts(*index))?;
        return Some(
            seen.iter()
                .enumerate()
                .map(|(index, answer)| {
                    if doubts(index) {
                        Seen::NoEntry
                    } else {
                        answer.clone()
                    }
                })
                .collect(),
        );
    };
    let lesser = |index: usize| weight(index).is_some_and(|own| own > best);
    if !(0..seen.len()).any(lesser) {
        return None;
    }
    let proven: Vec<Option<String>> = seen
        .iter()
        .enumerate()
        .filter(|(index, answer)| weight(*index) == Some(best) && proves(answer))
        .map(|(_, answer)| name(answer))
        .collect();
    Some(
        seen.iter()
            .enumerate()
            .map(|(index, answer)| {
                let agrees = name(answer).is_some_and(|own| proven.contains(&Some(own)));
                if lesser(index) && !agrees {
                    Seen::NoEntry
                } else {
                    answer.clone()
                }
            })
            .collect(),
    )
}

/// [`settle`], once the doubts of lesser lists are set aside.
fn settle_better_first(seen: &[Seen], names: &[String], ranks: &[u8]) -> Settled {
    let is_list = |index: usize| ranks.get(index) == Some(&u8::MAX);
    if !(0..seen.len()).any(is_list) {
        return settle_among(seen, names, ranks);
    }
    let another_names_it = seen
        .iter()
        .enumerate()
        .any(|(index, answer)| !is_list(index) && matches!(answer, Seen::Verified(_)));
    let list_verified = seen
        .iter()
        .enumerate()
        .any(|(index, answer)| is_list(index) && matches!(answer, Seen::Verified(_)));
    // Another catalogue verified: the lists' answers are set aside. Only a
    // list verified (by SHA-1) while the others are CRC-only "probable": those
    // neither name nor contradict, the list decides as if it were alone.
    let masked: Vec<Seen> = seen
        .iter()
        .enumerate()
        .map(|(index, answer)| match answer {
            _ if another_names_it && is_list(index) => Seen::NoEntry,
            Seen::Probable(_) if !another_names_it && list_verified && !is_list(index) => {
                Seen::NoEntry
            }
            _ => answer.clone(),
        })
        .collect();
    if !another_names_it && !list_verified {
        return settle_among(seen, names, ranks);
    }
    match settle_among(&masked, names, ranks) {
        Settled::Match(mut verified) if another_names_it => {
            // The lists that verified the same bytes are saved too, but only
            // when they read the same content from the same file.
            let first = verified.iter().find_map(|index| match &seen[*index] {
                Seen::Verified(identity) => Some(identity),
                _ => None,
            });
            for (index, answer) in seen.iter().enumerate() {
                if let (true, Seen::Verified(identity), Some(first)) =
                    (is_list(index), answer, first)
                {
                    if !same_read(identity, first) {
                        return Settled::Unsettled(
                            "The file changed while it was being checked".into(),
                        );
                    }
                    verified.push(index);
                }
            }
            verified.sort_unstable();
            Settled::Match(verified)
        }
        other => other,
    }
}

fn settle_among(seen: &[Seen], names: &[String], ranks: &[u8]) -> Settled {
    // A list that names archives themselves matched this one: that stands,
    // although the other lists could not look at the game in it.
    let too_large = |answer: &Seen| {
        matches!(answer, Seen::Unsettled(why)
            if why.starts_with(super::library_verification::GAME_TOO_LARGE))
    };
    if seen.iter().any(|s| matches!(s, Seen::Verified(_))) && seen.iter().any(too_large) {
        let others: Vec<Seen> = seen
            .iter()
            .map(|one| {
                if too_large(one) {
                    Seen::NoEntry
                } else {
                    one.clone()
                }
            })
            .collect();
        return settle_among(&others, names, ranks);
    }
    if let Some((index, Seen::Unsettled(why))) = seen
        .iter()
        .enumerate()
        .find(|(_, s)| matches!(s, Seen::Unsettled(_)))
    {
        // What no list has a part in is said without naming one.
        if why == super::library_verification::REMOTE_NOT_READ
            || why == super::library_verification::GAME_IS_A_FOLDER
            || why.starts_with(super::library_verification::GAME_TOO_LARGE)
        {
            return Settled::Unsettled(why.clone());
        }
        return Settled::Unsettled(format!("Not settled by {}: {why}", names[index]));
    }
    if let Some(index) = seen
        .iter()
        .position(|s| matches!(s, Seen::Ambiguous | Seen::SomeOfIt))
    {
        return Settled::Ambiguous(format!("{}{LISTED_MORE_THAN_ONCE}", names[index]));
    }
    // Like the above, another list's match does not settle it.
    if seen.iter().any(|s| matches!(s, Seen::NotWhole)) {
        return Settled::Ambiguous(super::library_verification::EXACT_NOT_WHOLE.into());
    }
    let named: Vec<(usize, &Option<String>)> = seen
        .iter()
        .enumerate()
        .filter_map(|(index, s)| match s {
            Seen::Verified(identity) => Some((index, &identity.canonical.canonical_dat_name)),
            Seen::Probable(name) => Some((index, name)),
            _ => None,
        })
        .collect();
    let distinct: BTreeSet<&Option<String>> = named.iter().map(|(_, name)| *name).collect();
    if !distinct.contains(&None)
        && distinct.len() > 1
        && !one_release(seen)
        && let Some(best) = best_named_by_exact_hash(seen, ranks)
    {
        let Seen::Verified(identity) = &seen[best] else {
            unreachable!("only a verified answer is chosen");
        };
        let others_same_read = seen.iter().all(|s| match s {
            Seen::Verified(other) => same_read(other, identity),
            _ => true,
        });
        if !others_same_read {
            return Settled::Unsettled("The file changed while it was being checked".into());
        }
        return Settled::Match(with_its_release_number(seen, best));
    }
    if distinct.contains(&None) || (distinct.len() > 1 && !one_release(seen)) {
        return Settled::Ambiguous(format!(
            "{CATALOGUES_DISAGREE}{}",
            named
                .iter()
                .map(|(index, name)| format!(
                    "{} says {}",
                    names[*index],
                    name.as_deref().unwrap_or("(no name)")
                ))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    if !named.is_empty() {
        let verified: Vec<usize> = seen
            .iter()
            .enumerate()
            .filter(|(_, s)| matches!(s, Seen::Verified(_)))
            .map(|(index, _)| index)
            .collect();
        if verified.is_empty() {
            return Settled::Unsettled(ONLY_CRC_MATCH.into());
        }
        // Every verifying catalogue must have read the same content from the
        // same file object.
        let proofs: Vec<&PersistedLibraryDatIdentity> = verified
            .iter()
            .filter_map(|index| match &seen[*index] {
                Seen::Verified(identity) => Some(identity.as_ref()),
                _ => None,
            })
            .collect();
        if proofs.iter().any(|p| !same_read(p, proofs[0])) {
            return Settled::Unsettled("The file changed while it was being checked".into());
        }
        return Settled::Match(verified);
    }
    // One list has the whole game when it verified above; otherwise the
    // first list with a part of it says what is missing.
    if let Some(detail) = seen.iter().find_map(|s| match s {
        Seen::Partly(detail) => Some(detail),
        _ => None,
    }) {
        return Settled::Ambiguous(detail.clone());
    }
    // No catalogue matched. A definitive "listed in none" needs at least one
    // proof-bearing negative, and every negative must be about the same
    // content read from the same file object.
    let negatives: Vec<&PersistedLibraryDatIdentity> = seen
        .iter()
        .filter_map(|s| match s {
            Seen::NoMatch(identity) => Some(identity.as_ref()),
            _ => None,
        })
        .collect();
    let Some(first) = negatives.first() else {
        if !seen.is_empty() && seen.iter().all(|s| matches!(s, Seen::FormatNotListed)) {
            return Settled::Unsettled(NO_LIST_NAMES_FORMAT.into());
        }
        return Settled::Unsettled(NO_CATALOGUE_DEFINITIVE.into());
    };
    if first.audit_file.is_none() && first.disc_members.is_empty() {
        return Settled::Unsettled("The file read was not recorded; check it again".into());
    }
    if negatives.iter().any(|n| !same_read(n, first)) {
        return Settled::Unsettled("The file changed while it was being checked".into());
    }
    Settled::NotListed(Box::new((*first).clone()))
}

/// Whether catalogues that use different names for a game name one release:
/// every one of them matched the game by SHA-1 or SHA-256 and no two names
/// contradict each other ([`compatible_release_names`]). Each catalogue's row
/// keeps its own name. A weaker match or any contradiction (title, region,
/// revision, hack, bad or alternate dump...) stays a disagreement; whether
/// they all read the same content is checked by the caller.
///
/// [`compatible_release_names`]: super::release_names::compatible_release_names
fn one_release(seen: &[Seen]) -> bool {
    let mut names = Vec::new();
    for answer in seen {
        match answer {
            Seen::Verified(identity) => {
                let DatVerificationState::VerifiedSingleMatch { algorithm } =
                    &identity.verification_state
                else {
                    return false;
                };
                let (true, Some(name)) = (
                    ["SHA-1", "SHA-256"].contains(&algorithm.as_str()),
                    identity.canonical.canonical_dat_name.as_deref(),
                ) else {
                    return false;
                };
                names.push(name);
            }
            Seen::Probable(_) => return false,
            _ => {}
        }
    }
    names.iter().enumerate().all(|(index, a)| {
        names[index + 1..]
            .iter()
            .all(|b| super::release_names::compatible_release_names(a, b))
    })
}

/// Whether two results were read from the same content of the same file
/// object (hashes compared, outer-file and disc-file fingerprints, and the
/// same archive member). Catalogues may prove one member with different
/// algorithms (MD5 in one list, SHA-1 in another): that is still one read,
/// so the member's matching algorithm is not compared here (#501).
fn same_read(a: &PersistedLibraryDatIdentity, b: &PersistedLibraryDatIdentity) -> bool {
    let member = |identity: &PersistedLibraryDatIdentity| {
        identity.archive_member.as_ref().map(|m| {
            (
                m.member_name.clone(),
                m.member_index,
                m.archive_format.clone(),
            )
        })
    };
    a.audited_hashes == b.audited_hashes
        && a.audit_file == b.audit_file
        && a.disc_members == b.disc_members
        && member(a) == member(b)
}

/// Whether a save read the game exactly as the screen did: the same
/// verified entry, from the same content and file object.
fn same_result(
    saved: &PersistedLibraryDatIdentity,
    screened: &PersistedLibraryDatIdentity,
) -> bool {
    matches!(
        saved.verification_state,
        DatVerificationState::VerifiedSingleMatch { .. }
    ) && saved.verification_state == screened.verification_state
        && saved.canonical == screened.canonical
        && saved.matched_entries == screened.matched_entries
        && saved.archive_member == screened.archive_member
        && same_read(saved, screened)
}

/// What one catalogue said about a game, from its projected result.
/// `member_hit`: a member of the archive matched this catalogue. That is
/// content evidence about the game, so a weaker answer about the archive as
/// a whole (CRC only, filename only, no match, no usable evidence) never
/// replaces it: the answer stays ambiguous unless the archive itself is
/// verified or ambiguous (#501).
fn seen_for_finding(identity: PersistedLibraryDatIdentity, member_hit: bool) -> Seen {
    match Seen::of(identity) {
        seen @ (Seen::Verified(_) | Seen::Ambiguous | Seen::SomeOfIt | Seen::Partly(_)) => seen,
        _ if member_hit => Seen::SomeOfIt,
        seen => seen,
    }
}

struct PoolScreen {
    /// What each catalogue (in set order) said, per archive id.
    seen: BTreeMap<i64, Vec<Seen>>,
    /// The digest each catalogue had when it was read, in set order.
    shas: Vec<String>,
}

enum PoolFailure {
    /// About the catalogue set; the system's other sets would fail alike.
    Group(String),
    /// Files changed (they are dropped and the rest tried again) or the
    /// library could not be read.
    Set {
        reason: String,
        changed: Vec<PathBuf>,
    },
}

/// Puts the hashes an earlier check saved for `rows` into the run's hash
/// cache, so screening does not read those files again. Only a loose file
/// that is still the very object that was hashed counts (path, size, times,
/// device and inode; the cache checks this again on use and never trusts
/// storage that cannot show a change). A save still reads the file afresh.
/// Whatever cannot be reused is simply read.
fn reuse_saved_hashes(db: &Database, rows: &BTreeMap<i64, PathBuf>, hash_cache: &Path) {
    let mut cache = super::sources::audit_cache::AuditHashCache::load(hash_cache.to_path_buf());
    let mut reused = false;
    for (id, path) in rows {
        let Ok(saved) = db.library_dat_identities_for_item(*id) else {
            continue;
        };
        // A game listed in none of an earlier set of lists has no result
        // row, only that record: its hashes are of the same file.
        let of_the_set = db
            .catalogue_set_no_match_for(*id)
            .ok()
            .flatten()
            .map(|record| record.facts);
        for identity in saved.into_iter().chain(of_the_set) {
            // Dated only when a save may use it too ([`super::saved_checksum`]).
            let read_at = super::saved_checksum::reason_to_read(path, &identity)
                .is_none()
                .then(|| identity.audited_at.clone());
            let hashes = identity.audited_hashes;
            let (Some(file), Some(crc32), Some(md5), Some(sha1)) =
                (identity.audit_file, hashes.crc32, hashes.md5, hashes.sha1)
            else {
                continue;
            };
            if &file.path == path && identity.disc_members.is_empty() && file.still_current() {
                cache.insert_read_at(path, &file, crc32, md5, sha1, read_at);
                reused = true;
                break;
            }
        }
    }
    if reused {
        let _ = cache.save();
    }
}

/// Gives the games of `group` that were listed in none of the system's lists
/// the same answer for the lists it has now, where that can be told without
/// reading them, and returns those games. Owner, 2027-01-02: "Automatically
/// reconsider affected games using saved identification evidence when
/// catalogues are added or improved".
///
/// Only lists that are new or changed since the answer are asked
/// ([`super::carried_answers`]); one that was removed changes nothing. The
/// answer keeps the facts it had, the date of the read (or that none is
/// known) included. A game one of those lists could have, one that changed,
/// one on storage that cannot show a change, and one whose answer is from
/// before a changed rule are not in the result: they are checked as always.
fn carry_not_listed(
    database_path: &Path,
    group: &ReauditGroup,
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    cancel: &AtomicBool,
    reuse: &RunReuse,
) -> Result<Vec<i64>, String> {
    if group.pool.is_empty() || group.chosen_only {
        return Ok(Vec::new());
    }
    let now = crate::database::CatalogueSet::new(
        &group.platform,
        group
            .pool
            .iter()
            .map(|c| (c.source_id.clone(), c.sha256.clone()))
            .collect(),
    );
    let now_sha = now.sha256();
    let db = Database::open_read_only(database_path).map_err(|e| e.to_string())?;
    let rules = RuleDates::read(database_path);
    let mut by_set: BTreeMap<String, Vec<crate::database::CatalogueSetNoMatch>> = BTreeMap::new();
    // One that is verified by an older revision is asked afresh.
    let unanswered = |item: &&ReauditItem| !item.remote && item.status.is_none();
    for item in group.items.iter().filter(unanswered) {
        unless_stopped(Some(cancel))?;
        let Some(record) = db
            .catalogue_set_no_match_for(item.archive_id)
            .map_err(|e| e.to_string())?
        else {
            continue;
        };
        let earlier = Earlier {
            platform: &group.platform,
            path: &item.path,
            answer: Answer::InNoList,
        };
        if record.set_sha256 != now_sha
            && super::saved_checksum::storage_vouches_for(&item.path)
            && record.holds(
                &item.path,
                item.size_bytes,
                &group.platform,
                &record.set_sha256,
                false,
            )
            && !rules.outdated(&earlier, &record.checked_at)
        {
            by_set
                .entry(record.set_sha256.clone())
                .or_default()
                .push(record);
        }
    }
    let mut carried = Vec::new();
    for (set_sha, records) in by_set {
        let Some(before) = db.catalogue_set(&set_sha).map_err(|e| e.to_string())? else {
            continue;
        };
        let known: HashSet<&str> = before
            .catalogues
            .iter()
            .map(|(_, sha256)| sha256.as_str())
            .collect();
        let mut listed = super::carried_answers::ListedFiles::default();
        let mut added = false;
        for list in &group.pool {
            if known.contains(list.sha256.as_str()) {
                continue;
            }
            unless_stopped(Some(cancel))?;
            added = true;
            let kept = reuse.catalogue(&list.source_id, resolve)?;
            if kept.1.sha256() != list.sha256 {
                return Err(format!("{} changed meanwhile", list.display_name));
            }
            listed.add(kept.1.parsed());
        }
        if added && super::carried_answers::compared_in_another_form(&group.platform) {
            continue;
        }
        for record in records {
            unless_stopped(Some(cancel))?;
            if !added
                || (record.facts.disc_members.is_empty()
                    && listed.rules_out(&record.path, &record.facts.audited_hashes))
            {
                carried.push((record.archive_id, record.path, record.facts));
            }
        }
    }
    drop(db);
    // In steps: each is one transaction that asks about every list of the
    // system for every game, and others wait for the library meanwhile. What
    // an earlier step wrote counts, whatever becomes of a later one.
    let mut written = Vec::new();
    for step in carried.chunks(ReauditLimits::default().max_games_per_set.max(1)) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        match Database::open_existing(database_path)
            .and_then(|mut db| db.record_catalogue_set_no_matches(&now, step, &[]))
        {
            Ok(ids) => written.extend(ids),
            Err(error) => {
                log::info!(
                    "{}: not every earlier answer was kept: {error}",
                    group.platform
                );
                break;
            }
        }
    }
    Ok(written)
}

/// Reads `rows` against every catalogue of the group's set. Nothing is
/// saved. Fails as a whole when any catalogue cannot be read or a file
/// changes during the reads: a partial read never settles anything.
#[allow(clippy::too_many_arguments)]
fn screen_pool(
    database_path: &Path,
    group: &ReauditGroup,
    rows: &BTreeMap<i64, PathBuf>,
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    progress: &dyn Fn(ReauditProgress),
    hash_cache: &Path,
    earlier: &HashMap<i64, u32>,
    reuse: &RunReuse,
) -> Result<PoolScreen, PoolFailure> {
    let set_failure = |reason: String| PoolFailure::Set {
        reason,
        changed: Vec::new(),
    };
    let db = Database::open_read_only(database_path).map_err(|e| set_failure(e.to_string()))?;
    // The places only: the saved identity reports are most of what a large
    // library holds, and a preview never reads them.
    // (Read once for the run: see [`RunReuse`].)
    // The size-of-the-library work of a preview is in it, done once for the
    // run instead of once for each catalogue of each set.
    let library = reuse.library(database_path).map_err(set_failure)?;
    if !reuse.read_again {
        reuse_saved_hashes(&db, rows, hash_cache);
    }
    let by_path: HashMap<&Path, i64> = rows.iter().map(|(id, p)| (p.as_path(), *id)).collect();
    let mut screen = PoolScreen {
        seen: rows.keys().map(|id| (*id, Vec::new())).collect(),
        shas: Vec::new(),
    };
    // Every archive is unpacked once for all of them.
    // And, between runs, not again while the file is the very same.
    let _screening = match hash_cache.parent() {
        Some(folder) => super::sources::archive_reads::Screening::begin_keeping(folder),
        None => super::sources::archive_reads::Screening::begin(),
    };
    let planned = group.pool.iter();
    let planned = planned.map(|c| (c.source_id.clone(), c.sha256.clone()));
    let _noting = note_long_reads(
        database_path,
        rows,
        &group.source_id,
        crate::database::CatalogueSet::new(&group.platform, planned.collect()).sha256(),
        earlier,
    );
    let mut watch = None;
    for (index, catalogue) in group.pool.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(set_failure(
                "Cancelled. No verification results saved.".into(),
            ));
        }
        progress(ReauditProgress::CatalogueOfSet {
            index: index + 1,
            of: group.pool.len(),
            catalogue: catalogue.display_name.clone(),
        });
        let preview = reuse
            .catalogue(&catalogue.source_id, resolve)
            .and_then(|kept| {
                preview_rows_verification_frozen(
                    &kept.0,
                    &kept.1,
                    database_path.to_path_buf(),
                    group.platform.clone(),
                    rows.clone(),
                    remote_rows(group),
                    &library,
                )
            })
            .map_err(|why| {
                PoolFailure::Group(format!(
                    "{} cannot be used now: {why}",
                    catalogue.display_name
                ))
            })?;
        // The first catalogue's view of the files is the one every later
        // read is compared with, after the last of them.
        let watch = watch.get_or_insert_with(|| preview.input_watch());
        let screened = preview
            .screen(trusted, cancel, hash_cache)
            .map_err(|reason| PoolFailure::Set {
                reason,
                changed: watch.changed(),
            })?;
        screen.shas.push(preview.sha256.clone());
        let mut this: BTreeMap<i64, Seen> = BTreeMap::new();
        for exclusion in &screened.unchecked {
            if let Some(id) = by_path.get(exclusion.path.as_path()) {
                // A member of an archive matched this catalogue, but the
                // archive as a whole got no result (a member listed twice,
                // one disk of several, say): that is evidence about the game,
                // never "not listed".
                let seen = match Seen::of_reason(&exclusion.reason) {
                    Seen::NotWhole => Seen::NotWhole,
                    _ if screened.member_hits.contains(&exclusion.path) => Seen::SomeOfIt,
                    seen => seen,
                };
                this.insert(*id, seen);
            }
        }
        for finding in screened.findings {
            if let Some(id) = by_path.get(finding.path.as_path()) {
                let member_hit = screened.member_hits.contains(&finding.path);
                this.insert(*id, seen_for_finding(finding.identity, member_hit));
            }
        }
        for (id, seen) in &mut screen.seen {
            seen.push(
                this.remove(id)
                    .unwrap_or_else(|| Seen::Unsettled("no result was reported".into())),
            );
        }
    }
    if let Some(watch) = watch {
        let changed = watch.changed();
        if !changed.is_empty() {
            return Err(PoolFailure::Set {
                reason: "A file changed while it was being checked".into(),
                changed,
            });
        }
    }
    Ok(screen)
}

/// For a trial of catalogues the person chose: each game none of them
/// lists gets a re-check note per catalogue tried, so the selector can say
/// it was tried. A note is an explanation, never a result.
fn note_tried_not_listed(
    database_path: &Path,
    group: &ReauditGroup,
    not_listed: &[(i64, PathBuf, PersistedLibraryDatIdentity)],
    totals: &mut VerificationTotals,
) {
    if not_listed.is_empty() {
        return;
    }
    let notes: Vec<(i64, PathBuf, String)> = not_listed
        .iter()
        .map(|(id, path, _)| (*id, path.clone(), TRIED_NOT_LISTED.to_string()))
        .collect();
    let saved = Database::open_existing(database_path).and_then(|mut db| {
        for catalogue in &group.pool {
            db.record_dat_recheck_attempts(&catalogue.source_id, None, &notes)?;
        }
        Ok(())
    });
    if let Err(error) = saved {
        for (_, path, _) in not_listed {
            totals.unchecked.push(VerificationExclusion {
                path: path.clone(),
                reason: format!(
                    "That the chosen catalogues do not list it could not be noted: {error}"
                ),
            });
        }
    }
}

/// One set read against every catalogue of its system's set, settled per
/// game ([`settle`]) and saved:
/// - one identity the catalogues agree on: the ordinary verification is run
///   and saved for each catalogue that verified it, exactly as a check
///   against that catalogue alone would save it (its own source id, bytes
///   and proof);
/// - listed in none: one catalogue-set record for the game (schema 29);
/// - catalogues disagree or one is ambiguous: nothing saved, a reason kept;
/// - anything else: nothing saved, a reason kept.
#[allow(clippy::too_many_arguments)]
fn run_pool_set(
    database_path: &Path,
    group: &ReauditGroup,
    set: &[ReauditItem],
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    progress: &dyn Fn(ReauditProgress),
    hash_cache: &Path,
    earlier: &HashMap<i64, u32>,
    reuse: &RunReuse,
) -> SetOutcome {
    let mut rows: BTreeMap<i64, PathBuf> = set
        .iter()
        .map(|item| (item.archive_id, item.path.clone()))
        .collect();
    let mut outcome = SetOutcome {
        totals: None,
        dropped: Vec::new(),
        catalogue_sha256: None,
        failure: None,
        group_only: false,
        settled_notes: Vec::new(),
        name_candidates: Vec::new(),
    };
    let names: Vec<String> = group.pool.iter().map(|c| c.display_name.clone()).collect();
    let ranks: Vec<u8> = group.pool.iter().map(|c| c.rank).collect();
    let remote: BTreeSet<i64> = set
        .iter()
        .filter(|item| item.remote)
        .map(|item| item.archive_id)
        .collect();
    let mut plain_retry_used = false;
    let screen = loop {
        if rows.is_empty() {
            return outcome;
        }
        if cancel.load(Ordering::Relaxed) {
            outcome.failure = Some("Cancelled. No verification results saved.".into());
            return outcome;
        }
        // What a note about a block that fails is valid for.
        let planned = group.pool.iter();
        outcome.catalogue_sha256 = Some(
            crate::database::CatalogueSet::new(
                &group.platform,
                planned
                    .map(|c| (c.source_id.clone(), c.sha256.clone()))
                    .collect(),
            )
            .sha256(),
        );
        match screen_pool(
            database_path,
            group,
            &rows,
            resolve,
            trusted,
            cancel,
            progress,
            hash_cache,
            earlier,
            reuse,
        ) {
            Ok(screen) => break screen,
            Err(PoolFailure::Group(reason)) => {
                reuse.forget_all();
                outcome.group_only = Database::open_read_only(database_path).is_ok();
                outcome.failure = Some(reason);
                return outcome;
            }
            Err(PoolFailure::Set { reason, changed }) => {
                reuse.forget_all();
                if cancel.load(Ordering::Relaxed) {
                    outcome.failure = Some(reason);
                    return outcome;
                }
                let before = rows.len();
                rows.retain(|id, path| {
                    let own = changed.iter().any(|c| c == path);
                    let beside = !own
                        && changed.iter().any(|c| {
                            !set.iter().any(|i| &i.path == c) && c.parent() == path.parent()
                        });
                    if own || beside {
                        outcome.dropped.push((
                            *id,
                            path.clone(),
                            if own {
                                "The file changed while it was being checked"
                            } else {
                                "Another file in this game's folder changed while it was being checked"
                            }
                            .into(),
                        ));
                    }
                    !(own || beside)
                });
                let dropped_now = before - rows.len();
                // Never a second remote read the person did not confirm: when
                // a file changed, only the local games are tried again.
                let retrying = dropped_now > 0 || (remote.is_empty() && !plain_retry_used);
                if dropped_now > 0 {
                    rows.retain(|id, path| {
                        let again = !remote.contains(id);
                        if !again {
                            outcome.dropped.push((
                                *id,
                                path.clone(),
                                "Another file checked with it changed, so it was not read again; check it again later".into(),
                            ));
                        }
                        again
                    });
                }
                if dropped_now == 0 {
                    plain_retry_used = true;
                }
                progress(ReauditProgress::SetNotSaved {
                    reason: reason.clone(),
                    retrying,
                });
                if !retrying {
                    outcome.failure = Some(reason);
                    return outcome;
                }
            }
        }
    };
    let catalogue_set = crate::database::CatalogueSet::new(
        &group.platform,
        group
            .pool
            .iter()
            .zip(&screen.shas)
            .map(|(c, sha)| (c.source_id.clone(), sha.clone()))
            .collect(),
    );
    outcome.catalogue_sha256 = Some(catalogue_set.sha256());
    let mut totals = VerificationTotals {
        catalogue_sha256: catalogue_set.sha256(),
        ..Default::default()
    };
    let mut to_save: BTreeMap<usize, BTreeMap<i64, PathBuf>> = BTreeMap::new();
    let mut not_listed = Vec::new();
    let mut elsewhere = Vec::new();
    for (id, seen) in &screen.seen {
        let seen = &own_lists_first(seen, &group.pool);
        let path = rows[id].clone();
        match settle(seen, &names, &ranks) {
            Settled::Match(verified) => {
                for index in verified {
                    let listed = listed_elsewhere(seen, &names, &ranks, index);
                    if let (false, Seen::Verified(read)) = (listed.is_empty(), &seen[index]) {
                        elsewhere.push(crate::database::OtherCatalogueNames {
                            archive_id: *id,
                            source_id: group.pool[index].source_id.clone(),
                            name: read.canonical.canonical_dat_name.clone(),
                            hashes: read.audited_hashes.clone(),
                            listed,
                        });
                    }
                    to_save.entry(index).or_default().insert(*id, path.clone());
                }
            }
            Settled::Ambiguous(mut why) => {
                totals.ambiguous += 1;
                // Marks an X68000 disagreement made by the rule that names a
                // DIM image matched exactly by two lists: such a note stays
                // settled; an unmarked older one is asked again.
                if why.starts_with(CATALOGUES_DISAGREE) {
                    let candidates: Vec<_> = seen
                        .iter()
                        .enumerate()
                        .filter_map(|(index, answer)| match answer {
                            Seen::Verified(read) => super::name_candidates::candidate_of(read),
                            Seen::Probable(Some(name)) => {
                                Some(super::name_candidates::probable_candidate(
                                    &group.pool[index].source_id,
                                    &names[index],
                                    name,
                                ))
                            }
                            _ => None,
                        })
                        .collect();
                    if let (false, Some(file)) = (
                        candidates.is_empty(),
                        super::name_candidates::file_key(&path),
                    ) {
                        outcome
                            .name_candidates
                            .push((*id, path.clone(), file, candidates));
                    }
                    why.push_str(NAMES_NOTED);
                }
                if super::dim_contents::is_x68000(Some(&group.platform))
                    && why.starts_with(CATALOGUES_DISAGREE)
                {
                    why.push_str(DIM_IMAGES_COMPARED);
                }
                outcome.settled_notes.push((*id, path, why));
            }
            Settled::NotListed(facts) => not_listed.push((*id, path, *facts)),
            Settled::Unsettled(why) => totals
                .unchecked
                .push(VerificationExclusion { path, reason: why }),
        }
    }
    // Each catalogue's own verification, run and saved as usual, but only
    // when it reads every one of its games exactly as the screen did: the
    // same catalogue bytes, the same entry, the same content from the same
    // file object. Anything else saves nothing from that catalogue. A save
    // that fails leaves the others saved.
    let mut verified: BTreeSet<i64> = BTreeSet::new();
    let mut save_failed: BTreeMap<i64, String> = BTreeMap::new();
    // The library is read once for the set's saves, not once for each
    // catalogue saved (measured: that was 2.9 GB of reads for 100 games).
    // Each save still checks the library against this view inside its own
    // write transaction, so a change since then refuses that save.
    let save_view = (!to_save.is_empty())
        .then(|| reuse.library(database_path).ok())
        .flatten();
    for (index, chosen) in &to_save {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let catalogue = &group.pool[*index];
        let expected: HashMap<&Path, &PersistedLibraryDatIdentity> = chosen
            .iter()
            .filter_map(
                |(id, path)| match screen.seen.get(id).and_then(|s| s.get(*index)) {
                    Some(Seen::Verified(identity)) => Some((path.as_path(), identity.as_ref())),
                    _ => None,
                },
            )
            .collect();
        let saved = reuse
            .catalogue(&catalogue.source_id, resolve)
            .and_then(|kept| match &save_view {
                Some(view) => preview_rows_verification_frozen(
                    &kept.0,
                    &kept.1,
                    database_path.to_path_buf(),
                    group.platform.clone(),
                    chosen.clone(),
                    remote_rows(group),
                    view,
                ),
                None => preview_rows_verification(
                    kept.0.clone(),
                    database_path.to_path_buf(),
                    group.platform.clone(),
                    chosen.clone(),
                    remote_rows(group),
                ),
            })
            .and_then(|preview| {
                if preview.sha256 != screen.shas[*index] {
                    return Err(format!(
                        "{} changed while the games were checked. Check again.",
                        catalogue.display_name
                    ));
                }
                let audit = |p| progress(ReauditProgress::Audit(p));
                let as_screened = |path: &Path, read: &PersistedLibraryDatIdentity| {
                    expected
                        .get(path)
                        .is_some_and(|screened| same_result(read, screened))
                };
                if reuse.read_again {
                    return preview.execute_expecting(trusted, cancel, &audit, &as_screened);
                }
                // Read again only where a saved checksum cannot stand in
                // for it ([`super::saved_checksum`]).
                preview.execute_expecting_reusing(trusted, cancel, &audit, &as_screened, hash_cache)
            });
        match saved {
            Ok(result) => {
                totals.saved += result.saved;
                if let Some(withheld) = result.save_withheld {
                    totals.save_withheld = Some(withheld);
                }
                let by_path: HashMap<&Path, i64> =
                    chosen.iter().map(|(id, p)| (p.as_path(), *id)).collect();
                for finding in &result.findings {
                    if finding.kind == VerificationFindingKind::Verified
                        && let Some(id) = by_path.get(finding.path.as_path())
                    {
                        verified.insert(*id);
                    }
                }
            }
            Err(why) => {
                for id in chosen.keys() {
                    save_failed.entry(*id).or_insert_with(|| why.clone());
                }
            }
        }
    }
    // A stop during the saves: what was saved stays saved; nothing else is
    // recorded, and the rest is simply not reached.
    let stopped = cancel.load(Ordering::Relaxed);
    let matched: BTreeSet<i64> = to_save.values().flat_map(|c| c.keys().copied()).collect();
    if !stopped {
        for id in &matched {
            if !verified.contains(id) {
                totals.unchecked.push(VerificationExclusion {
                    path: rows[id].clone(),
                    reason: save_failed.get(id).cloned().unwrap_or_else(|| {
                        "The result changed between the check and the save; check it again".into()
                    }),
                });
            }
        }
    }
    totals.verified = verified.len();
    let verified_ids: Vec<i64> = verified.iter().copied().collect();
    let not_listed = if stopped { Vec::new() } else { not_listed };
    let not_listed = if group.chosen_only {
        note_tried_not_listed(database_path, group, &not_listed, &mut totals);
        Vec::new()
    } else {
        not_listed
    };
    if !not_listed.is_empty() || !verified_ids.is_empty() {
        match Database::open_existing(database_path).and_then(|mut db| {
            let written =
                db.record_catalogue_set_no_matches(&catalogue_set, &not_listed, &verified_ids)?;
            // Only added detail: a failure here never undoes a saved result.
            elsewhere.retain(|one| verified.contains(&one.archive_id));
            if let Err(error) = db.record_other_catalogue_names(&elsewhere) {
                log::warn!("other catalogues' names were not saved: {error}");
            }
            Ok(written)
        }) {
            Ok(written) => {
                totals.no_match = written.len();
                totals.saved += written.len();
                for (id, path, _) in &not_listed {
                    if !written.contains(id) {
                        totals.unchecked.push(VerificationExclusion {
                            path: path.clone(),
                            reason: "Not saved as listed in no catalogue: the game moved or now has a result".into(),
                        });
                    }
                }
            }
            Err(error) => {
                for (_, path, _) in &not_listed {
                    totals.unchecked.push(VerificationExclusion {
                        path: path.clone(),
                        reason: format!(
                            "The \"listed in no catalogue\" result could not be saved: {error}"
                        ),
                    });
                }
            }
        }
    }
    if stopped {
        // Settled-but-unsaved reasons are only kept for a finished set.
        outcome.settled_notes.clear();
        outcome.name_candidates.clear();
        totals.ambiguous = 0;
        totals.unchecked.clear();
    }
    outcome.totals = Some(totals);
    outcome
}

/// Checks the planned rows again, one bounded set per transaction.
///
/// Only rows in `plan` are read or written; the plan is never widened. The
/// caller must have shown the plan and been told to go ahead: this writes
/// to the library database. Game files are only ever read.
///
/// Returns `Err` only when nothing was started. Once running, every way a
/// set can fail is reported in the [`ReauditReport`], and every saved set
/// stays saved.
pub fn run_reaudit(
    database_path: &Path,
    plan: &ReauditPlan,
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    limits: ReauditLimits,
    progress: &dyn Fn(ReauditProgress),
) -> Result<ReauditReport, String> {
    let lock = RunLock::acquire_as(database_path, false)?;
    run_locked(
        database_path,
        plan,
        resolve,
        trusted,
        cancel,
        limits,
        progress,
        false,
        lock,
    )
}

/// [`run_reaudit`] for a person who asked for the files to be read again: no
/// checksum saved earlier is used, and every result saved is a fresh one.
pub fn run_reaudit_reading_again(
    database_path: &Path,
    plan: &ReauditPlan,
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    limits: ReauditLimits,
    progress: &dyn Fn(ReauditProgress),
) -> Result<ReauditReport, String> {
    let lock = RunLock::acquire_as(database_path, false)?;
    run_locked(
        database_path,
        plan,
        resolve,
        trusted,
        cancel,
        limits,
        progress,
        true,
        lock,
    )
}

/// [`run_reaudit`] for automatic background identification
/// ([`super::auto_identify`]): it never waits for the run lock, and a run
/// someone asks for meanwhile waits for it to stop instead of being refused
/// (the background run watches [`background_yield_requested`]).
pub fn run_reaudit_in_background(
    database_path: &Path,
    plan: &ReauditPlan,
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    limits: ReauditLimits,
    progress: &dyn Fn(ReauditProgress),
) -> Result<ReauditReport, String> {
    let lock = RunLock::acquire_as(database_path, true)?;
    run_locked(
        database_path,
        plan,
        resolve,
        trusted,
        cancel,
        limits,
        progress,
        false,
        lock,
    )
}

/// Whether the saved result for this game and catalogue is one the person
/// chose a title for (kept by the save when the same bytes are found again).
fn holds_a_persons_choice(database_path: &Path, archive_id: i64, source_id: &str) -> bool {
    Database::open_read_only(database_path)
        .and_then(|db| db.library_dat_identities_for_item(archive_id))
        .map(|rows| {
            rows.iter()
                .any(|row| row.source.source_id == source_id && row.person_choice.is_some())
        })
        .unwrap_or(false)
}

#[allow(clippy::too_many_arguments)]
fn run_locked(
    database_path: &Path,
    plan: &ReauditPlan,
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    limits: ReauditLimits,
    progress: &dyn Fn(ReauditProgress),
    read_again: bool,
    lock: RunLock,
) -> Result<ReauditReport, String> {
    let planned = plan.games();
    let mut report = ReauditReport {
        planned,
        ..Default::default()
    };
    let mut done = 0usize;
    let earlier = earlier_timeouts(database_path);
    let reuse = RunReuse {
        read_again,
        ..Default::default()
    };
    // Discs are read afresh as well, each once for the whole run.
    let _afresh = read_again.then(super::chd_track_audit::ReadingAfresh::begin);
    // Loose-file hashes shared by the catalogues of one set; private to this
    // run and removed with it.
    let hash_cache = if plan.groups.iter().any(|g| !g.pool.is_empty()) {
        Some(tempfile::tempdir().map_err(|e| format!("Could not prepare the check: {e}"))?)
    } else {
        None
    };
    let mut pace = Pace::new();
    let mut failed_in_a_row = 0;
    'groups: for group in &plan.groups {
        // The catalogues of one system are what its sets share; those of the
        // last system are not held while the next one is read.
        reuse.forget_all();
        let group_limits = if group.pool.is_empty() {
            limits
        } else {
            ReauditLimits {
                max_bytes_per_set: limits.max_bytes_per_set.min(MAX_BYTES_PER_POOL_SET),
                ..limits
            }
        };
        // What is already known needs no game read: only the lists that are
        // new are asked. Should that fail, the games are checked as always.
        let carried: HashSet<i64> =
            match carry_not_listed(database_path, group, resolve, cancel, &reuse) {
                Ok(carried) => carried.into_iter().collect(),
                Err(why) => {
                    log::info!("{}: earlier answers not reused: {why}", group.platform);
                    reuse.forget_all();
                    HashSet::new()
                }
            };
        if !carried.is_empty() {
            report.no_match += carried.len();
            report.saved += carried.len();
            report.sets_saved += 1;
            done += carried.len();
            for id in &carried {
                report.saved_games.push(*id);
                report.finished.push((group.source_id.clone(), *id));
            }
        }
        let group = &ReauditGroup {
            items: group
                .items
                .iter()
                .filter(|item| !carried.contains(&item.archive_id))
                .cloned()
                .collect(),
            ..group.clone()
        };
        let mut rest = group.items.as_slice();
        let mut underway = super::unfinished_check::Underway::new(database_path, &group.platform);
        // Games at the front of `rest` that are checked singly, because
        // together they failed.
        let mut one_by_one = 0;
        while !rest.is_empty() {
            // Counted as open before the last look: a closing EmuWiz either
            // stops this set here or waits for it.
            let _open = OpenSet::begin();
            if asked_to_stop(cancel) {
                report.stopped = Some(ReauditStop::Cancelled);
                break 'groups;
            }
            let from_here = rest;
            let size = if one_by_one > 0 {
                one_by_one -= 1;
                1
            } else {
                next_set(rest, pace.limits(group_limits))
            };
            let (set, after) = rest.split_at(size);
            rest = after;
            let began = std::time::Instant::now();
            crate::phase_log::mark(&format!(
                "set before this one ({}: {} games next)",
                group.platform,
                set.len()
            ));
            reading_now().insert(lock.path.clone(), group.platform.clone());
            progress(ReauditProgress::SetStarted {
                source_id: group.source_id.clone(),
                platform: group.platform.clone(),
                games: set.len(),
                done,
                planned,
            });
            // The checksums are shared by the lists of this set only. Kept for
            // the whole run, the file was read and written in full for every
            // list of every set: the more games were done, the slower it got.
            if let Some(cache) = &hash_cache {
                let _ = std::fs::remove_file(cache.path().join(LOOSE_HASHES));
            }
            let (outcome, given_up) =
                finishing_the_set(cancel, progress, |cancel, progress| match &hash_cache {
                    Some(cache) if !group.pool.is_empty() => run_pool_set(
                        database_path,
                        group,
                        set,
                        resolve,
                        trusted,
                        cancel,
                        progress,
                        &cache.path().join(LOOSE_HASHES),
                        &earlier,
                        &reuse,
                    ),
                    _ => run_set(
                        database_path,
                        group,
                        set,
                        resolve,
                        trusted,
                        cancel,
                        progress,
                        &earlier,
                        &reuse,
                    ),
                });
            pace.learn(began.elapsed(), reuse.prepared.take_preparing());
            let by_path: HashMap<&Path, &ReauditItem> =
                set.iter().map(|item| (item.path.as_path(), item)).collect();
            let mut notes: Vec<(i64, PathBuf, String)> = outcome.dropped;
            if let Some(totals) = &outcome.totals {
                report.verified += totals.verified;
                report.no_match += totals.no_match;
                report.ambiguous += totals.ambiguous;
                report.saved += totals.saved;
                report.sets_saved += 1;
                report
                    .saved_games
                    .extend(set.iter().map(|item| item.archive_id));
                // A set stopped during its saves is not finished: its games
                // stay in a kept plan.
                if !given_up {
                    report.finished.extend(
                        set.iter()
                            .map(|item| (group.source_id.clone(), item.archive_id)),
                    );
                }
                for finding in &totals.findings {
                    if let Some(item) = by_path.get(finding.path.as_path())
                        && item.saved_verdict == "verified_single_match"
                        && finding.kind != VerificationFindingKind::Verified
                    {
                        // Same bytes under the entries the person chose from:
                        // their choice still holds, so this is neither a
                        // contradiction nor a game that needs a choice.
                        if finding.kind == VerificationFindingKind::Ambiguous
                            && holds_a_persons_choice(
                                database_path,
                                item.archive_id,
                                &group.source_id,
                            )
                        {
                            report.ambiguous = report.ambiguous.saturating_sub(1);
                            continue;
                        }
                        report.contradictions.push(ReauditContradiction {
                            archive_id: item.archive_id,
                            source_id: group.source_id.clone(),
                            path: item.path.clone(),
                            saved_verdict: item.saved_verdict.clone(),
                            now: finding.kind,
                        });
                    }
                }
                for unchecked in &totals.unchecked {
                    if let Some(item) = by_path.get(unchecked.path.as_path()) {
                        let before = earlier.get(&item.archive_id).copied().unwrap_or(0);
                        let reason = counting_timeouts(unchecked.reason.clone(), before);
                        notes.push((item.archive_id, item.path.clone(), reason));
                    }
                }
                // Only now: a check that brings EmuWiz down before it has saved
                // anything must not be what every start goes back to.
                if !rest.is_empty() {
                    underway.more_to_come();
                }
                progress(ReauditProgress::SetSaved {
                    verified: totals.verified,
                    no_match: totals.no_match,
                    ambiguous: totals.ambiguous,
                    not_checked: notes.len(),
                });
            }
            // Results were reached but none was kept, for no game: is it the
            // library?
            let unsaved = outcome
                .totals
                .as_ref()
                .is_some_and(|t| t.saved == 0 && !notes.is_empty())
                .then(|| library_takes_nothing(database_path))
                .flatten();
            if unsaved.is_some() {
                // Nothing of it is in the library: it stays planned.
                let mine: HashSet<i64> = set.iter().map(|item| item.archive_id).collect();
                report.finished.retain(|(_, id)| !mine.contains(id));
                report.saved_games.retain(|id| !mine.contains(id));
            }
            let mut block_failure = None;
            let stop = match (&outcome.totals, outcome.failure) {
                _ if unsaved.is_some() => unsaved.map(ReauditStop::Interrupted),
                (Some(_), _) | (None, None) => None,
                (None, Some(_)) if given_up || asked_to_stop(cancel) => {
                    Some(ReauditStop::Cancelled)
                }
                (None, Some(reason)) if outcome.group_only => {
                    Some(ReauditStop::Interrupted(reason))
                }
                (None, Some(reason)) => match library_takes_nothing(database_path) {
                    Some(why) => Some(ReauditStop::Interrupted(why)),
                    None => {
                        block_failure = Some(reason);
                        None
                    }
                },
            };
            // Together they failed, and no file was changed: one of them may be
            // the cause, so each is checked for itself.
            if let Some(reason) = &block_failure
                && set.len() > 1
                && !passes_by_itself(reason)
                // Never a second network read the person did not confirm.
                && !set.iter().any(|item| item.remote)
                && set.iter().any(|item| its_folder_is_there(&item.path))
            {
                crate::phase_log::mark(&format!(
                    "{} {} games one by one now: {reason}",
                    set.len(),
                    group.platform
                ));
                rest = from_here;
                one_by_one = set.len();
                continue;
            }
            if stop.is_none() {
                done += set.len();
            }
            // A game that gives no result is noted and the run goes on behind
            // it. It used to end here, and every later run began with the
            // same games again.
            if let Some(reason) = &block_failure {
                crate::phase_log::mark(&format!(
                    "{} {} games without a result: {reason}",
                    set.len(),
                    group.platform
                ));
                let dropped: HashSet<i64> = notes.iter().map(|(id, _, _)| *id).collect();
                for item in set.iter().filter(|i| !dropped.contains(&i.archive_id)) {
                    let gone = !its_folder_is_there(&item.path);
                    if gone || passes_by_itself(reason) {
                        // No answer about the game: it stays planned.
                        report.not_checked.push(ReauditNote {
                            archive_id: item.archive_id,
                            source_id: group.source_id.clone(),
                            path: item.path.clone(),
                            reason: if gone {
                                "Its folder cannot be reached now".into()
                            } else {
                                reason.clone()
                            },
                        });
                    } else {
                        failed_in_a_row += 1;
                        report
                            .finished
                            .push((group.source_id.clone(), item.archive_id));
                        notes.push((item.archive_id, item.path.clone(), reason.clone()));
                    }
                }
            } else if outcome.totals.is_some() {
                failed_in_a_row = 0;
            }
            let group_failure = match (&stop, outcome.group_only) {
                (Some(ReauditStop::Interrupted(reason)), true) => Some(reason.clone()),
                _ => None,
            };
            if let Some(reason) = &group_failure {
                // This catalogue or system cannot be used: none of the
                // group's remaining rows will be read in this run.
                notes.extend(
                    group
                        .items
                        .iter()
                        .skip_while(|item| item.archive_id != set[0].archive_id)
                        .map(|item| (item.archive_id, item.path.clone(), reason.clone())),
                );
            }
            if let Some(withheld) = outcome
                .totals
                .as_ref()
                .and_then(|t| t.save_withheld.clone())
            {
                report.warnings.push(withheld);
            }
            // Its system's only list has answered: no older result is left.
            if group.pool.is_empty()
                && outcome.totals.is_some()
                && let Some(sha256) = &outcome.catalogue_sha256
            {
                let asked: Vec<i64> = (set.iter())
                    .filter(|item| item.status == Some(SavedDatEvidenceStatus::OlderRevision))
                    .map(|item| item.archive_id)
                    .collect();
                if !asked.is_empty()
                    && let Err(error) = Database::open_existing(database_path).and_then(|mut db| {
                        db.end_older_results_answered_by(&group.source_id, sha256, &asked)
                    })
                {
                    report.warnings.push(format!(
                        "Results by an earlier revision could not be ended: {error}"
                    ));
                }
            }
            // The notes explain, after a restart, why a row is still not
            // current. Failing to write one never undoes a saved set, but
            // it is reported.
            if !outcome.name_candidates.is_empty() {
                let saved = Database::open_existing(database_path)
                    .and_then(|mut db| db.save_name_candidates(&outcome.name_candidates));
                if let Err(error) = saved {
                    report.warnings.push(format!(
                        "The names the catalogues give {} games could not be saved: {error}",
                        outcome.name_candidates.len()
                    ));
                }
            }
            if !notes.is_empty() || !outcome.settled_notes.is_empty() {
                let all: Vec<_> = notes
                    .iter()
                    .chain(&outcome.settled_notes)
                    .cloned()
                    .collect();
                // (A set's own digest already says how it was compared.)
                let digest = outcome.catalogue_sha256.as_deref().map(|sha| {
                    if group.pool.is_empty() {
                        super::dim_contents::answer_digest(&group.platform, sha)
                    } else {
                        sha.to_string()
                    }
                });
                let recorded = Database::open_existing(database_path).and_then(|mut db| {
                    db.record_dat_recheck_attempts(&group.source_id, digest.as_deref(), &all)
                });
                if let Err(error) = recorded {
                    report.warnings.push(format!(
                        "The reasons {} games were not checked could not be recorded: {error}",
                        notes.len()
                    ));
                }
            }
            report
                .not_checked
                .extend(
                    notes
                        .into_iter()
                        .map(|(archive_id, path, reason)| ReauditNote {
                            archive_id,
                            source_id: group.source_id.clone(),
                            path,
                            reason,
                        }),
                );
            if group_failure.is_some() {
                continue 'groups;
            }
            if let Some(stop) = stop {
                report.stopped = Some(stop);
                break 'groups;
            }
            if let Some(reason) = block_failure
                && failed_in_a_row >= FAILED_IN_A_ROW
            {
                report.stopped = Some(ReauditStop::Interrupted(format!(
                    "{failed_in_a_row} games one after another could not be checked ({reason})"
                )));
                break 'groups;
            }
            // Stopped while this set was being saved: what it saved stays.
            if asked_to_stop(cancel) {
                report.stopped = Some(ReauditStop::Cancelled);
                break 'groups;
            }
        }
    }
    report.not_reached = planned
        .saturating_sub(report.verified + report.no_match + report.ambiguous)
        .saturating_sub(report.not_checked.len());
    // The order of a release's discs, tapes or disks only changes with a game
    // of such a format: a check of cartridges leaves it (rebuilding it reads
    // every game's saved results: minutes on a large library).
    let orders_media = plan.groups.iter().any(|group| {
        group.items.iter().any(|item| {
            item.path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| crate::media_set::dat_disc_order::dat_order_family(e).is_some())
        })
    });
    // A ZIP may hold one disk of a set: only a catalogue's word for it says so.
    let orders_media = orders_media
        || (report.sets_saved > 0 && {
            let zips = plan
                .groups
                .iter()
                .flat_map(|group| &group.items)
                .filter(|item| {
                    item.path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
                })
                .map(|item| item.archive_id)
                .collect::<Vec<_>>();
            !zips.is_empty()
                && Database::open_existing(database_path)
                    .and_then(|db| db.any_verified_as_one_of_a_set(&zips))
                    .unwrap_or(true)
        });
    log::info!(
        "re-check: {} sets saved; {} disc order",
        report.sets_saved,
        if orders_media {
            "rebuilding"
        } else {
            "leaving (no disc, tape or disk game was read)"
        }
    );
    if report.sets_saved > 0 && orders_media {
        if DISC_ORDER_LATER.load(Ordering::Relaxed) {
            rebuild_disc_order_later(database_path);
        } else {
            report.disc_order = Some(
                Database::open_existing(database_path)
                    .and_then(|mut db| db.refresh_dat_disc_order(0))
                    .map_err(|e| e.to_string()),
            );
        }
    }
    Ok(report)
}

/// Set by the window: a run ends when its games are saved, and the order of
/// discs, tapes and disks is rebuilt behind it. The rebuild looks at every such
/// game's saved results (minutes on a large library under load), and a person
/// who has just checked games must not wait for it with the page "Working…".
static DISC_ORDER_LATER: AtomicBool = AtomicBool::new(false);
static DISC_ORDER_RUNNING: AtomicBool = AtomicBool::new(false);

/// Lets runs end before the disc order is rebuilt (the program that shows a
/// window; a command-line run rebuilds before it ends, as it must).
pub fn rebuild_disc_order_behind_runs(behind: bool) {
    DISC_ORDER_LATER.store(behind, Ordering::Relaxed);
}

/// One rebuild at a time, on its own thread; a rebuild asked for while one
/// runs is not needed: the one running starts from the library as it is read
/// and the next run's own rebuild follows its saves.
fn rebuild_disc_order_later(database_path: &Path) {
    if DISC_ORDER_RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let database_path = database_path.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("disc-order".into())
        .spawn(move || {
            let started = std::time::Instant::now();
            let outcome = Database::open_existing(&database_path)
                .and_then(|mut db| db.refresh_dat_disc_order(0));
            match outcome {
                Ok(outcome) => log::info!(
                    "disc order rebuilt behind the run: {} discs in {:.1} s",
                    outcome.discs,
                    started.elapsed().as_secs_f64()
                ),
                Err(error) => log::warn!("disc order was not rebuilt: {error}"),
            }
            DISC_ORDER_RUNNING.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        DISC_ORDER_RUNNING.store(false, Ordering::Release);
    }
}

/// Re-checking one game's saved catalogue results, run after Blue renames a
/// game (and after that rename is undone): a saved result is tied to the
/// file's name, so it stops counting until the file is read again.
#[derive(Clone, Debug)]
pub struct GameRecheck {
    pub plan: ReauditPlan,
    /// `None` when nothing needed reading.
    pub report: Option<ReauditReport>,
}

impl GameRecheck {
    /// One plain sentence for the person; `None` when the game has no saved
    /// catalogue result at all (so there was nothing to keep verified).
    pub fn summary(&self) -> Option<String> {
        const LATER: &str = "It shows as not verified until you re-check it (Re-check this game).";
        if self.plan.saved_rows == 0 {
            return None;
        }
        let blocked = self
            .plan
            .blocked
            .iter()
            .find(|b| b.block != ReauditBlock::DoesNotApply);
        let Some(report) = &self.report else {
            return Some(match blocked.map(|b| &b.block) {
                Some(ReauditBlock::CatalogueUnavailable) => {
                    format!("Its catalogue is not available now, so it was not re-checked. {LATER}")
                }
                Some(ReauditBlock::FileUnavailable) => {
                    format!("Its file could not be reached, so it was not re-checked. {LATER}")
                }
                Some(ReauditBlock::SystemUnknown) => {
                    format!("Its system is not known, so it was not re-checked. {LATER}")
                }
                _ => "Its catalogue result is still current.".into(),
            });
        };
        Some(if report.verified > 0 {
            "Re-checked against its catalogue: still verified.".into()
        } else if report.no_match > 0 {
            "Re-checked: the file no longer matches its catalogue entry, so it is not verified. The earlier result is kept in its history.".into()
        } else if report.ambiguous > 0 {
            "Re-checked: more than one catalogue entry fits, so it is not verified until you choose one (Re-check this game).".into()
        } else if let Some(note) = report.not_checked.first() {
            format!("The re-check could not finish: {}. {LATER}", note.reason)
        } else if let Some(ReauditStop::Interrupted(why)) = &report.stopped {
            format!("The re-check could not finish: {why}. {LATER}")
        } else {
            format!("The re-check produced no result. {LATER}")
        })
    }
}

/// Re-checks only `archive_id`'s saved results that are no longer current,
/// through the ordinary re-check engine ([`run_reaudit`]): the file is read
/// again against the catalogue's bytes now, and nothing is carried over
/// without that. Replaced results are kept in history by the engine's rules.
pub fn recheck_game(
    database_path: &Path,
    archive_id: i64,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    resolve: &dyn Fn(&str) -> Result<ResolvedCatalogue, String>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
) -> Result<GameRecheck, String> {
    let plan = plan_reaudit_for_game(database_path, catalogues, archive_id)?;
    let report = if plan.games() == 0 {
        None
    } else {
        Some(run_reaudit(
            database_path,
            &plan,
            resolve,
            trusted,
            cancel,
            ReauditLimits::default(),
            &|_| {},
        )?)
    };
    Ok(GameRecheck { plan, report })
}

#[cfg(test)]
#[path = "reaudit_relink_entry_tests.rs"]
mod relink_entry_tests;
#[cfg(test)]
#[path = "reaudit_settle_tests.rs"]
mod settle_tests;

#[cfg(test)]
mod pace_tests {
    use super::{Pace, ReauditLimits, SET_TIME};
    use std::time::Duration;

    const NONE: (Duration, Duration) = (Duration::ZERO, Duration::ZERO);
    const MOST: ReauditLimits = ReauditLimits {
        max_games_per_set: 250,
        max_bytes_per_set: u64::MAX,
    };

    /// 1,000 games of `each`, with lists that take `lists` for every set.
    fn sets_for(each: Duration, lists: Duration) -> Vec<usize> {
        let (mut pace, mut left, mut sets) = (Pace::new(), 1_000, Vec::new());
        while left > 0 {
            let games = pace.limits(MOST).max_games_per_set.min(left);
            left -= games;
            sets.push(games);
            pace.learn(each * games as u32 + lists, (lists, lists));
        }
        sets
    }

    #[test]
    fn lists_read_again_for_every_set_do_not_make_the_sets_smaller() {
        // Ten seconds of lists for each set, games of a hundredth of a second.
        let sets = sets_for(Duration::from_millis(10), Duration::from_secs(10));
        assert!(sets.len() <= 7, "{sets:?}");
        assert!(
            sets.iter().rev().skip(1).all(|games| *games >= 25),
            "{sets:?}"
        );
    }

    #[test]
    fn slow_games_make_the_sets_smaller_and_quick_ones_larger() {
        let slow = sets_for(Duration::from_secs(1), Duration::ZERO);
        assert!(
            slow[5..].iter().all(|games| (1..=6).contains(games)),
            "{slow:?}"
        );
        let quick = sets_for(Duration::from_millis(1), Duration::ZERO);
        assert_eq!(quick[..4], [25, 50, 100, 200]);
    }

    /// A set costs something of its own besides its games (here a second and a
    /// half). Sets stay near the aim and do not settle far below it.
    #[test]
    fn sets_come_close_to_the_time_they_may_take() {
        let took = |games: usize| Duration::from_millis(1_500 + 70 * games as u64);
        let mut pace = Pace::new();
        for _ in 0..8 {
            pace.learn(took(pace.games), NONE);
        }
        assert!((45..=50).contains(&pace.games), "{}", pace.games);
    }

    /// The first set reads the lists and keeps them: that time is not the
    /// games', and no later set has it.
    #[test]
    fn preparing_the_lists_once_does_not_count() {
        let mut pace = Pace::new();
        pace.learn(
            Duration::from_secs(61),
            (Duration::from_secs(60), Duration::ZERO),
        );
        assert_eq!(pace.games, 50);
        pace.learn(SET_TIME * 2, NONE);
        assert_eq!(pace.games, 25);
    }
}

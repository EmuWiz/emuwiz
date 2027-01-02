//! Source-aware read projections shared by library consumers. Raw saved rows
//! remain available for history; these projections require current evidence.
use super::*;
use crate::dat::configured_catalogues::ConfiguredCatalogue;
use crate::dat::library_identity_summary::{
    DatProvenanceFreshness, DatVerificationState, DiscFileState,
};
use crate::dat::model::DatEcosystem;
use crate::dat::naming_preference::NamesBy;

#[derive(Debug, Default)]
pub struct CurrentLibraryDatEvidence {
    pub exact: HashMap<i64, Option<&'static str>>,
    pub states: HashMap<i64, LibraryDatState>,
    /// The audited hashes behind each exact match in `exact`, taken from the
    /// same current, unchanged-file evidence. Absent when two verified rows
    /// for one item disagree, so a caller never picks one of them.
    pub exact_hashes: HashMap<i64, crate::dat::library_identity_summary::LibraryItemHashes>,
    /// The audited hashes from every current row for an item, whatever its
    /// verdict (the same unchanged-file and current-source rules as above).
    /// Absent when two current rows disagree. Hashes only: never proof.
    pub current_hashes: HashMap<i64, crate::dat::library_identity_summary::LibraryItemHashes>,
    /// The SHA-1 of the game itself behind each exact match in `exact`: for a
    /// game inside an archive the matched member's, where `exact_hashes` has
    /// the archive's. Absent when it is not known or two rows disagree.
    pub content_sha1: HashMap<i64, String>,
    /// The SHA-256 of the game itself, by the same rules as `content_sha1`:
    /// for a game inside an archive the matched catalogue entry's (when the
    /// catalogue lists one), never the archive's. Absent when not known or
    /// two rows disagree.
    pub content_sha256: HashMap<i64, String>,
    /// The catalogue entries behind each exact match in `exact`.
    pub exact_entries: HashMap<i64, Vec<crate::editions::VerifiedEntry>>,
    /// The one system a current SHA-1 or SHA-256 match establishes, where it
    /// is the system the game is already recorded under. Launch evidence
    /// only: never saved, and never a platform assignment.
    pub verified_systems: HashMap<i64, VerifiedSystem>,
    /// The PlayStation the package behind an exact match was made for, where
    /// it is not the one the game is recorded under. For artwork and cheat
    /// lookups only: never a platform assignment.
    pub made_for: HashMap<i64, &'static str>,
    /// What is known of each game whose storage cannot show a replaced file
    /// and that has no current result. Shown to the person only: never
    /// identity, launch, naming or duplicate evidence.
    pub weak_storage: HashMap<i64, WeakStorageMatch>,
}

/// A game's system as its current verified catalogue match states it, tied
/// to the exact file object that match is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VerifiedSystem {
    platform: &'static str,
    stamp: FileStamp,
}

/// Device, inode, size, modification and change times of a file, where the
/// storage keeps them honestly.
pub(crate) type FileStamp = (u64, u64, u64, (i64, i64), (i64, i64));

pub(crate) fn file_stamp(path: &std::path::Path) -> Option<FileStamp> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path).ok()?;
    if crate::identity_source::hashing::storage_is_weak(path) {
        return None;
    }
    m.is_file().then(|| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            (m.mtime(), m.mtime_nsec()),
            (m.ctime(), m.ctime_nsec()),
        )
    })
}

impl VerifiedSystem {
    /// The system, while `path` is still the unchanged file that was matched;
    /// any change to the file withdraws it at once.
    pub fn current_for(&self, path: &std::path::Path) -> Option<&'static str> {
        (file_stamp(path) == Some(self.stamp)).then_some(self.platform)
    }

    /// The system `path` was verified as, when it is a file that is plainly
    /// no longer the one that was matched: it can be read on storage that
    /// keeps file details honestly, and they differ. `None` for an unchanged
    /// file, a missing one, or storage that cannot say. For explaining a
    /// refusal only; it never allows anything [`Self::current_for`] does not.
    pub fn changed_since_verified(&self, path: &std::path::Path) -> Option<&'static str> {
        file_stamp(path)
            .is_some_and(|now| now != self.stamp)
            .then_some(self.platform)
    }

    /// For a game filed under `recorded`, matched by `saved` (a current row).
    /// Only a match strong enough to identify a system
    /// ([`crate::dat::identity::identifies_system`]), or a raw X68000 disk
    /// matched by its contents
    /// ([`crate::dat::identity::confirms_x68000_by_dim_contents`]), from a
    /// catalogue of exactly the recorded one, counts; a disc's other files are
    /// not covered by the stamp, so disc sets never do.
    ///
    /// This part needs no file: the system such a match may stand for, or
    /// `None` when it cannot stand for one (then the file needs no stamp).
    fn could_be(
        saved: &crate::dat::library_identity_summary::PersistedLibraryDatIdentity,
        recorded: Option<&str>,
    ) -> Option<&'static str> {
        let platform = recorded.and_then(crate::canonical_platform_for_alias)?;
        ((crate::dat::identity::identifies_system(saved)
            || crate::dat::identity::confirms_x68000_by_dim_contents(saved, Some(platform)))
            && saved.disc_members.is_empty()
            && names_system(saved, platform))
        .then_some(platform)
    }

    /// From the file's one look ([`look_once`]): its stamp, taken first, and
    /// its state judged after it, so the stamp is of the matched file.
    fn from_look(platform: &'static str, look: &LookOnce) -> Option<Self> {
        let stamp = look.stamp?;
        (look.state.0 == DiscFileState::Unchanged).then_some(Self { platform, stamp })
    }
}

/// Whether the catalogue of `saved` speaks for exactly `platform`.
fn names_system(
    saved: &crate::dat::library_identity_summary::PersistedLibraryDatIdentity,
    platform: &str,
) -> bool {
    use crate::dat::identity::{CatalogueSystems, catalogue_systems};
    matches!(
        catalogue_systems(&saved.source),
        CatalogueSystems::One(one)
            if one == platform
                || crate::platform::equivalent_platform_ids(&one).contains(&platform)
    )
}

/// Why one saved DAT row does, or does not, count as current evidence.
///
/// Only rows that [count](SavedDatEvidenceStatus::counts) feed
/// [`CurrentLibraryDatEvidence`]. Every other value names what a re-check
/// would have to establish; none of them is ever treated as verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SavedDatEvidenceStatus {
    /// Audit-bound proof is present and the file and catalogue are unchanged.
    Current,
    /// Saved before the audited file or the catalogue digest was recorded.
    MissingProof,
    /// The audited file was rewritten, replaced or can no longer be tied to
    /// the object that was hashed.
    FileChanged,
    /// Nothing shows a change, but the file is on storage whose metadata
    /// cannot show one; only reading the content again would tell.
    ContentUnconfirmed,
    /// The file is gone, unreadable or marked missing in the library.
    FileUnavailable,
    /// The catalogue bytes or revision differ from the audited catalogue.
    CatalogueChanged,
    /// The catalogue is not configured now, or has no content digest.
    CatalogueUnavailable,
    /// The saved result does not apply to this row (another source id, or a
    /// negative from a catalogue that does not cover the game's system).
    DoesNotApply,
    /// An exact match of this unchanged file in an earlier revision of its
    /// list. It goes on counting as verified, by that revision, until a new
    /// check has saved its answer in its place.
    OlderRevision,
    /// The same, on storage that cannot show whether the file changed.
    OlderRevisionUnconfirmed,
}

impl SavedDatEvidenceStatus {
    /// Whether an exact match with this status counts as verified.
    pub fn counts(self) -> bool {
        matches!(self, Self::Current | Self::OlderRevision)
    }

    /// Whether an exact match with this status counts as matched before.
    pub fn counts_unconfirmed(self) -> bool {
        matches!(
            self,
            Self::ContentUnconfirmed | Self::OlderRevisionUnconfirmed
        )
    }
}

/// Starts the id a verified result has while no list in use is the one it came
/// from: an import replaced that list. Never the id of a list.
pub(crate) const KEPT_LIST: &str = "kept-list:";

/// Whether a saved result came from a list of which no revision is in use.
pub fn is_of_a_kept_list(source_id: &str) -> bool {
    source_id.starts_with(KEPT_LIST)
}

/// The column of a saved row `d` that says whether an older revision's match
/// can still stand: no check of all the lists of its game's system has found
/// the game in none of them since.
const STANDS: &str = "NOT EXISTS(SELECT 1 FROM dat_catalogue_set_no_matches n \
     WHERE n.archive_id = d.archive_id AND n.checked_at >= d.audited_at)";

/// One saved DAT row with the reason it is or is not current. Metadata only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedDatEvidenceRow {
    pub archive_id: i64,
    pub dat_source_id: String,
    pub path: PathBuf,
    pub platform: Option<String>,
    pub size_bytes: Option<u64>,
    /// The saved verdict column (`verified_single_match`, `no_match`, ...).
    pub saved_verdict: String,
    pub audited_at: String,
    pub status: SavedDatEvidenceStatus,
    /// Whether the result says something about a game of this system at all:
    /// "not in this list" from another system's list does not, whether or not
    /// that list is still there.
    pub about_its_system: bool,
    /// The person chose this title among several entries for the same dump.
    pub person_chose: bool,
}

struct SavedRowInputs<'a> {
    source_id: &'a str,
    source: Option<&'a ConfiguredCatalogue>,
    size_bytes: Option<i64>,
    platform: Option<&'a str>,
    marked_stale: bool,
    library_missing: bool,
    /// No check since has found the game in none of its lists ([`STANDS`]).
    stands: bool,
}

/// The outcome of the checks of a file on storage that cannot show whether
/// the file was replaced ([`crate::identity_source::hashing::storage_is_weak`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeakStorageOutcome {
    /// Read in full and matched by this process, no change detectable since.
    VerifiedThisSession,
    /// Matched exactly at an earlier check; not read since EmuWiz started.
    PreviouslyMatched,
    /// The last check of its content found no match.
    NotMatched,
    /// The last check found more than one fitting entry, or no exact one.
    NeedsReview,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeakStorageMatch {
    pub outcome: WeakStorageOutcome,
    /// When the check behind the outcome read the content.
    pub checked_at: String,
    /// The SHA-1 and size this file was recorded with, for a game whose outcome is
    /// `PreviouslyMatched` or `VerifiedThisSession` and whose saved rows all agree. Hashes only:
    /// the library uses them to show that two records are the same file, never as proof.
    pub recorded: Option<crate::dat::library_identity_summary::LibraryItemHashes>,
}

/// The recorded SHA-1 and size when every saved row about this content agrees on the size and is
/// about one file (a disc's sheet is not one file). `None` otherwise.
fn recorded_hashes(
    about: &[&(
        String,
        std::sync::Arc<crate::dat::library_identity_summary::PersistedLibraryDatIdentity>,
    )],
    sha1: &str,
) -> Option<crate::dat::library_identity_summary::LibraryItemHashes> {
    let mut size = None;
    for (_, row) in about {
        if !row.disc_members.is_empty() {
            return None;
        }
        let this = row.audited_hashes.size_bytes?;
        if *size.get_or_insert(this) != this {
            return None;
        }
    }
    Some(crate::dat::library_identity_summary::LibraryItemHashes {
        size_bytes: size,
        sha1: Some(sha1.to_ascii_lowercase()),
        ..Default::default()
    })
}

/// The rule for [`CurrentLibraryDatEvidence::weak_storage`]. The content last
/// seen (read by this process, otherwise by the newest check) decides which
/// saved rows still describe the file; a row about other bytes is dropped.
fn weak_storage_match(
    path: &std::path::Path,
    rows: &[(
        String,
        std::sync::Arc<crate::dat::library_identity_summary::PersistedLibraryDatIdentity>,
    )],
) -> Option<WeakStorageMatch> {
    let read = crate::identity_source::hashing::session_read(path);
    let newest = rows.iter().map(|(at, _)| at).max()?;
    let sha1 = match &read {
        Some((hashes, _)) => hashes.sha1.clone(),
        None => {
            let mut last = rows.iter().filter(|(at, _)| at == newest);
            let first = last.next()?.1.audited_hashes.sha1.clone()?;
            if last.any(|(_, row)| {
                !row.audited_hashes
                    .sha1
                    .as_ref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&first))
            }) {
                return None;
            }
            first
        }
    };
    let about: Vec<_> = rows
        .iter()
        .filter(|(_, row)| {
            row.audited_hashes
                .sha1
                .as_ref()
                .is_some_and(|s| s.eq_ignore_ascii_case(&sha1))
        })
        .collect();
    let last = |wanted: fn(&DatVerificationState) -> bool| {
        about
            .iter()
            .filter(|(_, row)| wanted(&row.verification_state))
            .map(|(at, _)| at.clone())
            .max()
    };
    let verified = last(|state| matches!(state, DatVerificationState::VerifiedSingleMatch { .. }));
    let unsettled = last(|state| {
        matches!(
            state,
            DatVerificationState::AmbiguousMultipleCandidates { .. }
                | DatVerificationState::Conflicting { .. }
        )
    })
    .or_else(|| {
        last(|state| matches!(state, DatVerificationState::Probable)).filter(|_| verified.is_none())
    });
    if let Some(checked_at) = unsettled {
        return Some(WeakStorageMatch {
            outcome: WeakStorageOutcome::NeedsReview,
            checked_at,
            recorded: None,
        });
    }
    // A disc is more than the one file read here (its sheet).
    let read = read.filter(|_| {
        about.iter().any(|(_, row)| {
            row.disc_members.is_empty()
                && matches!(
                    row.verification_state,
                    DatVerificationState::VerifiedSingleMatch { .. }
                )
        })
    });
    let (outcome, checked_at) = match (verified, &read) {
        (Some(_), Some((_, read_at))) => (WeakStorageOutcome::VerifiedThisSession, read_at.clone()),
        (Some(at), None) => (WeakStorageOutcome::PreviouslyMatched, at),
        (None, _) => (
            WeakStorageOutcome::NotMatched,
            last(|state| matches!(state, DatVerificationState::NoMatch))?,
        ),
    };
    let recorded = matches!(
        outcome,
        WeakStorageOutcome::PreviouslyMatched | WeakStorageOutcome::VerifiedThisSession
    )
    .then(|| recorded_hashes(&about, &sha1))
    .flatten();
    Some(WeakStorageMatch {
        outcome,
        checked_at,
        recorded,
    })
}

/// The SHA-1 of the game a verified row is about, from what it already saved.
/// Not known for a disc container matched by its tracks, or when the
/// catalogue's checksum leaves out a header the file has.
pub(super) fn verified_content_sha1(
    saved: &crate::dat::library_identity_summary::PersistedLibraryDatIdentity,
) -> Option<String> {
    verified_content_hash(saved, "SHA-1", saved.audited_hashes.sha1.as_ref())
}

/// The SHA-256 of the game's own bytes, by the rules of `verified_content_sha1`.
pub(crate) fn verified_content_sha256(
    saved: &crate::dat::library_identity_summary::PersistedLibraryDatIdentity,
) -> Option<String> {
    verified_content_hash(saved, "SHA-256", saved.audited_hashes.sha256.as_ref())
}

/// A checksum of the game itself, never an archive's. For a game inside an
/// archive: the one matched catalogue entry's (member audits keep the
/// entry's checksums). For a loose file: only its own audited value. Loose
/// audits keep no entry checksums, and the audit need not have computed
/// every algorithm, so a loose file matched on SHA-1 has no SHA-256 here.
fn verified_content_hash(
    saved: &crate::dat::library_identity_summary::PersistedLibraryDatIdentity,
    name: &str,
    own: Option<&String>,
) -> Option<String> {
    let algorithm = saved.hash_evidence.matched_algorithm.as_deref()?;
    if algorithm == crate::dat::chd_track_audit::TRACK_SHA1 || algorithm.contains("header") {
        return None;
    }
    let value = if saved.archive_member.is_none() {
        own.cloned()
    } else if let [entry] = saved.matched_entries.as_slice() {
        (entry.checksums.iter())
            .find(|(label, _)| label.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
    } else {
        None
    };
    value
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
}

/// The state of the file `saved` is about, and whether its storage could show
/// a replaced file where that is in doubt.
fn look_at(
    saved: &crate::dat::library_identity_summary::PersistedLibraryDatIdentity,
    path: &std::path::Path,
) -> (DiscFileState, bool) {
    let state = saved.file_state_for_path(path);
    let weak = matches!(state, DiscFileState::IdentityUncertain(_))
        && crate::identity_source::hashing::storage_is_weak(path);
    (state, weak)
}

/// One look at a matched file for both of its uses: its stamp (only when
/// the match may stand for a system), taken first, then its state.
struct LookOnce {
    state: (DiscFileState, bool),
    stamp: Option<FileStamp>,
}

fn look_once(
    saved: &crate::dat::library_identity_summary::PersistedLibraryDatIdentity,
    path: &std::path::Path,
    wants_stamp: bool,
) -> LookOnce {
    let stamp = if wants_stamp { file_stamp(path) } else { None };
    LookOnce {
        state: look_at(saved, path),
        stamp,
    }
}

/// One stored evidence row: archive id, catalogue id, saved facts, size,
/// recorded platform, catalogue kind, path, audit time, [`STANDS`].
type RawEvidenceRow = (
    i64,
    String,
    Vec<u8>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Vec<u8>,
    String,
    bool,
);

/// One row judged on its own: what the combining step needs.
struct JudgedRow {
    archive_id: i64,
    source_id: String,
    saved: std::sync::Arc<crate::dat::library_identity_summary::PersistedLibraryDatIdentity>,
    path: PathBuf,
    platform: Option<String>,
    ecosystem: Option<String>,
    audited_at: String,
    status: SavedDatEvidenceStatus,
    summary: Option<crate::dat::library_identity_summary::LibraryDatIdentitySummary>,
    could_be: Option<&'static str>,
    looked_once: Option<LookOnce>,
}

/// Decodes and judges one row. Reads nothing but the row, the configured
/// catalogues and its own file (through the gate).
fn judge_row(
    row: RawEvidenceRow,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    gate: &crate::bounded_paths::PathGate,
) -> Result<JudgedRow> {
    let (
        archive_id,
        source_id,
        bytes,
        size_bytes,
        platform,
        ecosystem,
        path_bytes,
        audited_at,
        stands,
    ) = row;
    let saved: std::sync::Arc<crate::dat::library_identity_summary::PersistedLibraryDatIdentity> =
        std::sync::Arc::new(serde_json::from_slice(&bytes).map_err(|error| {
            ArchiveFsError::Database(format!("stored DAT evidence is unreadable: {error}"))
        })?);
    let path = PathBuf::from(std::ffi::OsString::from_vec(path_bytes));
    // The query already excludes rows marked stale or missing.
    // One look at the file serves both the judgement and the system (it
    // used to be looked at twice).
    let could_be = VerifiedSystem::could_be(&saved, platform.as_deref());
    let mut looked_once = None;
    let (status, summary) = judge_saved_row(
        &saved,
        &SavedRowInputs {
            source_id: &source_id,
            source: catalogues.get(&source_id),
            size_bytes,
            platform: platform.as_deref(),
            marked_stale: false,
            library_missing: false,
            stands,
        },
        || {
            let (looked, at) = (saved.clone(), path.clone());
            let look = gate.ask(&path, move || look_once(&looked, &at, could_be.is_some()))?;
            let state = look.state.clone();
            looked_once = Some(look);
            Some(state)
        },
    );
    Ok(JudgedRow {
        archive_id,
        source_id,
        saved,
        path,
        platform,
        ecosystem,
        audited_at,
        status,
        summary,
        could_be,
        looked_once,
    })
}

/// Below this many rows (a small library) the rows are judged on the
/// calling thread; tests always are.
const JUDGE_IN_PARALLEL_FROM: usize = 4096;
/// The machine also runs games and media: at most half its cores, never
/// more than this, each at low priority, and one thread while a game runs.
const JUDGE_THREADS_AT_MOST: usize = 4;

/// How many rows a thread decodes and judges before it hands them on.
const PART: usize = 1024;
/// How many finished parts of each thread may wait to be taken. With the part
/// each thread works on, this bounds how many decoded rows are in memory.
const PARTS_WAITING: usize = 1;

/// Every row judged, in the stored order, without all of them being decoded at
/// once. On several threads the parts are dealt out in turn and taken in the
/// same turn, so no thread waits for the others between two parts. All of
/// `raw` was read by one query before the first row is judged: what another
/// thread saves meanwhile belongs to the next read, whole.
fn judge_in_order<'scope, 'env>(
    scope: &'scope std::thread::Scope<'scope, 'env>,
    raw: Vec<RawEvidenceRow>,
    threads: usize,
    catalogues: &'env HashMap<String, ConfiguredCatalogue>,
    gate: &'env crate::bounded_paths::PathGate,
) -> impl Iterator<Item = Result<JudgedRow>> + use<'scope, 'env> {
    let mut raw = raw.into_iter();
    let mut finished = Vec::new();
    if threads > 1 {
        let mut shares: Vec<Vec<Vec<RawEvidenceRow>>> = (0..threads).map(|_| Vec::new()).collect();
        for turn in (0..threads).cycle() {
            let part: Vec<RawEvidenceRow> = raw.by_ref().take(PART).collect();
            if part.is_empty() {
                break;
            }
            shares[turn].push(part);
        }
        for share in shares {
            let (hand_on, taken) = std::sync::mpsc::sync_channel(PARTS_WAITING);
            finished.push(taken);
            // A panic in one of them is raised again where the scope ends.
            scope.spawn(move || {
                // Low priority for this thread only (Linux: a thread's own
                // nice value); failing to lower it changes nothing.
                // SAFETY: gettid and setpriority have no preconditions.
                unsafe {
                    let me = libc::syscall(libc::SYS_gettid) as libc::id_t;
                    libc::setpriority(libc::PRIO_PROCESS, me, 10);
                }
                for part in share {
                    let judged: Vec<_> = part
                        .into_iter()
                        .map(|row| judge_row(row, catalogues, gate))
                        .collect();
                    // Nobody takes them any more: the read ended early.
                    if hand_on.send(judged).is_err() {
                        break;
                    }
                }
            });
        }
    }
    let mut turn = 0;
    let mut part = Vec::new().into_iter();
    std::iter::from_fn(move || {
        if finished.is_empty() {
            return raw.next().map(|row| judge_row(row, catalogues, gate));
        }
        loop {
            if let Some(row) = part.next() {
                return Some(row);
            }
            // The first thread without another part: the parts were dealt in
            // turn, so there is none after it either.
            part = finished[turn].recv().ok()?.into_iter();
            turn = (turn + 1) % finished.len();
        }
    })
}

/// On how many threads a library with this many rows is judged.
fn judge_threads(rows: usize) -> usize {
    let threads = (std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get) / 2)
        .min(JUDGE_THREADS_AT_MOST);
    // Never beside a game that is starting or running.
    if cfg!(test) || rows < JUDGE_IN_PARALLEL_FROM || crate::emulator_maintenance::game_running() {
        1
    } else {
        threads.max(1)
    }
}

/// The single rule for whether a saved row is current. The summary is
/// returned only for a current row: an unconfirmed one gives no evidence.
///
/// A result that would have to be checked again with a catalogue that has no
/// system waits for that catalogue instead: the check would be refused, so none
/// is planned and none is promised.
fn judge_saved_row(
    saved: &crate::dat::library_identity_summary::PersistedLibraryDatIdentity,
    row: &SavedRowInputs<'_>,
    look: impl FnOnce() -> Option<(DiscFileState, bool)>,
) -> (
    SavedDatEvidenceStatus,
    Option<crate::dat::library_identity_summary::LibraryDatIdentitySummary>,
) {
    use SavedDatEvidenceStatus as S;
    match judge_whether_current(saved, row, look) {
        (S::MissingProof | S::FileChanged | S::CatalogueChanged, _)
            if row.source.is_some_and(|source| source.needs_system) =>
        {
            (S::CatalogueUnavailable, None)
        }
        judged => judged,
    }
}

fn judge_whether_current(
    saved: &crate::dat::library_identity_summary::PersistedLibraryDatIdentity,
    row: &SavedRowInputs<'_>,
    look: impl FnOnce() -> Option<(DiscFileState, bool)>,
) -> (
    SavedDatEvidenceStatus,
    Option<crate::dat::library_identity_summary::LibraryDatIdentitySummary>,
) {
    use SavedDatEvidenceStatus as S;
    if row.library_missing {
        return (S::FileUnavailable, None);
    }
    let verified = matches!(
        saved.verification_state,
        crate::dat::library_identity_summary::DatVerificationState::VerifiedSingleMatch { .. }
    );
    let stands = verified && row.stands;
    if row.source.is_none() && !(stands && row.source_id.starts_with(KEPT_LIST)) {
        return (S::CatalogueUnavailable, None);
    }
    if saved.source.source_id != row.source_id {
        return (S::DoesNotApply, None);
    }
    // A "not in this catalogue" result from a catalogue that does not cover
    // the game's system says nothing about the game, with or without proof,
    // so there is nothing to check again.
    if !saved.carries_identity()
        && !crate::dat::identity::negative_dat_result_applies(
            &saved.source.catalogue_names,
            saved.source.ecosystem,
            row.platform,
        )
    {
        return (S::DoesNotApply, None);
    }
    let mut unconfirmed = false;
    match look() {
        Some((DiscFileState::Unchanged, _)) => {}
        Some((DiscFileState::NotRecorded, _)) => return (S::MissingProof, None),
        // Storage that did not answer says nothing for or against the file.
        None | Some((DiscFileState::Missing(_), _)) => return (S::FileUnavailable, None),
        Some((DiscFileState::IdentityUncertain(_), true)) => unconfirmed = true,
        Some((DiscFileState::Changed(_) | DiscFileState::IdentityUncertain(_), _)) => {
            return (S::FileChanged, None);
        }
    }
    if row.size_bytes.and_then(|size| u64::try_from(size).ok()) != saved.audited_hashes.size_bytes {
        return (S::FileChanged, None);
    }
    if row.marked_stale {
        return (S::CatalogueChanged, None);
    }
    // The list has another content now, or is gone: the file is the one that
    // matched, so that answer stands, by the list it came from.
    let by_older_revision = || {
        let summary = saved.reconstruct_summary(
            Some(&saved.audited_hashes),
            crate::dat::library_identity_summary::SourceFreshnessContext {
                current_source_revision: saved.source.source_revision.as_deref(),
                source_available: true,
                revision_marked_stale: false,
            },
        );
        if unconfirmed {
            (S::OlderRevisionUnconfirmed, None)
        } else {
            (S::OlderRevision, Some(summary))
        }
    };
    let Some(source) = row.source else {
        return by_older_revision();
    };
    let mut summary = saved.reconstruct_summary(
        Some(&saved.audited_hashes),
        crate::dat::library_identity_summary::SourceFreshnessContext {
            current_source_revision: source.revision.as_deref(),
            source_available: true,
            revision_marked_stale: false,
        },
    );
    source.check_saved_identity(&mut summary);
    match summary.provenance_freshness {
        DatProvenanceFreshness::Current if unconfirmed => (S::ContentUnconfirmed, None),
        DatProvenanceFreshness::Current => (S::Current, Some(summary)),
        DatProvenanceFreshness::Stale
            if stands && saved.source.catalogue_sha256.is_some() && source.sha256.is_some() =>
        {
            by_older_revision()
        }
        DatProvenanceFreshness::Stale => (S::CatalogueChanged, None),
        DatProvenanceFreshness::Unknown if saved.source.catalogue_sha256.is_none() => {
            (S::MissingProof, None)
        }
        DatProvenanceFreshness::Unknown => (S::CatalogueUnavailable, None),
    }
}

/// The saved states that only say one catalogue did not settle the game. They
/// are no answer from the system's other catalogues: such a row neither stops
/// the game being tried against the whole set nor the set's own "listed in
/// none" being saved. Every other state does both.
const UNLISTED_STATES: &str = "('no_match', 'no_usable_evidence')";

/// The rows of a game that stand by an older revision: of one of the lists in
/// ?2 (`[[id, digest], ...]`), or of one that is gone. Where a list has a match
/// (`?3`), a title the person chose is not among them: it stays theirs.
const STANDS_BY_OLDER: &str = "archive_id = ?1 \
     AND verification_state = 'verified_single_match' AND revision_marked_stale = 0 \
     AND NOT (?3 AND json_extract(CAST(facts_json AS TEXT), '$.person_choice') IS NOT NULL) \
     AND (dat_source_id LIKE 'kept-list:%' \
       OR EXISTS (SELECT 1 FROM json_each(?2) list \
            WHERE json_extract(list.value, '$[0]') = dat_source_id \
              AND json_extract(list.value, '$[1]') <> \
                json_extract(CAST(facts_json AS TEXT), '$.source.catalogue_sha256')))";

/// All the lists of a game's system have answered: what it had from older
/// revisions of them goes to the history.
fn end_older_results(
    tx: &rusqlite::Transaction<'_>,
    game: i64,
    lists: &[(String, String)],
    matched: bool,
    now: &str,
) -> Result<()> {
    let failed = |error| db_error("failed to end a result of an older revision", error);
    let lists = serde_json::json!(lists).to_string();
    let kept = tx
        .execute(
            &format!(
                "INSERT INTO library_dat_identity_history \
                 (archive_id, archive_path, dat_source_id, verification_state, completeness, \
                  audited_at, revision_marked_stale, facts_json, row_created_at, \
                  row_updated_at, replaced_at, replaced_by_state) \
                 SELECT archive_id, (SELECT absolute_path_cached FROM archives WHERE id = ?1), \
                        dat_source_id, verification_state, completeness, audited_at, \
                        revision_marked_stale, facts_json, created_at, updated_at, ?4, \
                        'answered_by_all_lists' \
                 FROM library_dat_identities WHERE {STANDS_BY_OLDER}"
            ),
            params![game, lists, matched, now],
        )
        .map_err(failed)?;
    if kept > 0 {
        tx.execute(
            &format!("DELETE FROM library_dat_identities WHERE {STANDS_BY_OLDER}"),
            params![game, lists, matched],
        )
        .map_err(failed)?;
    }
    Ok(())
}

impl Database {
    /// For each library game with saved DAT results, the catalogues they
    /// came from.
    pub fn saved_dat_result_sources(
        &self,
    ) -> Result<std::collections::HashMap<i64, std::collections::BTreeSet<String>>> {
        let mut statement = self
            .connection
            .prepare("SELECT DISTINCT archive_id, dat_source_id FROM library_dat_identities")
            .map_err(|error| db_error("failed to prepare saved DAT result list", error))?;
        let pairs = statement
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| db_error("failed to list saved DAT results", error))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| db_error("failed to read saved DAT result list", error))?;
        let mut sources: std::collections::HashMap<i64, std::collections::BTreeSet<String>> =
            Default::default();
        for (archive_id, source_id) in pairs {
            sources.entry(archive_id).or_default().insert(source_id);
        }
        Ok(sources)
    }

    /// The games and catalogues whose saved, unmarked match was found in
    /// other content than the catalogue has now: it stands by that revision.
    /// Without a title the person chose from a list in use: its own list
    /// checks that again and keeps the choice.
    pub(crate) fn verified_by_other_content(
        &self,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
    ) -> Result<std::collections::HashSet<(i64, String)>> {
        let failed = |error| db_error("failed to read results of older revisions", error);
        let mut statement = self
            .connection
            .prepare(
                "SELECT archive_id, dat_source_id, \
                   json_extract(CAST(facts_json AS TEXT), '$.source.catalogue_sha256'), \
                   json_extract(CAST(facts_json AS TEXT), '$.person_choice') IS NOT NULL \
                 FROM library_dat_identities \
                 WHERE verification_state = 'verified_single_match' \
                   AND revision_marked_stale = 0",
            )
            .map_err(failed)?;
        let mut rows = statement.query([]).map_err(failed)?;
        let mut older = std::collections::HashSet::new();
        while let Some(row) = rows.next().map_err(failed)? {
            let (game, source): (i64, String) =
                (row.get(0).map_err(failed)?, row.get(1).map_err(failed)?);
            let then: Option<String> = row.get(2).map_err(failed)?;
            let chosen: bool = row.get(3).map_err(failed)?;
            let now = catalogues
                .get(&source)
                .and_then(|list| list.sha256.as_ref());
            if source.starts_with(KEPT_LIST)
                || (!chosen && now.is_some() && then.is_some() && now != then.as_ref())
            {
                older.insert((game, source));
            }
        }
        Ok(older)
    }

    /// Ends what these games still had from older revisions, where this list,
    /// the only one of their system, now has its own answer saved.
    pub(crate) fn end_older_results_answered_by(
        &mut self,
        source_id: &str,
        sha256: &str,
        games: &[i64],
    ) -> Result<()> {
        let now = now_utc_string();
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| db_error("failed to start ending older results", error))?;
        for game in games {
            let answer: Option<String> = tx
                .query_row(
                    "SELECT verification_state FROM library_dat_identities \
                     WHERE archive_id = ?1 AND dat_source_id = ?2 \
                       AND json_extract(CAST(facts_json AS TEXT), \
                             '$.source.catalogue_sha256') = ?3",
                    params![game, source_id, sha256],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|error| db_error("failed to look for the new answer", error))?;
            if let Some(answer) = answer {
                let matched = answer != "no_match";
                end_older_results(&tx, *game, &[], matched, &now)?;
            }
        }
        tx.commit()
            .map_err(|error| db_error("failed to end older results", error))
    }

    /// A check was cut off after it had saved a game's new match, before the
    /// result under an id of its own was ended: ends that now. The game has a
    /// later match by a list as it is (`now`: digest by id), so it stays
    /// verified. A title the person chose stays theirs.
    pub(crate) fn end_kept_results_matched_since(
        &mut self,
        now: &HashMap<&str, &str>,
    ) -> Result<usize> {
        let failed = |error| db_error("failed to look for results already answered", error);
        let found: Vec<(i64, String, Option<String>)> = self
            .connection
            .prepare(
                "SELECT d.archive_id, r.dat_source_id, \
                   json_extract(CAST(r.facts_json AS TEXT), '$.source.catalogue_sha256') \
                 FROM library_dat_identities d JOIN library_dat_identities r \
                   ON r.archive_id = d.archive_id AND r.id <> d.id \
                 WHERE d.dat_source_id LIKE 'kept-list:%' AND d.revision_marked_stale = 0 \
                   AND d.verification_state = 'verified_single_match' \
                   AND r.revision_marked_stale = 0 \
                   AND r.verification_state = 'verified_single_match' \
                   AND r.audited_at > d.updated_at",
            )
            .map_err(failed)?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .and_then(Iterator::collect)
            .map_err(failed)?;
        let games: std::collections::BTreeSet<i64> = found
            .iter()
            .filter(|(_, list, sha256)| {
                sha256.is_some() && now.get(list.as_str()).copied() == sha256.as_deref()
            })
            .map(|(game, ..)| *game)
            .collect();
        if games.is_empty() {
            return Ok(0);
        }
        let at = now_utc_string();
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(failed)?;
        for game in &games {
            end_older_results(&tx, *game, &[], true, &at)?;
        }
        tx.commit().map_err(failed)?;
        Ok(games.len())
    }

    /// The games and catalogues whose saved result is one of
    /// [`UNLISTED_STATES`].
    pub fn saved_dat_unlisted_sources(&self) -> Result<std::collections::HashSet<(i64, String)>> {
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT DISTINCT archive_id, dat_source_id FROM library_dat_identities \
                 WHERE verification_state IN {UNLISTED_STATES}"
            ))
            .map_err(|error| db_error("failed to prepare unlisted DAT result list", error))?;
        statement
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| db_error("failed to list unlisted DAT results", error))?
            .collect::<std::result::Result<_, _>>()
            .map_err(|error| db_error("failed to read unlisted DAT result list", error))
    }

    /// Of [`Self::saved_dat_unlisted_sources`], the X68000 results saved
    /// before raw disks were compared with DIM images, with the digest of the
    /// catalogue they are about: `(game, catalogue, digest)`.
    pub(crate) fn unlisted_before_raw_disks_as_dim(
        &self,
    ) -> Result<std::collections::HashSet<(i64, String, String)>> {
        let platforms: Vec<String> = self
            .connection
            .prepare("SELECT DISTINCT platform FROM platform_assignments WHERE is_current = 1")
            .and_then(|mut statement| statement.query_map([], |row| row.get(0))?.collect())
            .map_err(|error| db_error("failed to list the library's systems", error))?;
        let mut found = std::collections::HashSet::new();
        for platform in platforms
            .iter()
            .filter(|platform| crate::dat::dim_contents::is_x68000(Some(platform)))
        {
            let rows: Vec<(i64, String, Option<String>)> = self
                .connection
                .prepare(&format!(
                    "SELECT d.archive_id, d.dat_source_id, \
                            json_extract(CAST(d.facts_json AS TEXT), '$.source.catalogue_sha256') \
                     FROM library_dat_identities d JOIN platform_assignments p \
                       ON p.archive_id = d.archive_id AND p.is_current = 1 \
                     WHERE p.platform = ?1 AND d.verification_state IN {UNLISTED_STATES} \
                     AND json_extract(CAST(d.facts_json AS TEXT), '$.raw_disks_as_dim') IS NOT 1"
                ))
                .and_then(|mut statement| {
                    statement
                        .query_map([platform], |row| {
                            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                        })?
                        .collect()
                })
                .map_err(|error| db_error("failed to read older X68000 results", error))?;
            found.extend(
                rows.into_iter()
                    .filter_map(|(game, catalogue, sha)| Some((game, catalogue, sha?))),
            );
        }
        Ok(found)
    }

    /// Every saved DAT row with why it is or is not current. Reads saved rows
    /// and file metadata only: no audit, matching or content hashing.
    pub fn saved_dat_evidence_status(
        &self,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
    ) -> Result<Vec<SavedDatEvidenceRow>> {
        self.saved_dat_evidence_status_where(catalogues, None, None)
    }

    /// [`Self::saved_dat_evidence_status`] that fails once `stop` is raised.
    pub(crate) fn saved_dat_evidence_status_unless_stopped(
        &self,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
        stop: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<SavedDatEvidenceRow>> {
        self.saved_dat_evidence_status_where(catalogues, None, stop)
    }

    /// [`Self::saved_dat_evidence_status`] for one library game only.
    pub fn saved_dat_evidence_status_for(
        &self,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
        archive_id: i64,
    ) -> Result<Vec<SavedDatEvidenceRow>> {
        self.saved_dat_evidence_status_where(catalogues, Some(archive_id), None)
    }

    /// The games with a saved verified result, whether or not it still holds.
    pub(crate) fn games_saved_as_verified(&self) -> Result<Vec<i64>> {
        let failed = |error| db_error("failed to read the verified games", error);
        let mut statement = self
            .connection
            .prepare(
                "SELECT DISTINCT archive_id FROM library_dat_identities \
                 WHERE verification_state = 'verified_single_match' AND revision_marked_stale = 0",
            )
            .map_err(failed)?;
        let rows = statement.query_map([], |row| row.get(0)).map_err(failed)?;
        rows.collect::<std::result::Result<_, _>>().map_err(failed)
    }

    fn saved_dat_evidence_status_where(
        &self,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
        archive_id: Option<i64>,
        stop: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<SavedDatEvidenceRow>> {
        // One game is an indexed lookup. `WHERE ?1 IS NULL OR d.archive_id = ?1`
        // cannot use the index, so every game used to scan the whole table.
        let filter = if archive_id.is_some() {
            "WHERE d.archive_id = ?1"
        } else {
            ""
        };
        let sql = format!(
            "SELECT d.archive_id, d.dat_source_id, d.facts_json, a.size_bytes, p.platform, a.absolute_path_cached, \
             d.revision_marked_stale, a.last_verified_missing_at IS NOT NULL, d.verification_state, d.audited_at, {STANDS} \
             FROM library_dat_identities d JOIN archives a ON a.id = d.archive_id \
             LEFT JOIN platform_assignments p ON p.archive_id = a.id AND p.is_current = 1 \
             {filter} ORDER BY d.dat_source_id, d.archive_id"
        );
        let mut statement = self
            .connection
            .prepare(&sql)
            .map_err(|error| db_error("failed to prepare saved DAT evidence status", error))?;
        let mut rows = match archive_id {
            Some(id) => statement.query([id]),
            None => statement.query([]),
        }
        .map_err(|error| db_error("failed to query saved DAT evidence status", error))?;
        let mut result = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(|error| db_error("failed to read saved DAT evidence status", error))?
        {
            crate::dat::reaudit::note_progress();
            if stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Relaxed)) {
                return Err(ArchiveFsError::Database(
                    crate::dat::reaudit::PLANNING_STOPPED.into(),
                ));
            }
            let read = |error| db_error("failed to read saved DAT evidence status", error);
            let archive_id: i64 = row.get(0).map_err(read)?;
            let dat_source_id: String = row.get(1).map_err(read)?;
            let bytes: Vec<u8> = row.get(2).map_err(read)?;
            let size_bytes: Option<i64> = row.get(3).map_err(read)?;
            let platform: Option<String> = row.get(4).map_err(read)?;
            let path_bytes: Vec<u8> = row.get(5).map_err(read)?;
            let marked_stale: bool = row.get(6).map_err(read)?;
            let library_missing: bool = row.get(7).map_err(read)?;
            let saved_verdict: String = row.get(8).map_err(read)?;
            let audited_at: String = row.get(9).map_err(read)?;
            let saved: crate::dat::library_identity_summary::PersistedLibraryDatIdentity =
                serde_json::from_slice(&bytes).map_err(|error| {
                    ArchiveFsError::Database(format!("stored DAT evidence is unreadable: {error}"))
                })?;
            let path = PathBuf::from(std::ffi::OsString::from_vec(path_bytes));
            let stands: bool = row.get(10).map_err(read)?;
            let (status, _) = judge_saved_row(
                &saved,
                &SavedRowInputs {
                    source_id: &dat_source_id,
                    source: catalogues.get(&dat_source_id),
                    size_bytes,
                    platform: platform.as_deref(),
                    marked_stale,
                    library_missing,
                    stands,
                },
                || Some(look_at(&saved, &path)),
            );
            let about_its_system = saved.carries_identity()
                || crate::dat::identity::negative_dat_result_applies(
                    &saved.source.catalogue_names,
                    saved.source.ecosystem,
                    platform.as_deref(),
                );
            result.push(SavedDatEvidenceRow {
                about_its_system,
                person_chose: saved.person_choice.is_some(),
                archive_id,
                dat_source_id,
                path,
                platform,
                size_bytes: size_bytes.and_then(|size| u64::try_from(size).ok()),
                saved_verdict,
                audited_at,
                status,
            });
        }
        Ok(result)
    }

    /// Uses configured local/managed content identities plus the ordinary item
    /// freshness rules. No audit, matching or ROM hashing is performed.
    pub fn current_library_dat_evidence(
        &self,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
    ) -> Result<CurrentLibraryDatEvidence> {
        self.current_library_dat_evidence_within(catalogues, &Default::default())
    }

    /// The same, looking at files through `gate`: one on storage that does not
    /// answer in time has no current evidence for now.
    pub fn current_library_dat_evidence_within(
        &self,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
        gate: &crate::bounded_paths::PathGate,
    ) -> Result<CurrentLibraryDatEvidence> {
        self.current_dat_evidence_of(None, catalogues, gate)
    }

    /// The same evidence, for these games only: what the whole read says about
    /// each of them, without reading or looking at any other game.
    pub fn current_dat_evidence_of_games(
        &self,
        archive_ids: &[i64],
        catalogues: &HashMap<String, ConfiguredCatalogue>,
        gate: &crate::bounded_paths::PathGate,
    ) -> Result<CurrentLibraryDatEvidence> {
        self.current_dat_evidence_of(Some(archive_ids), catalogues, gate)
    }

    fn current_dat_evidence_of(
        &self,
        only: Option<&[i64]>,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
        gate: &crate::bounded_paths::PathGate,
    ) -> Result<CurrentLibraryDatEvidence> {
        let mut result = CurrentLibraryDatEvidence::default();
        let mut conflicting_hashes = std::collections::HashSet::new();
        let mut conflicting_current = std::collections::HashSet::new();
        let mut conflicting_content = std::collections::HashSet::new();
        let mut conflicting_content_sha256 = std::collections::HashSet::new();
        let mut system_unsettled = std::collections::HashSet::new();
        let mut unconfirmed: HashMap<i64, (PathBuf, Vec<(String, _)>)> = HashMap::new();
        let these = match only {
            Some(_) => " AND d.archive_id IN (SELECT value FROM json_each(?1))",
            None => "",
        };
        let asked: Vec<String> = only.map(|ids| format!("{ids:?}")).into_iter().collect();
        let mut statement = self.connection.prepare(&format!(
            "SELECT d.archive_id, d.dat_source_id, d.facts_json, a.size_bytes, p.platform, d.dat_ecosystem, a.absolute_path_cached, d.audited_at, {STANDS} \
             FROM library_dat_identities d JOIN archives a ON a.id = d.archive_id \
             LEFT JOIN platform_assignments p ON p.archive_id = a.id AND p.is_current = 1 \
             WHERE d.revision_marked_stale = 0 AND a.last_verified_missing_at IS NULL{these}",
        )).map_err(|error| db_error("failed to prepare current DAT evidence", error))?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(&asked), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Vec<u8>>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, bool>(8)?,
                ))
            })
            .map_err(|error| db_error("failed to query current DAT evidence", error))?;
        let mut raw = Vec::new();
        let mut results = HashMap::new();
        for row in rows {
            let row =
                row.map_err(|error| db_error("failed to read current DAT evidence", error))?;
            // A row of a catalogue that is not configured can never count,
            // so it is skipped unread: one unreadable row of a removed
            // catalogue must not take the whole library's evidence with it.
            if catalogues.contains_key(&row.1) || row.1.starts_with(KEPT_LIST) {
                *results.entry(row.0).or_insert(0_usize) += 1;
                raw.push(row);
            }
        }
        // Each row is judged on its own (decoded, its file looked at once
        // through the gate), on several threads for a large library; the
        // rows are then taken in the stored order, so the result is the
        // same either way. Never all decoded at once: that was the most
        // memory the start ever took.
        let threads = judge_threads(raw.len());
        std::thread::scope(|scope| -> Result<()> {
            // A match by a list in use takes the place of one by an older
            // revision of another list, so the latter comes last.
            let mut judged = judge_in_order(scope, raw, threads, catalogues, gate);
            let mut older = Vec::new();
            let mut matched_now = std::collections::HashSet::new();
            loop {
                let row = match judged.next().transpose()? {
                    Some(row)
                        if row.status == SavedDatEvidenceStatus::OlderRevision
                            && results.get(&row.archive_id).is_some_and(|many| *many > 1) =>
                    {
                        older.push(row);
                        continue;
                    }
                    Some(row) => row,
                    None => match older.pop() {
                        Some(row) if matched_now.contains(&row.archive_id) => continue,
                        Some(row) => row,
                        None => break,
                    },
                };
                let JudgedRow {
                    archive_id,
                    source_id,
                    saved,
                    path,
                    platform,
                    ecosystem,
                    audited_at,
                    status,
                    summary,
                    could_be,
                    looked_once,
                } = row;
                if status.counts_unconfirmed() {
                    unconfirmed
                        .entry(archive_id)
                        .or_insert_with(|| (path, Vec::new()))
                        .1
                        .push((audited_at, saved));
                    continue;
                }
                let Some(summary) = summary.filter(|_| status.counts()) else {
                    continue;
                };
                let state = match summary.verification_state {
                    DatVerificationState::VerifiedSingleMatch { .. } => LibraryDatState::Verified,
                    DatVerificationState::Probable => LibraryDatState::Probable,
                    DatVerificationState::Conflicting { detail } => {
                        crate::database::disagreement_state(&detail)
                    }
                    DatVerificationState::AmbiguousMultipleCandidates { .. } => {
                        LibraryDatState::Ambiguous
                    }
                    DatVerificationState::NoMatch => LibraryDatState::NoMatch,
                    _ => continue,
                };
                if !conflicting_current.contains(&archive_id) {
                    match result.current_hashes.get(&archive_id) {
                        None => {
                            result
                                .current_hashes
                                .insert(archive_id, saved.audited_hashes.clone());
                        }
                        Some(existing) if *existing != saved.audited_hashes => {
                            result.current_hashes.remove(&archive_id);
                            conflicting_current.insert(archive_id);
                        }
                        _ => {}
                    }
                }
                result
                    .states
                    .entry(archive_id)
                    .and_modify(|current| *current = (*current).min(state))
                    .or_insert(state);
                // Any ambiguous or other-system answer leaves the system unsettled.
                let recorded = platform
                    .as_deref()
                    .and_then(crate::canonical_platform_for_alias);
                if matches!(
                    state,
                    LibraryDatState::Ambiguous
                        | LibraryDatState::KnownBadDump
                        | LibraryDatState::PartOfDisc
                ) || (state != LibraryDatState::NoMatch
                    && !recorded.is_some_and(|platform| names_system(&saved, platform)))
                {
                    system_unsettled.insert(archive_id);
                } else if state == LibraryDatState::Verified
                    && let (Some(platform), Some(look)) = (could_be, &looked_once)
                    && let Some(system) = VerifiedSystem::from_look(platform, look)
                {
                    result.verified_systems.insert(archive_id, system);
                }
                if state == LibraryDatState::Verified {
                    if status == SavedDatEvidenceStatus::Current {
                        matched_now.insert(archive_id);
                    }
                    if let Some(made_for) = crate::dat::catalogue_recognition::package_made_for(
                        platform.as_deref(),
                        saved.source.catalogue_names.iter().map(String::as_str),
                    ) {
                        result.made_for.insert(archive_id, made_for);
                    }
                    let label = ecosystem
                        .and_then(|text| {
                            serde_json::from_value::<crate::dat::model::DatEcosystem>(text.into())
                                .ok()
                        })
                        .map(crate::dat::model::DatEcosystem::label);
                    result
                        .exact
                        .entry(archive_id)
                        .and_modify(|current| {
                            if *current != label {
                                *current = None;
                            }
                        })
                        .or_insert(label);
                    // Only a match that names one entry says which release it is; a
                    // short code names none.
                    if let [entry] = saved.matched_entries.as_slice()
                        && !names_games_by_short_code(saved.source.ecosystem)
                    {
                        let entry = crate::editions::VerifiedEntry {
                            source_id: source_id.clone(),
                            game_name: entry.game_name.clone(),
                            rom_name: entry.rom_name.clone(),
                            sha1: saved.audited_hashes.sha1.clone(),
                        };
                        result
                            .exact_entries
                            .entry(archive_id)
                            .or_default()
                            .push(entry);
                    }
                    if let Some(sha256) = verified_content_sha256(&saved) {
                        let kept = result
                            .content_sha256
                            .entry(archive_id)
                            .or_insert_with(|| sha256.clone());
                        if *kept != sha256 {
                            conflicting_content_sha256.insert(archive_id);
                        }
                    }
                    if let Some(sha1) = verified_content_sha1(&saved) {
                        let kept = result
                            .content_sha1
                            .entry(archive_id)
                            .or_insert_with(|| sha1.clone());
                        if *kept != sha1 {
                            conflicting_content.insert(archive_id);
                        }
                    }
                    let hashes = &saved.audited_hashes;
                    match result.exact_hashes.get(&archive_id) {
                        None if !conflicting_hashes.contains(&archive_id) => {
                            result.exact_hashes.insert(archive_id, hashes.clone());
                        }
                        Some(existing) if existing != hashes => {
                            result.exact_hashes.remove(&archive_id);
                            conflicting_hashes.insert(archive_id);
                        }
                        _ => {}
                    }
                }
            }
            Ok(())
        })?;
        result
            .content_sha1
            .retain(|id, _| !conflicting_content.contains(id));
        result
            .content_sha256
            .retain(|id, _| !conflicting_content_sha256.contains(id));
        result
            .verified_systems
            .retain(|id, _| !system_unsettled.contains(id) && !conflicting_hashes.contains(id));
        result.weak_storage = unconfirmed
            .into_iter()
            .filter(|(id, _)| !result.states.contains_key(id))
            .filter_map(|(id, (path, rows))| {
                let at = path.clone();
                let found = gate.ask(&path, move || weak_storage_match(&at, &rows));
                Some((id, found.flatten()?))
            })
            .collect();
        Ok(result)
    }
}

/// Why the latest re-check of one saved row saved nothing. An explanation
/// only: never evidence, and never read by anything that decides identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatRecheckAttempt {
    pub archive_id: i64,
    pub dat_source_id: String,
    pub path: PathBuf,
    pub attempted_at: String,
    pub reason: String,
    pub catalogue_sha256: Option<String>,
}

impl Database {
    /// Records, in one transaction, why a re-check saved nothing for each
    /// row. Nothing is written for a row that is no longer in the library at
    /// that path, or for which this very check saved a proof-bearing result.
    pub fn record_dat_recheck_attempts(
        &mut self,
        dat_source_id: &str,
        catalogue_sha256: Option<&str>,
        notes: &[(i64, PathBuf, String)],
    ) -> Result<()> {
        if notes.is_empty() {
            return Ok(());
        }
        let now = now_utc_string();
        use crate::dat::dim_contents::{PLATFORM, answer_digest};
        let saved_under =
            |row: &crate::dat::library_identity_summary::PersistedLibraryDatIdentity| {
                let sha = row.source.catalogue_sha256.clone()?;
                Some(if row.raw_disks_as_dim {
                    answer_digest(PLATFORM, &sha)
                } else {
                    sha
                })
            };
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| db_error("failed to start DAT re-check note transaction", error))?;
        for (archive_id, path, reason) in notes {
            // A check that did save a proof-bearing row against these very
            // catalogue bytes (a probable match, say) saved something: the
            // row itself is the record, and a note would contradict it.
            let saved_by_this_check =
                library_dat_identity_for_item_conn(&tx, *archive_id, dat_source_id)?.is_some_and(
                    |row| {
                        (row.audit_file.is_some() || !row.disc_members.is_empty())
                            && catalogue_sha256.is_some()
                            && saved_under(&row).as_deref() == catalogue_sha256
                    },
                );
            if saved_by_this_check {
                continue;
            }
            // Only for the library row the check was about: the same id at
            // the same path. A plan made before the row moved or was
            // forgotten writes nothing.
            tx.execute(
                "INSERT INTO dat_recheck_attempts \
                 (archive_id, dat_source_id, archive_path, attempted_at, reason, catalogue_sha256) \
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6 \
                 WHERE EXISTS (SELECT 1 FROM archives a \
                               WHERE a.id = ?1 AND a.absolute_path_cached = ?3) \
                 ON CONFLICT(archive_id, dat_source_id) DO UPDATE SET \
                  archive_path = excluded.archive_path, attempted_at = excluded.attempted_at, \
                  reason = excluded.reason, catalogue_sha256 = excluded.catalogue_sha256",
                params![
                    archive_id,
                    dat_source_id,
                    path.as_os_str().as_bytes(),
                    now,
                    reason,
                    catalogue_sha256
                ],
            )
            .map_err(|error| db_error("failed to record a DAT re-check note", error))?;
        }
        tx.commit()
            .map_err(|error| db_error("failed to commit DAT re-check notes", error))
    }

    /// Puts back what the note `reason` replaced: `earlier`, or no note. A
    /// note that says something else by now stays.
    pub(crate) fn take_back_dat_recheck_attempt(
        &mut self,
        archive_id: i64,
        dat_source_id: &str,
        reason: &str,
        earlier: Option<&DatRecheckAttempt>,
    ) -> Result<()> {
        let ours = "archive_id = ?1 AND dat_source_id = ?2 AND reason = ?3";
        let done = match earlier {
            None => self.connection.execute(
                &format!("DELETE FROM dat_recheck_attempts WHERE {ours}"),
                params![archive_id, dat_source_id, reason],
            ),
            Some(earlier) => self.connection.execute(
                &format!(
                    "UPDATE dat_recheck_attempts SET archive_path = ?4, attempted_at = ?5, \
                     reason = ?6, catalogue_sha256 = ?7 WHERE {ours}"
                ),
                params![
                    archive_id,
                    dat_source_id,
                    reason,
                    earlier.path.as_os_str().as_bytes(),
                    earlier.attempted_at,
                    earlier.reason,
                    earlier.catalogue_sha256
                ],
            ),
        };
        done.map(|_| ())
            .map_err(|error| db_error("failed to take back a DAT re-check note", error))
    }

    /// What the library's own results say about each system, for ordering
    /// the automatic identification by what it is likely to name: per
    /// system, `(games with a verified catalogue result, games checked)`.
    /// A game counts as checked when it has any saved catalogue result, or a
    /// re-check note that is not a read failure (a read that took too long
    /// or could not open the file says nothing about the catalogue).
    pub fn identification_yield_by_system(&self) -> Result<Vec<(String, u64, u64)>> {
        let mut statement = self
            .connection
            .prepare(
                "WITH per AS ( \
                   SELECT archive_id, MAX(verification_state = 'verified_single_match') AS v \
                     FROM library_dat_identities GROUP BY archive_id \
                   UNION ALL \
                   SELECT archive_id, 0 FROM dat_recheck_attempts \
                    WHERE reason NOT LIKE 'Could not read content%' \
                    GROUP BY archive_id \
                 ), games AS (SELECT archive_id, MAX(v) AS v FROM per GROUP BY archive_id) \
                 SELECT p.platform, SUM(g.v), COUNT(*) FROM games g \
                   JOIN platform_assignments p ON p.archive_id = g.archive_id AND p.is_current = 1 \
                  GROUP BY p.platform",
            )
            .map_err(|error| db_error("failed to prepare the identification yield", error))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?.max(0) as u64,
                    row.get::<_, i64>(2)?.max(0) as u64,
                ))
            })
            .map_err(|error| db_error("failed to read the identification yield", error))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| db_error("failed to read the identification yield", error))
    }

    /// Every recorded reason a re-check saved nothing. A note is returned only
    /// while the library row it names still has the path it had then.
    pub fn dat_recheck_attempts(&self) -> Result<Vec<DatRecheckAttempt>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT n.archive_id, n.dat_source_id, n.archive_path, n.attempted_at, n.reason, n.catalogue_sha256 \
                 FROM dat_recheck_attempts n JOIN archives a \
                   ON a.id = n.archive_id AND a.absolute_path_cached = n.archive_path \
                 ORDER BY n.dat_source_id, n.archive_id",
            )
            .map_err(|error| db_error("failed to prepare DAT re-check notes", error))?;
        let rows = statement
            .query_map([], |row| {
                Ok(DatRecheckAttempt {
                    archive_id: row.get(0)?,
                    dat_source_id: row.get(1)?,
                    path: PathBuf::from(std::ffi::OsString::from_vec(row.get::<_, Vec<u8>>(2)?)),
                    attempted_at: row.get(3)?,
                    reason: row.get(4)?,
                    catalogue_sha256: row.get(5)?,
                })
            })
            .map_err(|error| db_error("failed to query DAT re-check notes", error))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| db_error("failed to read DAT re-check notes", error))
    }

    /// A mark of everything saved about the game's catalogue checks (and the
    /// system it is checked as). It differs when any of that changed, so a page
    /// can tell which of its games were checked since it last looked.
    pub fn dat_evidence_mark(&self, archive_id: i64) -> Result<u64> {
        evidence_mark(&mut self.evidence_mark_query()?, archive_id)
    }

    /// [`Self::dat_evidence_mark`] and [`Self::dat_name_decision`] for a run
    /// over many games: the same answers, each read when it is asked for, with
    /// the two queries prepared once. Preparing them took longer than running
    /// them.
    pub(crate) fn saved_check_queries(&self) -> Result<SavedCheckQueries<'_>> {
        Ok(SavedCheckQueries {
            mark: self.evidence_mark_query()?,
            names: self.name_rows_query()?,
        })
    }

    /// Every saved row about one game's checks, in a fixed order.
    fn evidence_mark_query(&self) -> Result<rusqlite::Statement<'_>> {
        self.connection
            .prepare(
                "SELECT 'result' AS part, dat_source_id AS source, verification_state, \
                        audited_at, updated_at, CAST(revision_marked_stale AS TEXT) \
                 FROM library_dat_identities WHERE archive_id = ?1 \
                 UNION ALL \
                 SELECT 'note', dat_source_id, attempted_at, reason, catalogue_sha256, NULL \
                 FROM dat_recheck_attempts WHERE archive_id = ?1 \
                 UNION ALL \
                 SELECT 'unlisted', set_sha256, checked_at, NULL, NULL, NULL \
                 FROM dat_catalogue_set_no_matches WHERE archive_id = ?1 \
                 UNION ALL \
                 SELECT 'system', platform, NULL, NULL, NULL, NULL \
                 FROM platform_assignments WHERE archive_id = ?1 AND is_current = 1 \
                 ORDER BY part, source",
            )
            .map_err(|error| db_error("failed to prepare what is saved about a check", error))
    }

    /// [`Self::dat_evidence_mark`] of the library games at `paths`.
    pub fn dat_evidence_marks(&self, paths: &[PathBuf]) -> Result<HashMap<PathBuf, u64>> {
        self.with_path_lookup(|| {
            let mut query = self.evidence_mark_query()?;
            let mut marks = HashMap::with_capacity(paths.len());
            for path in paths {
                if let Some(id) = self.find_archive_id_by_absolute_path(path)? {
                    marks.insert(path.clone(), evidence_mark(&mut query, id)?);
                }
            }
            Ok(marks)
        })?
    }

    /// How many replaced evidence rows are kept for the record.
    pub fn replaced_dat_evidence_count(&self) -> Result<u64> {
        self.connection
            .query_row(
                "SELECT COUNT(*) FROM library_dat_identity_history",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count.max(0) as u64)
            .map_err(|error| db_error("failed to count replaced DAT evidence", error))
    }
}

/// One saved row reduced to what the rename name rule needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedDatNameRow {
    pub dat_source_id: String,
    pub status: SavedDatEvidenceStatus,
    /// The saved verdict column (`verified_single_match`, `no_match`, ...).
    pub saved_verdict: String,
    pub canonical_rom_name: Option<String>,
    pub canonical_dat_name: Option<String>,
    /// The match was made through one member of an outer archive.
    pub through_archive_member: bool,
    /// The kind of catalogue that made the match. A MAME software list names
    /// games by short codes ("barb2"), never by file names, so it verifies a
    /// file but never names it.
    pub ecosystem: Option<crate::dat::model::DatEcosystem>,
    /// The title is a person's choice among entries for the same bytes.
    pub person_choice: bool,
    /// The file is a disc's sheet: the disc is named, not one of its files.
    pub loose_disc: bool,
    /// How authoritative the catalogue's names are
    /// ([`crate::dat::release_names::naming_rank`]).
    pub rank: u8,
    /// Matched by SHA-1 or SHA-256.
    pub exact: bool,
    /// The catalogue lists a file of the same kind (extension) as this one.
    pub same_kind: bool,
    /// What the file is called now, without its extension.
    pub file_stem: Option<String>,
    /// Whose names the person wants for this game's system.
    pub names_by: crate::dat::naming_preference::NamesBy,
    /// What other catalogues that matched the same contents call it.
    pub also_listed_as: Vec<crate::dat::library_identity_summary::CatalogueListing>,
}

/// What other catalogues call the contents of one saved match, and the very
/// read it is about.
pub(crate) struct OtherCatalogueNames {
    pub archive_id: i64,
    pub source_id: String,
    pub name: Option<String>,
    pub hashes: crate::dat::library_identity_summary::LibraryItemHashes,
    pub listed: Vec<crate::dat::library_identity_summary::CatalogueListing>,
}

/// The one rule: a catalogue of this kind (a MAME software list) names games by
/// short codes, so a match from it verifies a file but gives no title and no
/// file name. Arcade catalogues are different: there the short name is right.
#[must_use]
pub fn names_games_by_short_code(ecosystem: Option<crate::dat::model::DatEcosystem>) -> bool {
    ecosystem == Some(crate::dat::model::DatEcosystem::MAMESoftwareList)
}

/// Said when only a MAME software list verified the file.
pub const SOFTWARE_LIST_NAMES_NO_FILE: &str = "the catalogue that verified this game (a MAME software list) names games by short codes, not by file names, so your file name is kept; you can still choose a name yourself";

/// Whether a library item has one verified catalogue name that a rename may
/// use. Only current, unique, single-match evidence qualifies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifiedDatName {
    /// No saved check names this item.
    None,
    /// A trustworthy name: the DAT `<rom>` name (with its own extension).
    Usable {
        rom_name: String,
        game_name: String,
        dat_source_id: String,
        /// The name belongs to a file inside this archive, not the archive.
        through_archive_member: bool,
    },
    /// Saved evidence exists but must not be used; the text says why.
    NotUsable(String),
}

fn status_reason(status: SavedDatEvidenceStatus) -> &'static str {
    use SavedDatEvidenceStatus as S;
    match status {
        S::Current => "the saved check is current",
        S::MissingProof => {
            "the saved check is from before checks were recorded in full; check the game again"
        }
        S::FileChanged => "the file has changed since it was checked; check the game again",
        S::ContentUnconfirmed => {
            "its storage cannot confirm that the file is unchanged since it was checked; check the game again"
        }
        S::FileUnavailable => "the file is missing or unreadable",
        S::CatalogueChanged => {
            "the catalogue has changed since the game was checked; check the game again"
        }
        S::CatalogueUnavailable => {
            "the catalogue that checked this game is not available now, or has no system"
        }
        S::DoesNotApply => "the saved check does not apply to this game",
        S::OlderRevision | S::OlderRevisionUnconfirmed => {
            "verified by an earlier revision of its catalogue; it is checked again with the one in use now"
        }
    }
}

/// The catalogues' one name for a library item, and how sure it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatName {
    /// The new file name without its extension.
    pub stem: String,
    pub rom_name: String,
    pub game_name: String,
    pub dat_source_id: String,
    pub through_archive_member: bool,
    /// The person's choice of names could not be followed: which list named
    /// the game instead.
    pub note: Option<String>,
    /// The name is another catalogue's, recorded with the saved match.
    pub recorded_from: Option<RecordedFrom>,
}

/// Where a name comes from that was recorded beside a saved match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedFrom {
    pub catalogue: String,
    /// The name the saved match itself gives.
    pub saved_stem: String,
}

/// What the saved checks say about one item's name: the single rule for every
/// place that offers a rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatNameDecision {
    /// No saved check names this item.
    None,
    Proved(DatName),
    /// Its storage cannot show that the file is unchanged since the check.
    Recheck(DatName),
    /// The person has to choose; the text says why.
    Open(String),
    /// Saved evidence exists but is not current; the text says why.
    NotUsable(String),
}

/// The single rule for a verified rename name, on already-judged rows. Every
/// catalogue whose check still counts has a say, also when only the storage
/// keeps it from being proved; [`crate::dat::release_names::one_name`] says
/// which of their names is used. A list that names games by short codes has no
/// say at all, not even as the title a person chose.
pub fn decide_dat_name(rows: &[SavedDatNameRow]) -> DatNameDecision {
    use SavedDatEvidenceStatus as S;
    let (short, naming): (Vec<_>, Vec<_>) = rows
        .iter()
        .cloned()
        .partition(|row| names_games_by_short_code(row.ecosystem));
    let decision = decide_among_naming_lists(&naming);
    if decision != DatNameDecision::None {
        return decision;
    }
    // No other list knows the file: say what the short-code list did.
    let counted = |verdict: &str| {
        short.iter().any(|row| {
            matches!(row.status, S::Current | S::ContentUnconfirmed) && row.saved_verdict == verdict
        })
    };
    if counted("verified_single_match") {
        DatNameDecision::NotUsable(SOFTWARE_LIST_NAMES_NO_FILE.into())
    } else if counted("ambiguous_multiple_candidates") || counted("conflicting") {
        DatNameDecision::NotUsable(MORE_THAN_ONE_MATCH.into())
    } else {
        DatNameDecision::None
    }
}

const MORE_THAN_ONE_MATCH: &str = "a catalogue check found more than one possible match";

fn decide_among_naming_lists(rows: &[SavedDatNameRow]) -> DatNameDecision {
    use crate::dat::release_names::{NoOneName, VerifiedAs, file_stem_for, one_name};
    use DatNameDecision as D;
    use SavedDatEvidenceStatus as S;
    let counts = |row: &&SavedDatNameRow| matches!(row.status, S::Current | S::ContentUnconfirmed);
    if rows.iter().filter(counts).any(|row| {
        matches!(
            row.saved_verdict.as_str(),
            "conflicting" | "ambiguous_multiple_candidates"
        )
    }) {
        return D::Open(MORE_THAN_ONE_MATCH.into());
    }
    let matches = |row: &&SavedDatNameRow| row.saved_verdict == "verified_single_match";
    let mut named = Vec::new();
    for row in rows.iter().filter(counts).filter(matches) {
        let text = |name: &Option<String>| {
            let name = name.as_deref().map(str::trim);
            name.filter(|name| !name.is_empty()).map(str::to_string)
        };
        let (Some(rom), Some(game)) =
            (text(&row.canonical_rom_name), text(&row.canonical_dat_name))
        else {
            if row.person_choice {
                return D::NotUsable(
                    "you chose this title yourself, and the catalogue's file name for it was not saved. If the catalogue changed, undo your choice and choose again to read it; if the catalogue lists the file more than once, choosing again will not help"
                        .into(),
                );
            }
            return D::NotUsable(
                "the saved match does not record a single catalogue file name".into(),
            );
        };
        let whole = row.through_archive_member || row.loose_disc;
        let stem = file_stem_for(&game, (!whole).then_some(rom.as_str()));
        named.push((row, rom, game, stem));
    }
    // The person said which title this is: no other catalogue names it then.
    if named.iter().any(|(row, ..)| row.person_choice) {
        named.retain(|(row, ..)| row.person_choice);
    }
    let proved = named.iter().any(|(row, ..)| row.status == S::Current);
    named.sort_by(|a, b| a.0.dat_source_id.cmp(&b.0.dat_source_id));
    let choose = |only_proved: bool| {
        let counted = named.iter().enumerate();
        let of: Vec<usize> = counted
            .filter(|(_, (row, ..))| !only_proved || row.status == S::Current)
            .map(|(index, _)| index)
            .collect();
        let as_named = |index: &usize| {
            let (row, _, _, stem) = &named[*index];
            let (rank, exact) = (row.rank, row.exact);
            VerifiedAs {
                name: stem,
                rank,
                exact,
            }
        };
        one_name(&of.iter().map(as_named).collect::<Vec<_>>()).map(|index| of[index])
    };
    if named.is_empty() {
        return match rows.iter().find(matches) {
            Some(stale) => D::NotUsable(status_reason(stale.status).into()),
            None => D::None,
        };
    }
    // A title the person chose for this one game goes before the choice for
    // its whole system.
    let names_by = match named[0].0.person_choice {
        true => NamesBy::Automatic,
        false => named[0].0.names_by,
    };
    if names_by == NamesBy::KeepMine {
        return D::NotUsable(crate::dat::naming_preference::KEEPS_YOUR_NAMES.into());
    }
    let preferred = preferred_name(&named, names_by, proved);
    // All of them have to agree; then a proved one names the file.
    let chosen = match choose(false).and_then(|_| choose(proved)) {
        Ok(chosen) => chosen,
        // Only the order of the lists was open, and the person has said it.
        Err(NoOneName::EqualRank) if preferred.is_some() => 0,
        Err(why) => {
            let why = match why {
                NoOneName::Differ => "catalogues disagree on the name",
                NoOneName::EqualRank => {
                    "catalogues name this game in different ways, and neither goes first"
                }
            };
            let names = named.iter().map(|(row, _, _, stem)| {
                let source = &row.dat_source_id;
                format!("'{stem}' ({source})")
            });
            return D::Open(format!("{why}: {}", names.collect::<Vec<_>>().join(", ")));
        }
    };
    // A file that already carries the release number one of its lists gives it
    // keeps it: the number is never taken off without being asked.
    let chosen = named
        .iter()
        .position(|(row, _, _, stem)| {
            preferred.is_none()
                && (!proved || row.status == S::Current)
                && row.exact
                && row.file_stem.as_deref() == Some(stem.as_str())
                && crate::dat::release_names::only_a_number_apart(stem, &named[chosen].3)
        })
        .unwrap_or(chosen);
    let chosen = preferred.as_ref().map_or(chosen, |name| name.index);
    let (row, rom, game, stem) = &named[chosen];
    let note = (names_by != NamesBy::Automatic && preferred.is_none()).then(|| {
        format!(
            "{} has no single name for this game, so the name of another catalogue is suggested",
            names_by.label()
        )
    });
    let mut recorded_from = None;
    let (stem, game) = match preferred.and_then(|name| name.listed) {
        Some((listing, listed_stem)) => {
            recorded_from = Some(RecordedFrom {
                catalogue: listing.catalogue.clone(),
                saved_stem: stem.clone(),
            });
            (listed_stem, listing.name.clone())
        }
        None => (stem.clone(), game.clone()),
    };
    // The file keeps its own extension: any catalogue that lists this kind of
    // file will do for that.
    let kind = |name: &str| {
        let kind = Path::new(name).extension()?;
        Some(kind.to_string_lossy().into_owned())
    };
    let own = named
        .iter()
        .find(|(row, ..)| row.same_kind)
        .filter(|_| !row.same_kind);
    let rom_name = match kind(own.map_or(rom, |(_, rom, ..)| rom)) {
        Some(kind) if !row.through_archive_member => format!("{stem}.{kind}"),
        _ => rom.clone(),
    };
    let name = DatName {
        stem,
        rom_name,
        game_name: game,
        dat_source_id: row.dat_source_id.clone(),
        through_archive_member: named.iter().any(|(row, ..)| row.through_archive_member),
        note,
        recorded_from,
    };
    if proved {
        D::Proved(name)
    } else {
        D::Recheck(name)
    }
}

/// A saved match with its listed file, its game and the file name they give.
type NamedRow<'a> = (&'a SavedDatNameRow, String, String, String);

/// The name of the list the person prefers.
struct Preferred<'a> {
    /// The saved match it belongs to.
    index: usize,
    /// Set when that list's name was only recorded beside the match.
    listed: Option<(
        &'a crate::dat::library_identity_summary::CatalogueListing,
        String,
    )>,
}

/// The preferred list's name for a file, only from matches by SHA-1 or
/// SHA-256 and, when one of them is proved, only from proved ones.
fn preferred_name<'a>(
    named: &[NamedRow<'a>],
    names_by: NamesBy,
    proved: bool,
) -> Option<Preferred<'a>> {
    use crate::dat::naming_preference::Listed;
    let usable = |row: &SavedDatNameRow| {
        row.exact && (!proved || row.status == SavedDatEvidenceStatus::Current)
    };
    let mut all: Vec<(Option<DatEcosystem>, String, Preferred<'a>)> = Vec::new();
    for (index, (row, _, _, stem)) in named.iter().enumerate() {
        if usable(row) {
            let own = Preferred {
                index,
                listed: None,
            };
            all.push((row.ecosystem, stem.clone(), own));
        }
    }
    for (index, &(row, ..)) in named.iter().enumerate() {
        if !usable(row) {
            continue;
        }
        let whole = row.through_archive_member || row.loose_disc;
        for listing in &row.also_listed_as {
            let file = listing.file.as_deref().filter(|_| !whole);
            let stem = crate::dat::release_names::file_stem_for(&listing.name, file);
            if stem.contains(['/', '\\']) {
                continue;
            }
            let recorded = Preferred {
                index,
                listed: Some((listing, stem.clone())),
            };
            all.push((listing.provider, stem, recorded));
        }
    }
    let names: Vec<_> = all
        .iter()
        .map(|(provider, name, _)| Listed {
            provider: *provider,
            name,
        })
        .collect();
    let picked = names_by.pick(&names)?;
    Some(all.swap_remove(picked).2)
}

/// [`decide_dat_name`] for a rename that needs a proved name.
pub fn decide_verified_dat_name(rows: &[SavedDatNameRow]) -> VerifiedDatName {
    verified_name(decide_dat_name(rows))
}

fn verified_name(decision: DatNameDecision) -> VerifiedDatName {
    match decision {
        DatNameDecision::None => VerifiedDatName::None,
        DatNameDecision::Proved(name) => VerifiedDatName::Usable {
            rom_name: name.rom_name,
            game_name: name.game_name,
            // Shown as where the name is from: the list that has this name.
            dat_source_id: name
                .recorded_from
                .map_or(name.dat_source_id, |from| from.catalogue),
            through_archive_member: name.through_archive_member,
        },
        DatNameDecision::Recheck(_) => VerifiedDatName::NotUsable(
            status_reason(SavedDatEvidenceStatus::ContentUnconfirmed).into(),
        ),
        DatNameDecision::Open(why) | DatNameDecision::NotUsable(why) => {
            VerifiedDatName::NotUsable(why)
        }
    }
}

/// Whether a current, proved check that no person decided verifies the file,
/// asked apart from its name: the catalogues with such a check, the one whose
/// names go first leading. Empty when only lists that name games by short codes
/// did it; `None` when it is not verified, or a current check contradicts it.
pub(crate) fn proving_catalogues(rows: &[SavedDatNameRow]) -> Option<Vec<String>> {
    let current = rows
        .iter()
        .filter(|row| row.status == SavedDatEvidenceStatus::Current);
    let (short, naming): (Vec<_>, Vec<_>) =
        current.partition(|row| names_games_by_short_code(row.ecosystem));
    let contradicted = |rows: &[&SavedDatNameRow]| {
        rows.iter().any(|row| {
            matches!(
                row.saved_verdict.as_str(),
                "conflicting" | "ambiguous_multiple_candidates"
            )
        })
    };
    let proves = |row: &&&SavedDatNameRow| {
        row.saved_verdict == "verified_single_match" && !row.person_choice
    };
    if contradicted(&naming) {
        return None;
    }
    let mut proving: Vec<_> = naming.iter().filter(proves).collect();
    if proving.is_empty() && (contradicted(&short) || !short.iter().any(|row| proves(&row))) {
        return None;
    }
    proving.sort_by(|a, b| (a.rank, &a.dat_source_id).cmp(&(b.rank, &b.dat_source_id)));
    Some(
        proving
            .iter()
            .map(|row| row.dat_source_id.clone())
            .collect(),
    )
}

impl Database {
    /// [`proving_catalogues`] for one library item. Read-only.
    pub(crate) fn proving_catalogues_for(
        &self,
        archive_id: i64,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
    ) -> Result<Option<Vec<String>>> {
        let rows = self.judged_name_rows(archive_id, catalogues)?;
        Ok(rows.and_then(|rows| proving_catalogues(&rows)))
    }

    /// The verified catalogue name for one library item, judged by the same
    /// currency rule as every other consumer (live file state, catalogue
    /// digest, revision marks). Read-only; no matching or hashing of ROMs.
    pub fn verified_dat_name_for_archive(
        &self,
        archive_id: i64,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
    ) -> Result<VerifiedDatName> {
        let rows = self.judged_name_rows(archive_id, catalogues)?;
        Ok(rows.map_or_else(
            || VerifiedDatName::NotUsable(UNREADABLE_SAVED_CHECK.into()),
            |rows| decide_verified_dat_name(&rows),
        ))
    }

    /// [`decide_dat_name`] for one library item. Read-only.
    pub fn dat_name_decision(
        &self,
        archive_id: i64,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
    ) -> Result<DatNameDecision> {
        name_decision(&mut self.name_rows_query()?, archive_id, catalogues)
    }

    /// The item's saved rows judged now. `None`: one of them is unreadable.
    fn judged_name_rows(
        &self,
        archive_id: i64,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
    ) -> Result<Option<Vec<SavedDatNameRow>>> {
        judged_name_rows(&mut self.name_rows_query()?, archive_id, catalogues)
    }

    fn name_rows_query(&self) -> Result<rusqlite::Statement<'_>> {
        self.connection.prepare(
            "SELECT d.dat_source_id, d.facts_json, a.size_bytes, p.platform, a.absolute_path_cached, \
                    d.revision_marked_stale, a.last_verified_missing_at IS NOT NULL, d.verification_state \
             FROM library_dat_identities d JOIN archives a ON a.id = d.archive_id \
             LEFT JOIN platform_assignments p ON p.archive_id = a.id AND p.is_current = 1 \
             WHERE d.archive_id = ?1 ORDER BY d.dat_source_id",
        ).map_err(|error| db_error("failed to prepare verified DAT name query", error))
    }
}

/// See [`Database::saved_check_queries`].
pub(crate) struct SavedCheckQueries<'db> {
    mark: rusqlite::Statement<'db>,
    names: rusqlite::Statement<'db>,
}

impl SavedCheckQueries<'_> {
    /// [`Database::dat_evidence_mark`].
    pub(crate) fn mark(&mut self, archive_id: i64) -> Result<u64> {
        evidence_mark(&mut self.mark, archive_id)
    }

    /// [`Database::dat_name_decision`].
    pub(crate) fn name_decision(
        &mut self,
        archive_id: i64,
        catalogues: &HashMap<String, ConfiguredCatalogue>,
    ) -> Result<DatNameDecision> {
        name_decision(&mut self.names, archive_id, catalogues)
    }
}

fn name_decision(
    query: &mut rusqlite::Statement<'_>,
    archive_id: i64,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
) -> Result<DatNameDecision> {
    let rows = judged_name_rows(query, archive_id, catalogues)?;
    Ok(rows.map_or_else(
        || DatNameDecision::NotUsable(UNREADABLE_SAVED_CHECK.into()),
        |rows| decide_dat_name(&rows),
    ))
}

fn judged_name_rows(
    query: &mut rusqlite::Statement<'_>,
    archive_id: i64,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
) -> Result<Option<Vec<SavedDatNameRow>>> {
    let mut rows = query
        .query(params![archive_id])
        .map_err(|error| db_error("failed to query verified DAT name", error))?;
    let mut judged = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|error| db_error("failed to read verified DAT name", error))?
    {
        // Unreadable saved evidence is never a name; it is reported.
        let Some((name_row, _)) = judge_name_row(row, catalogues)? else {
            return Ok(None);
        };
        judged.push(name_row);
    }
    Ok(Some(judged))
}

fn evidence_mark(query: &mut rusqlite::Statement<'_>, archive_id: i64) -> Result<u64> {
    use std::hash::{Hash, Hasher};
    let failed = |error| db_error("failed to read what is saved about a check", error);
    let mut mark = std::collections::hash_map::DefaultHasher::new();
    let mut rows = query.query(params![archive_id]).map_err(failed)?;
    while let Some(row) = rows.next().map_err(failed)? {
        for column in 0..6 {
            let value: Option<String> = row.get(column).map_err(failed)?;
            value.hash(&mut mark);
        }
    }
    Ok(mark.finish())
}

const UNREADABLE_SAVED_CHECK: &str = "the saved check for this game is unreadable";

/// The columns both verified-name queries select, in this order.
const NAME_ROW_COLUMNS: &str = "d.dat_source_id, d.facts_json, a.size_bytes, p.platform, \
     a.absolute_path_cached, d.revision_marked_stale, a.last_verified_missing_at IS NOT NULL, \
     d.verification_state";

/// One joined saved row judged by the rename name rule, with the SHA-1 the
/// saved check recorded for the item's own file (`audited_hashes`: for a zip
/// the outer archive, for a headered ROM the whole file; never the matched
/// member or headerless hash). `None`: the saved evidence is unreadable.
fn judge_name_row(
    row: &rusqlite::Row<'_>,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
) -> Result<Option<(SavedDatNameRow, Option<String>)>> {
    let read = |error| db_error("failed to read verified DAT name", error);
    let dat_source_id: String = row.get(0).map_err(read)?;
    let bytes: Vec<u8> = row.get(1).map_err(read)?;
    let size_bytes: Option<i64> = row.get(2).map_err(read)?;
    let platform: Option<String> = row.get(3).map_err(read)?;
    let path_bytes: Vec<u8> = row.get(4).map_err(read)?;
    let marked_stale: bool = row.get(5).map_err(read)?;
    let library_missing: bool = row.get(6).map_err(read)?;
    let saved_verdict: String = row.get(7).map_err(read)?;
    let Ok(saved) = serde_json::from_slice::<
        crate::dat::library_identity_summary::PersistedLibraryDatIdentity,
    >(&bytes) else {
        return Ok(None);
    };
    let path = PathBuf::from(std::ffi::OsString::from_vec(path_bytes));
    let (status, _) = judge_saved_row(
        &saved,
        &SavedRowInputs {
            source_id: &dat_source_id,
            source: catalogues.get(&dat_source_id),
            size_bytes,
            platform: platform.as_deref(),
            marked_stale,
            library_missing,
            // Names come from lists in use only.
            stands: false,
        },
        || Some(look_at(&saved, &path)),
    );
    let raw_sha1 = saved.audited_hashes.sha1.clone();
    let rom_name = saved.canonical.canonical_rom_name.clone();
    let same_kind = rom_name.as_deref().is_some_and(|name| {
        let kind = |path: &Path| path.extension().map(|kind| kind.to_ascii_lowercase());
        kind(Path::new(name)) == kind(&path)
    });
    let list = catalogues.get(&dat_source_id);
    let list = list.map_or(saved.source.source_name.as_str(), |list| &list.display_name);
    // A saved row without a provider names like the unranked ones.
    let provider = saved.source.ecosystem;
    let provider = provider.unwrap_or(crate::dat::model::DatEcosystem::GenericLogiqx);
    let rank = crate::dat::release_names::naming_rank(provider, list);
    let exact = saved.verification_state.exact_match();
    Ok(Some((
        SavedDatNameRow {
            dat_source_id,
            status,
            saved_verdict,
            canonical_rom_name: rom_name,
            canonical_dat_name: saved.canonical.canonical_dat_name.clone(),
            through_archive_member: saved.archive_member.is_some(),
            ecosystem: saved.source.ecosystem,
            person_choice: saved.person_choice.is_some(),
            // A disc verified by all its tracks (a CHD) is named as the disc:
            // the first track's file name is not its name.
            loose_disc: !saved.disc_members.is_empty()
                || saved.hash_evidence.matched_algorithm.as_deref()
                    == Some(crate::dat::chd_track_audit::TRACK_SHA1),
            rank,
            exact,
            same_kind,
            file_stem: path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned()),
            // The choice travels with every list, so any of them tells it.
            names_by: catalogues
                .values()
                .next()
                .map(|list| list.naming.for_system(platform.as_deref()))
                .unwrap_or_default(),
            also_listed_as: saved.also_listed_as.clone(),
        },
        raw_sha1,
    )))
}

/// [`VerifiedDatName`] for one item from a batched read, with the raw-file
/// SHA-1 that every current saved check for it agrees on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDatEvidence {
    pub name: VerifiedDatName,
    /// Which list named it when the person's choice of names could not.
    pub note: Option<String>,
    /// Set only when `name` is usable and every current row records the same
    /// raw SHA-1 (lower-case hex). Absent: the item needs verification.
    pub raw_sha1: Option<String>,
    /// At least one saved check for the item is current. Display only: it
    /// tells "a current check found no match" from "every check is stale".
    pub has_current_check: bool,
}

/// Ids per query; well under SQLite's bound-parameter limit.
const NAME_BATCH: usize = 500;

/// Saved DAT name rows for one archive (None once the archive is ambiguous).
type SavedNameRows = Option<Vec<(SavedDatNameRow, Option<String>)>>;

impl Database {
    /// [`Self::verified_dat_name_for_archive`] for many items: one query per
    /// 500 ids instead of one per item, and the same rule for every row.
    /// Items with no saved row are absent from the result. Read-only.
    pub fn verified_dat_names_for_archives(
        &self,
        archive_ids: &[i64],
        catalogues: &HashMap<String, ConfiguredCatalogue>,
    ) -> Result<HashMap<i64, VerifiedDatEvidence>> {
        let mut rows_by_id: HashMap<i64, SavedNameRows> = HashMap::new();
        for chunk in archive_ids.chunks(NAME_BATCH) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let mut statement = self
                .connection
                .prepare(&format!(
                    "SELECT {NAME_ROW_COLUMNS}, d.archive_id \
                     FROM library_dat_identities d JOIN archives a ON a.id = d.archive_id \
                     LEFT JOIN platform_assignments p ON p.archive_id = a.id AND p.is_current = 1 \
                     WHERE d.archive_id IN ({placeholders}) ORDER BY d.archive_id, d.dat_source_id"
                ))
                .map_err(|error| db_error("failed to prepare verified DAT names query", error))?;
            let mut rows = statement
                .query(rusqlite::params_from_iter(chunk.iter()))
                .map_err(|error| db_error("failed to query verified DAT names", error))?;
            while let Some(row) = rows
                .next()
                .map_err(|error| db_error("failed to read verified DAT names", error))?
            {
                let archive_id: i64 = row
                    .get(8)
                    .map_err(|error| db_error("failed to read verified DAT names", error))?;
                let judged = judge_name_row(row, catalogues)?;
                let slot = rows_by_id
                    .entry(archive_id)
                    .or_insert_with(|| Some(Vec::new()));
                match (slot.as_mut(), judged) {
                    (Some(list), Some(row)) => list.push(row),
                    // Unreadable evidence spoils the whole item, as for one item.
                    _ => *slot = None,
                }
            }
        }
        Ok(rows_by_id
            .into_iter()
            .map(|(archive_id, rows)| {
                let Some(rows) = rows else {
                    return (
                        archive_id,
                        VerifiedDatEvidence {
                            name: VerifiedDatName::NotUsable(UNREADABLE_SAVED_CHECK.into()),
                            note: None,
                            raw_sha1: None,
                            has_current_check: false,
                        },
                    );
                };
                let name_rows: Vec<SavedDatNameRow> =
                    rows.iter().map(|(row, _)| row.clone()).collect();
                let decision = decide_dat_name(&name_rows);
                let note = match &decision {
                    DatNameDecision::Proved(name) => name.note.clone(),
                    _ => None,
                };
                let name = verified_name(decision);
                let mut current = rows
                    .iter()
                    .filter(|(row, _)| row.status == SavedDatEvidenceStatus::Current)
                    .map(|(_, sha1)| sha1.as_deref().map(str::to_ascii_lowercase));
                let first = current.next().flatten();
                let agreed = first.filter(|sha1| current.all(|other| other.as_ref() == Some(sha1)));
                let raw_sha1 = matches!(name, VerifiedDatName::Usable { .. })
                    .then_some(agreed)
                    .flatten();
                let has_current_check = rows
                    .iter()
                    .any(|(row, _)| row.status == SavedDatEvidenceStatus::Current);
                (
                    archive_id,
                    VerifiedDatEvidence {
                        name,
                        note,
                        raw_sha1,
                        has_current_check,
                    },
                )
            })
            .collect())
    }
}

impl Database {
    /// Which archives have any saved DAT row, and every catalogue ID those
    /// rows name. Lets a caller skip items with nothing saved and read only
    /// the catalogues saved rows can refer to. Metadata only.
    pub fn saved_dat_row_index(
        &self,
    ) -> Result<(
        std::collections::HashSet<i64>,
        std::collections::HashSet<String>,
    )> {
        let mut statement = self
            .connection
            .prepare("SELECT archive_id, dat_source_id FROM library_dat_identities")
            .map_err(|error| db_error("failed to prepare saved DAT row index", error))?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| db_error("failed to query saved DAT row index", error))?;
        let mut archives = std::collections::HashSet::new();
        let mut sources = std::collections::HashSet::new();
        for row in rows {
            let (archive, source) =
                row.map_err(|error| db_error("failed to read saved DAT row index", error))?;
            archives.insert(archive);
            sources.insert(source);
        }
        Ok((archives, sources))
    }
}

/// The exact catalogue set a game was checked against (schema 29): the
/// system, and each catalogue's source id with the content digest it had.
/// `set_sha256` is the SHA-256 of [`CatalogueSet::canonical_bytes`], so the
/// same set always has the same digest and any change (a catalogue added,
/// removed, rewritten, or no longer eligible) gives another one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueSet {
    pub platform: String,
    /// `(source id, catalogue SHA-256)`, sorted by source id, no duplicates.
    pub catalogues: Vec<(String, String)>,
}

impl CatalogueSet {
    pub fn new(platform: &str, mut catalogues: Vec<(String, String)>) -> Self {
        catalogues.sort();
        catalogues.dedup();
        Self {
            platform: platform.to_string(),
            catalogues,
        }
    }

    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut set = serde_json::json!({
            "platform": self.platform,
            "catalogues": self.catalogues,
        });
        // Raw disks are compared with DIM images now: an answer saved before
        // that is not the answer the same lists give today. (2: nor is one
        // from before libretro's lists could verify any.)
        if crate::dat::dim_contents::is_x68000(Some(&self.platform)) {
            set["raw_disks_as_dim"] = 2.into();
        }
        serde_json::to_vec(&set).unwrap_or_default()
    }

    pub fn sha256(&self) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(self.canonical_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// "Checked against every catalogue in one set; listed in none." Saved per
/// game; never a catalogue result, never evidence of identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueSetNoMatch {
    pub archive_id: i64,
    pub path: PathBuf,
    pub platform: String,
    pub set_sha256: String,
    pub catalogue_count: usize,
    pub checked_at: String,
    /// One catalogue's own "not in this catalogue" result for the game, as a
    /// save would have recorded it: the hashes compared and the fingerprint
    /// of the file object read.
    pub facts: crate::dat::library_identity_summary::PersistedLibraryDatIdentity,
}

impl CatalogueSetNoMatch {
    /// Whether the record still says something about the game: the same
    /// path, system and catalogue set, the very file object that was hashed
    /// (same size, times, device and inode), and the game not marked missing.
    /// On storage whose device and inode say nothing, size and times decide:
    /// this only saves reading a game again, and is never identity.
    /// Metadata only. Anything else means the game must be read again.
    pub fn holds(
        &self,
        path: &std::path::Path,
        size_bytes: Option<u64>,
        platform: &str,
        set_sha256: &str,
        marked_missing: bool,
    ) -> bool {
        !marked_missing
            && self.platform == platform
            && self.set_sha256 == set_sha256
            && self.is_of_this_file(path, size_bytes)
    }

    /// Whether the file at `path` is still the one this record was made of,
    /// whatever lists are installed now. Metadata only.
    pub(crate) fn is_of_this_file(&self, path: &std::path::Path, size_bytes: Option<u64>) -> bool {
        self.path == path
            && self.facts.verification_state == DatVerificationState::NoMatch
            && (self.facts.audit_file.is_some() || !self.facts.disc_members.is_empty())
            && match self.facts.file_state_for_path(path) {
                DiscFileState::Unchanged => true,
                DiscFileState::IdentityUncertain(_) => {
                    crate::identity_source::hashing::storage_is_weak(path)
                }
                _ => false,
            }
            && size_bytes.is_some()
            && size_bytes == self.facts.audited_hashes.size_bytes
    }
}

impl Database {
    /// Every saved "listed in no catalogue of the set" record whose game is
    /// still at the path it had then (schema 29).
    pub fn catalogue_set_no_matches(&self) -> Result<HashMap<i64, CatalogueSetNoMatch>> {
        self.catalogue_set_no_matches_where(None)
    }

    /// [`Self::catalogue_set_no_matches`] for one game.
    pub(crate) fn catalogue_set_no_match_for(
        &self,
        archive_id: i64,
    ) -> Result<Option<CatalogueSetNoMatch>> {
        let mut found = self.catalogue_set_no_matches_where(Some(archive_id))?;
        Ok(found.remove(&archive_id))
    }

    /// The lists of a set some answer was given for. `None` when it is not
    /// saved, or its digest is not the one this EmuWiz gives those lists (an
    /// answer that compared games in another way).
    pub(crate) fn catalogue_set(&self, set_sha256: &str) -> Result<Option<CatalogueSet>> {
        #[derive(serde::Deserialize)]
        struct Saved {
            platform: String,
            catalogues: Vec<(String, String)>,
        }
        let saved: Option<Vec<u8>> = self
            .connection
            .query_row(
                "SELECT CAST(catalogues_json AS BLOB) FROM dat_catalogue_sets \
                 WHERE set_sha256 = ?1",
                [set_sha256],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| db_error("failed to read a catalogue set", error))?;
        Ok(saved
            .and_then(|json| serde_json::from_slice::<Saved>(&json).ok())
            .map(|saved| CatalogueSet::new(&saved.platform, saved.catalogues))
            .filter(|set| set.sha256() == set_sha256))
    }

    fn catalogue_set_no_matches_where(
        &self,
        archive_id: Option<i64>,
    ) -> Result<HashMap<i64, CatalogueSetNoMatch>> {
        let only = archive_id.map_or("", |_| "WHERE n.archive_id = ?1");
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT n.archive_id, n.archive_path, n.platform, n.set_sha256, n.catalogue_count, \
                        n.checked_at, n.facts_json \
                 FROM dat_catalogue_set_no_matches n JOIN archives a \
                   ON a.id = n.archive_id AND a.absolute_path_cached = n.archive_path {only}"
            ))
            .map_err(|error| db_error("failed to prepare catalogue-set results", error))?;
        let mut rows = statement
            .query(rusqlite::params_from_iter(archive_id))
            .map_err(|error| db_error("failed to query catalogue-set results", error))?;
        let mut out = HashMap::new();
        while let Some(row) = rows
            .next()
            .map_err(|error| db_error("failed to read catalogue-set results", error))?
        {
            let read = |error| db_error("failed to read catalogue-set results", error);
            let archive_id: i64 = row.get(0).map_err(read)?;
            let path: Vec<u8> = row.get(1).map_err(read)?;
            let count: i64 = row.get(4).map_err(read)?;
            let facts: Vec<u8> = row.get(6).map_err(read)?;
            // An unreadable record is no record: the game is simply read again.
            let Ok(facts) = serde_json::from_slice(&facts) else {
                continue;
            };
            out.insert(
                archive_id,
                CatalogueSetNoMatch {
                    archive_id,
                    path: PathBuf::from(std::ffi::OsString::from_vec(path)),
                    platform: row.get(2).map_err(read)?,
                    set_sha256: row.get(3).map_err(read)?,
                    catalogue_count: usize::try_from(count).unwrap_or(0),
                    checked_at: row.get(5).map_err(read)?,
                    facts,
                },
            );
        }
        Ok(out)
    }

    /// Adds to saved verified results what the other catalogues call the same
    /// contents. Nothing else in a result changes. A result that is no longer
    /// the one read (another writer replaced it) is left alone: the names are
    /// about those contents only.
    pub(crate) fn record_other_catalogue_names(
        &mut self,
        listed: &[OtherCatalogueNames],
    ) -> Result<usize> {
        if listed.is_empty() {
            return Ok(0);
        }
        let failed = |error| db_error("failed to save the other catalogues' names", error);
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(failed)?;
        let mut written = 0;
        for one in listed {
            let saved: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT facts_json FROM library_dat_identities \
                     WHERE archive_id = ?1 AND dat_source_id = ?2 \
                     AND verification_state = 'verified_single_match'",
                    params![one.archive_id, one.source_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(failed)?;
            let Some(mut facts) = saved.and_then(|bytes| {
                serde_json::from_slice::<
                    crate::dat::library_identity_summary::PersistedLibraryDatIdentity,
                >(&bytes)
                .ok()
            }) else {
                continue;
            };
            if facts.audited_hashes != one.hashes || facts.canonical.canonical_dat_name != one.name
            {
                continue;
            }
            facts.also_listed_as.clone_from(&one.listed);
            let facts = serde_json::to_vec(&facts).map_err(|error| {
                ArchiveFsError::Database(format!("catalogue names not encodable: {error}"))
            })?;
            written += tx
                .execute(
                    "UPDATE library_dat_identities SET facts_json = ?3 \
                     WHERE archive_id = ?1 AND dat_source_id = ?2",
                    params![one.archive_id, one.source_id, facts],
                )
                .map_err(failed)?;
        }
        tx.commit().map_err(failed)?;
        Ok(written)
    }

    /// Saves, in one transaction, that each game in `no_match` was checked
    /// against every catalogue in `set` and is listed in none, replacing the
    /// game's earlier record. A game is skipped (and not counted) when it is
    /// no longer at that path, or when any catalogue of the set now has a
    /// saved result for it other than [`UNLISTED_STATES`]. Records of games in `matched` are removed: those
    /// games now have a result. Sets no record names any more are removed.
    /// Returns the games whose record was written.
    pub fn record_catalogue_set_no_matches(
        &mut self,
        set: &CatalogueSet,
        no_match: &[(
            i64,
            PathBuf,
            crate::dat::library_identity_summary::PersistedLibraryDatIdentity,
        )],
        matched: &[i64],
    ) -> Result<Vec<i64>> {
        let now = now_utc_string();
        let set_sha256 = set.sha256();
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| db_error("failed to start catalogue-set result transaction", error))?;
        for archive_id in matched {
            tx.execute(
                "DELETE FROM dat_catalogue_set_no_matches WHERE archive_id = ?1",
                [archive_id],
            )
            .map_err(|error| db_error("failed to clear a catalogue-set result", error))?;
        }
        // An answer replaces what was noted about an earlier try with the set.
        let answered = |id: i64| {
            tx.execute(
                "DELETE FROM dat_recheck_attempts WHERE archive_id = ?1 AND dat_source_id IN (?2, ?3)",
                params![
                    id,
                    crate::dat::reaudit::catalogue_set_key(&set.platform),
                    crate::dat::reaudit::package_set_key(&set.platform)
                ],
            )
            .map_err(|error| db_error("failed to clear a finished DAT re-check note", error))
        };
        for id in matched {
            answered(*id)?;
            end_older_results(&tx, *id, &set.catalogues, true, &now)?;
        }
        let mut written = Vec::new();
        if !no_match.is_empty() {
            tx.execute(
                "INSERT OR IGNORE INTO dat_catalogue_sets (set_sha256, platform, catalogues_json, created_at) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![set_sha256, set.platform, set.canonical_bytes(), now],
            )
            .map_err(|error| db_error("failed to record a catalogue set", error))?;
        }
        for (archive_id, path, facts) in no_match {
            if facts.verification_state != DatVerificationState::NoMatch {
                continue;
            }
            let mut has_result = false;
            for (source_id, sha256) in &set.catalogues {
                has_result |= tx
                    .query_row(
                        &format!(
                            "SELECT EXISTS(SELECT 1 FROM library_dat_identities \
                             WHERE archive_id = ?1 AND dat_source_id = ?2 \
                             AND verification_state NOT IN {UNLISTED_STATES} \
                             AND NOT (verification_state = 'verified_single_match' \
                               AND revision_marked_stale = 0 \
                               AND IFNULL(json_extract(CAST(facts_json AS TEXT), \
                                     '$.source.catalogue_sha256'), ?3) <> ?3))"
                        ),
                        params![archive_id, source_id, sha256],
                        |row| row.get::<_, bool>(0),
                    )
                    .map_err(|error| db_error("failed to check saved DAT results", error))?;
            }
            if has_result {
                continue;
            }
            let facts_json = serde_json::to_vec(facts).map_err(|error| {
                ArchiveFsError::Database(format!("catalogue-set result not encodable: {error}"))
            })?;
            let inserted = tx
                .execute(
                    "INSERT INTO dat_catalogue_set_no_matches \
                     (archive_id, archive_path, platform, set_sha256, catalogue_count, checked_at, facts_json) \
                     SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7 \
                     WHERE EXISTS (SELECT 1 FROM archives a \
                                   WHERE a.id = ?1 AND a.absolute_path_cached = ?2) \
                     ON CONFLICT(archive_id) DO UPDATE SET \
                      archive_path = excluded.archive_path, platform = excluded.platform, \
                      set_sha256 = excluded.set_sha256, catalogue_count = excluded.catalogue_count, \
                      checked_at = excluded.checked_at, facts_json = excluded.facts_json",
                    params![
                        archive_id,
                        path.as_os_str().as_bytes(),
                        set.platform,
                        set_sha256,
                        i64::try_from(set.catalogues.len()).unwrap_or(i64::MAX),
                        now,
                        facts_json
                    ],
                )
                .map_err(|error| db_error("failed to record a catalogue-set result", error))?;
            if inserted == 1 {
                answered(*archive_id)?;
                end_older_results(&tx, *archive_id, &set.catalogues, false, &now)?;
                written.push(*archive_id);
            }
        }
        tx.execute(
            "DELETE FROM dat_catalogue_sets WHERE set_sha256 NOT IN \
             (SELECT set_sha256 FROM dat_catalogue_set_no_matches)",
            [],
        )
        .map_err(|error| db_error("failed to remove unused catalogue sets", error))?;
        tx.commit()
            .map_err(|error| db_error("failed to commit catalogue-set results", error))?;
        Ok(written)
    }
}

#[cfg(test)]
mod part_tests {
    use super::*;

    /// No row is lost, taken twice or moved where one part ends and the next
    /// begins, at the size the program uses, on one thread and on several.
    #[test]
    fn rows_judged_in_parts_are_the_rows_judged_at_once() {
        let facts = serde_json::to_vec(&serde_json::json!({
            "verification_state": {"state": "no_match"},
            "source": {"source_id": "s", "source_name": "S", "ecosystem": "tosec",
                       "variant": null, "source_revision": "1", "author": null,
                       "catalogue_names": [], "dat_path": "/x.dat"},
            "canonical": {"canonical_dat_name": null, "canonical_rom_name": null,
                          "region": null, "revision": null},
            "hash_evidence": {"matched_algorithm": null, "matched_value": null,
                              "available_algorithms": []},
            "ambiguous_candidates": [], "matched_entries": [],
            "audited_hashes": {"size_bytes": 1, "crc32": "00000000", "md5": "00",
                               "sha1": "00", "sha256": null},
            "audited_at": "2026-12-30T10:00:00Z",
            "completeness": "exhaustive",
        }))
        .unwrap();
        let rows = |count: usize| -> Vec<RawEvidenceRow> {
            (0..count)
                .map(|n| {
                    // Not in number order: the stored order is what is kept.
                    let id = (n as i64 * 7919) % 1_000_003;
                    let path = format!("/nowhere/{id}.bin").into_bytes();
                    let at = "2026-12-30T10:00:00Z".to_owned();
                    let facts = facts.clone();
                    (id, "s".into(), facts, Some(1), None, None, path, at, true)
                })
                .collect()
        };
        let (catalogues, gate) = (HashMap::new(), Default::default());
        let seen = |row: Result<JudgedRow>| {
            let row = row.unwrap();
            (row.archive_id, row.path, row.status)
        };
        for count in [0, 1, PART - 1, PART, PART + 1, PART * 9, PART * 9 + 1] {
            let at_once: Vec<_> = rows(count)
                .into_iter()
                .map(|row| seen(judge_row(row, &catalogues, &gate)))
                .collect();
            for threads in [1, 4] {
                let parts: Vec<_> = std::thread::scope(|scope| {
                    judge_in_order(scope, rows(count), threads, &catalogues, &gate)
                        .map(seen)
                        .collect()
                });
                assert!(parts == at_once, "{count} rows on {threads} threads");
            }
        }
        // A read that ends early (an unreadable row) ends the threads too.
        std::thread::scope(|scope| {
            let mut read = judge_in_order(scope, rows(PART * 40), 4, &catalogues, &gate);
            assert!(read.next().is_some());
        });
    }
}

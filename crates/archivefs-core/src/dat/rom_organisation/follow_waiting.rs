//! Why the artwork and lists of a rename are still waiting.
//!
//! A rename that could not finish them leaves a mark (`<id>.pending`, see
//! [`super::playlist_follow`]). The mark says what was really in the way, so
//! the person reads the one true reason instead of a list of guesses, and
//! EmuWiz tries again when that reason is over, not again and again before.
use super::playlist_follow::record_folder;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// What keeps a rename's artwork and lists waiting.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Waiting {
    EsDeOpen,
    RetroArchOpen,
    /// This account may not change this folder.
    Folder(PathBuf),
    /// This list could not be read, or still names old files.
    List(PathBuf),
    /// This picture or manual still has its old name.
    Artwork(PathBuf),
    /// This picture or manual failed for a reason of its own, after which a
    /// repair does not settle its rename.
    Failed {
        file: PathBuf,
        why: String,
    },
    /// A drive the games or lists are on did not answer.
    DriveAway,
    /// Some of the games are at neither their old nor their new name.
    GamesNotFound,
    /// The rename (or its Undo) itself was cut short.
    RenameUnfinished,
    /// An artwork change that stopped part-way is not settled yet.
    HalfDone,
}

impl Waiting {
    /// Whether it is over now, so trying again can help. Reads only.
    fn is_over(&self) -> bool {
        match self {
            Self::EsDeOpen => !crate::es_de_gamelist_relink::es_de_may_be_running(),
            Self::RetroArchOpen => !crate::retroarch_playlist_relink::retroarch_is_running(),
            Self::Folder(folder) => may_change(folder),
            // Nothing tells when these are over: tried at the next start, by
            // the button, and (a drive) when it answers again.
            Self::List(_)
            | Self::Artwork(_)
            | Self::Failed { .. }
            | Self::DriveAway
            | Self::GamesNotFound
            | Self::RenameUnfinished
            | Self::HalfDone => false,
        }
    }

    /// The folder, game list or picture the reason names; `None` for the rest.
    #[must_use]
    pub fn place(&self) -> Option<&Path> {
        match self {
            Self::Folder(path) | Self::List(path) | Self::Artwork(path) => Some(path),
            Self::Failed { file, .. } => Some(file),
            _ => None,
        }
    }

    /// The reason without the place it names (see [`Self::place`]): readable
    /// alone, after a bullet, and starting in lower case like `words`.
    #[must_use]
    pub fn words_without_place(&self) -> String {
        match self {
            Self::Folder(_) => {
                "your account may not change a folder these games are in; EmuWiz finishes the updates by itself once it may".into()
            }
            Self::List(_) => "a game list could not be read or changed".into(),
            Self::Artwork(_) => "a picture or manual could not be renamed".into(),
            Self::Failed { why, .. } => {
                format!("a picture or manual could not be dealt with: {why}")
            }
            other => other.words(),
        }
    }

    fn words(&self) -> String {
        match self {
            Self::EsDeOpen => {
                "ES-DE is open. EmuWiz finishes them by itself once it is closed".into()
            }
            Self::RetroArchOpen => {
                "the pictures, manuals and other lists are done; RetroArch is open, so only its playlists wait. EmuWiz updates them by itself once RetroArch is closed".into()
            }
            Self::Folder(folder) => format!(
                "your account may not change the folder {}. EmuWiz finishes them by itself once it may",
                folder.display()
            ),
            Self::List(list) => {
                format!(
                    "the game list {} could not be read or changed",
                    list.display()
                )
            }
            Self::Artwork(file) => format!("{} could not be renamed", file.display()),
            Self::Failed { file, why } => {
                format!("{} could not be dealt with: {why}", file.display())
            }
            Self::DriveAway => {
                "a drive did not answer. EmuWiz finishes them once it is back".into()
            }
            Self::GamesNotFound => {
                "some of those games are at neither their old nor their new name".into()
            }
            Self::RenameUnfinished => {
                "that rename was interrupted. They are finished once you have dealt with it on Rename Games".into()
            }
            Self::HalfDone => "an artwork change that was interrupted is not settled yet".into(),
        }
    }
}

/// What a mark says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingNote {
    pub why: Waiting,
    /// Games (and saves) of the rename.
    pub games: usize,
    /// The folders those games are in, as their names.
    pub places: BTreeSet<String>,
}

pub(super) fn may_change(folder: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a NUL-terminated string that lives over the call.
    unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

fn mark(journal_dir: &Path, history_id: &str) -> PathBuf {
    record_folder(journal_dir).join(format!("{history_id}.pending"))
}

/// Writes why `history_id` still waits into its mark. Only a mark that is
/// there is changed: whether something waits is decided elsewhere.
pub(super) fn note(
    journal_dir: &Path,
    history_id: &str,
    why: &Waiting,
    moves: &BTreeMap<PathBuf, PathBuf>,
) {
    let path = mark(journal_dir, history_id);
    // Rewriting a settled mark would make it wait again.
    if !path.is_file() || super::follow_settled::is_settled(journal_dir, history_id) {
        return;
    }
    write_note(history_id, &path, why, moves);
}

/// Marks `history_id` as waiting for a failure, also over a repair's record:
/// such a mark always counts (see [`super::follow_settled::is_settled`]).
pub(super) fn keep_failed(
    journal_dir: &Path,
    history_id: &str,
    why: &Waiting,
    moves: &BTreeMap<PathBuf, PathBuf>,
) {
    let path = mark(journal_dir, history_id);
    if !path.is_file() {
        super::playlist_follow::mark_follow_pending(journal_dir, history_id);
    }
    write_note(history_id, &path, why, moves);
}

fn write_note(history_id: &str, path: &Path, why: &Waiting, moves: &BTreeMap<PathBuf, PathBuf>) {
    let note = WaitingNote {
        why: why.clone(),
        games: moves.len(),
        places: moves
            .values()
            .filter_map(|new| Some(new.parent()?.file_name()?.to_string_lossy().into_owned()))
            .take(5000)
            .collect(),
    };
    // Into the mark itself, which is never away for a moment. Best effort: cut
    // short, only the reason is lost (it no longer reads), never the mark.
    if let Ok(text) = serde_json::to_string(&note)
        && std::fs::read_to_string(path).ok().as_deref() != Some(text.as_str())
    {
        super::playlist_follow::write_mark(history_id, path, text.as_bytes());
    }
}

/// The note in `history_id`'s mark; `None` when it has none (the rename is
/// under way, was cut short, or an older EmuWiz made the mark).
pub fn note_of(journal_dir: &Path, history_id: &str) -> Option<WaitingNote> {
    serde_json::from_slice(&std::fs::read(mark(journal_dir, history_id)).ok()?).ok()
}

/// What a failed try depended on: the file or folder the reason names (its
/// size and time), whether the reason was already over, and the mark itself
/// (rewritten when the reason changes).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Dependence {
    path: Option<(bool, u64, Option<std::time::SystemTime>)>,
    over: bool,
    mark: Option<(u64, Option<std::time::SystemTime>)>,
}

fn stat_of(path: &Path) -> (bool, u64, Option<std::time::SystemTime>) {
    match std::fs::metadata(path) {
        Ok(meta) => (true, meta.len(), meta.modified().ok()),
        Err(_) => (false, 0, None),
    }
}

fn dependence(journal_dir: &Path, history_id: &str, why: Option<&Waiting>) -> Dependence {
    let path = match why {
        Some(
            Waiting::Folder(path)
            | Waiting::List(path)
            | Waiting::Artwork(path)
            | Waiting::Failed { file: path, .. },
        ) => Some(stat_of(path)),
        _ => None,
    };
    let mark = std::fs::metadata(mark(journal_dir, history_id))
        .ok()
        .map(|meta| (meta.len(), meta.modified().ok()));
    Dependence {
        path,
        over: why.is_some_and(Waiting::is_over),
        mark,
    }
}

/// Failed tries this run, by journal and id: what they depended on.
static FAILED: std::sync::Mutex<BTreeMap<(PathBuf, String), Dependence>> =
    std::sync::Mutex::new(BTreeMap::new());

fn failed() -> std::sync::MutexGuard<'static, BTreeMap<(PathBuf, String), Dependence>> {
    FAILED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Remembers that trying to finish `history_id` just failed, with what the
/// failure depended on. It is not tried again by itself until that changes.
pub fn remember_failure(journal_dir: &Path, history_id: &str) {
    let why = note_of(journal_dir, history_id).map(|note| note.why);
    failed().insert(
        (journal_dir.to_path_buf(), history_id.to_string()),
        dependence(journal_dir, history_id, why.as_ref()),
    );
}

/// Whether `history_id` failed before and nothing it depended on has changed.
fn failure_unchanged(journal_dir: &Path, history_id: &str) -> bool {
    let remembered = failed()
        .get(&(journal_dir.to_path_buf(), history_id.to_string()))
        .cloned();
    remembered.is_some_and(|before| {
        let why = note_of(journal_dir, history_id).map(|note| note.why);
        before == dependence(journal_dir, history_id, why.as_ref())
    })
}

/// Whether any waiting rename of this journal has a remembered failure that
/// has not changed (the waiting line says EmuWiz is not trying again by
/// itself).
pub fn has_remembered_failure(journal_dir: &Path) -> bool {
    super::playlist_follow::pending_follows(journal_dir)
        .iter()
        .any(|id| failure_unchanged(journal_dir, id))
}

/// The person asked to try now: every remembered failure of this journal is
/// forgotten.
pub fn forget_failures(journal_dir: &Path) {
    failed().retain(|(journal, _), _| journal != journal_dir);
}

/// The waiting renames worth trying now: those whose reason is over, and with
/// `starting` also those only a new try can settle. One that waits for an app
/// that is still open, or for a folder that still may not be changed, is left
/// alone.
pub fn due(journal_dir: &Path, starting: bool) -> Vec<String> {
    let mut over: BTreeMap<Waiting, bool> = BTreeMap::new();
    super::playlist_follow::pending_follows(journal_dir)
        .into_iter()
        // A try that failed is not repeated until what it depended on changes.
        .filter(|id| !failure_unchanged(journal_dir, id))
        .filter(|id| match note_of(journal_dir, id) {
            Some(note) => {
                let over = *over
                    .entry(note.why.clone())
                    .or_insert_with(|| note.why.is_over());
                // An open RetroArch holds back only its playlists: one try
                // finishes the pictures (then it is remembered, and not
                // repeated until RetroArch is closed).
                over || matches!(note.why, Waiting::RetroArchOpen)
                    || starting
                        && !matches!(
                            note.why,
                            Waiting::EsDeOpen | Waiting::RetroArchOpen | Waiting::Folder(_)
                        )
            }
            None => starting,
        })
        .collect()
}

/// The last waiting count and words a worker found, for any place that shows
/// them (the status bar, the Activity page) without reading a journal.
static CACHED: std::sync::Mutex<(usize, String)> = std::sync::Mutex::new((0, String::new()));

/// Stores what a worker found. Called only by the worker that looked.
pub fn set_cached_waiting(pending: usize, words: &str) {
    let mut cached = CACHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *cached = (pending, words.to_string());
}

/// The waiting renames and what they wait for as last found; `(0, "")` until
/// a worker has looked. Reads nothing from disk.
#[must_use]
pub fn cached_waiting() -> (usize, String) {
    CACHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Where the waiting renames' games are, by the names of the folders their
/// marks recorded. Reads the marks only, so it may run on a worker at any
/// time; never on the window's thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingPlaces {
    /// Nothing waits.
    None,
    /// Every waiting rename recorded where its games are.
    Some(BTreeSet<String>),
    /// At least one waiting rename recorded no place (an older EmuWiz made
    /// its mark): its games could be anywhere.
    Anywhere,
}

impl PendingPlaces {
    /// Whether a rename into any of `folders` could meet one of these.
    #[must_use]
    pub fn meets(&self, folders: &BTreeSet<String>) -> bool {
        match self {
            Self::None => false,
            Self::Some(places) => !places.is_disjoint(folders),
            Self::Anywhere => true,
        }
    }
}

/// The places of the waiting renames (see [`PendingPlaces`]).
pub fn pending_places(journal_dir: &Path) -> PendingPlaces {
    let ids = super::playlist_follow::pending_follows(journal_dir);
    if ids.is_empty() {
        return PendingPlaces::None;
    }
    let mut places = BTreeSet::new();
    for id in ids {
        match note_of(journal_dir, &id) {
            Some(note) if !note.places.is_empty() => places.extend(note.places),
            _ => return PendingPlaces::Anywhere,
        }
    }
    PendingPlaces::Some(places)
}

/// How many waiting renames have games in each place. A rename with games in
/// several places counts once in each; one that recorded no place is counted
/// under the empty name.
pub fn pending_by_place(journal_dir: &Path) -> BTreeMap<String, usize> {
    let mut by_place: BTreeMap<String, usize> = BTreeMap::new();
    for id in super::playlist_follow::pending_follows(journal_dir) {
        match note_of(journal_dir, &id) {
            Some(note) if !note.places.is_empty() => {
                for place in note.places {
                    *by_place.entry(place).or_default() += 1;
                }
            }
            _ => *by_place.entry(String::new()).or_default() += 1,
        }
    }
    by_place
}

/// What is waiting and why, one sentence for each reason. Empty when nothing
/// waits.
pub fn waiting_words(journal_dir: &Path) -> String {
    let mut by_reason: BTreeMap<Option<Waiting>, (usize, usize, BTreeSet<String>)> =
        BTreeMap::new();
    // Each file counted once however many steps moved it: a game that took
    // part in several steps, and a note written with the moves of every step
    // of its batch, were counted again for every pending step (8,327 games
    // were reported as 116,578 files).
    let pending = super::playlist_follow::pending_follows(journal_dir);
    let mut files: BTreeMap<Option<Waiting>, BTreeSet<PathBuf>> = BTreeMap::new();
    let journals = if pending.is_empty() {
        Vec::new()
    } else {
        crate::dat::rename_apply::journal::list_journals(journal_dir).0
    };
    for id in pending {
        let note = note_of(journal_dir, &id);
        let reason = note.as_ref().map(|note| note.why.clone());
        if let Some(journal) = journals.iter().find(|journal| journal.transaction_id == id) {
            files.entry(reason.clone()).or_default().extend(
                journal
                    .entries
                    .iter()
                    .filter(|entry| {
                        matches!(
                            entry.operation,
                            crate::dat::rename_apply::model::TransactionOperation::RenameMove
                        )
                    })
                    .map(|entry| &entry.source_path)
                    .filter(|path| !path.to_string_lossy().contains(" (swapping"))
                    .cloned(),
            );
        }
        let at = by_reason.entry(reason).or_default();
        at.0 += 1;
        if let Some(note) = note {
            at.1 += note.games;
            at.2.extend(note.places);
        }
    }
    let mut said = Vec::new();
    for (why, (renames, summed, places)) in by_reason {
        let games = files
            .get(&why)
            .map(BTreeSet::len)
            .filter(|unique| *unique > 0)
            .unwrap_or(summed);
        let Some(why) = why else {
            said.push(format!(
                "The artwork and game lists of {renames} rename{} not finished yet.",
                if renames == 1 { " were" } else { "s were" }
            ));
            continue;
        };
        let more = places.len().saturating_sub(3);
        let mut place: Vec<String> = places.into_iter().take(3).collect();
        if more > 0 {
            place.push(format!("{more} more"));
        }
        said.push(format!(
            "Artwork and game lists for {games} renamed file{} ({}) are waiting: {}.",
            if games == 1 { "" } else { "s" },
            place.join(", "),
            why.words()
        ));
    }
    if has_remembered_failure(journal_dir) {
        said.push(
            "EmuWiz tried and it did not work. It tries again when that changes; press the button to try now."
                .to_string(),
        );
    }
    said.join(" ")
}

#[cfg(test)]
mod tests {
    use super::super::playlist_follow::{mark_follow_pending, pending_follow_count};
    use super::*;

    fn moves() -> BTreeMap<PathBuf, PathBuf> {
        BTreeMap::from([("/g/snes/a.zip".into(), "/g/snes/b.zip".into())])
    }

    #[test]
    fn a_reason_can_be_read_without_its_place() {
        let folder = PathBuf::from("/g/snes/secret");
        for why in [
            Waiting::Folder(folder.clone()),
            Waiting::List(folder.clone()),
            Waiting::Artwork(folder.clone()),
        ] {
            assert_eq!(why.place(), Some(folder.as_path()));
            let words = why.words_without_place();
            assert!(!words.contains("secret") && !words.contains('/'), "{words}");
            assert!(
                words.chars().next().is_some_and(char::is_lowercase),
                "{words}"
            );
        }
        for why in [
            Waiting::EsDeOpen,
            Waiting::RetroArchOpen,
            Waiting::DriveAway,
        ] {
            assert_eq!(why.place(), None);
            assert_eq!(why.words_without_place(), why.words());
        }
    }

    #[test]
    fn the_real_reason_is_said_and_only_it() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        assert_eq!(waiting_words(&journal), "");
        mark_follow_pending(&journal, "one");
        assert!(waiting_words(&journal).contains("1 rename were not finished"));
        note(&journal, "one", &Waiting::EsDeOpen, &moves());
        let said = waiting_words(&journal);
        assert!(said.contains("1 renamed file (snes)"), "{said}");
        assert!(said.contains("ES-DE is open"), "{said}");
        assert!(!said.contains("RetroArch"), "{said}");
        // A rename that finished meanwhile gets no new mark.
        note(&journal, "two", &Waiting::DriveAway, &moves());
        assert_eq!(pending_follow_count(&journal), 1);
    }

    /// An Undo marks its rename again while a catch-up still works from what
    /// it read before: the catch-up may not take that mark away.
    #[test]
    fn a_mark_made_during_a_catch_up_stays() {
        use super::super::playlist_follow::while_following;
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        for id in ["undone-now", "quiet"] {
            mark_follow_pending(&journal, id);
        }
        while_following(&journal, &["undone-now", "quiet"], || {
            let other = journal.clone();
            std::thread::spawn(move || mark_follow_pending(&other, "undone-now"))
                .join()
                .unwrap();
            for id in ["undone-now", "quiet"] {
                note(&journal, id, &Waiting::EsDeOpen, &moves());
                super::super::playlist_follow::clear_follow_pending(&journal, id);
            }
        });
        assert_eq!(
            super::super::playlist_follow::pending_follows(&journal),
            ["undone-now"]
        );
        assert_eq!(note_of(&journal, "undone-now"), None, "no old reason");
    }

    #[test]
    fn an_unchanged_reason_is_not_tried_again_and_an_ended_one_is() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        for id in ["drive", "folder", "gone", "under-way"] {
            mark_follow_pending(&journal, id);
        }
        note(&journal, "drive", &Waiting::DriveAway, &moves());
        let may = dir.path().to_path_buf();
        note(&journal, "folder", &Waiting::Folder(may), &moves());
        let may_not = Waiting::Folder(dir.path().join("not there"));
        note(&journal, "gone", &may_not, &moves());
        assert_eq!(due(&journal, false), ["folder"]);
        assert_eq!(due(&journal, true), ["drive", "folder", "under-way"]);
    }

    #[test]
    fn waiting_renames_are_counted_by_the_place_of_their_games() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        assert_eq!(pending_places(&journal), PendingPlaces::None);
        for id in ["spectrum", "atari-free"] {
            mark_follow_pending(&journal, id);
        }
        // A mark with no note could be anywhere.
        assert_eq!(pending_places(&journal), PendingPlaces::Anywhere);
        note(
            &journal,
            "spectrum",
            &Waiting::DriveAway,
            &BTreeMap::from([("/g/zxs/a.zip".into(), "/g/zxs/b.zip".into())]),
        );
        assert_eq!(pending_places(&journal), PendingPlaces::Anywhere);
        assert_eq!(pending_by_place(&journal)["zxs"], 1);
        assert_eq!(pending_by_place(&journal)[""], 1);
        note(
            &journal,
            "atari-free",
            &Waiting::DriveAway,
            &BTreeMap::from([("/g/zxs/c.zip".into(), "/g/zxs/d.zip".into())]),
        );
        let places = pending_places(&journal);
        assert_eq!(
            places,
            PendingPlaces::Some(BTreeSet::from(["zxs".to_string()]))
        );
        assert!(places.meets(&BTreeSet::from(["zxs".to_string()])));
        assert!(!places.meets(&BTreeSet::from(["atari2600".to_string()])));
    }

    #[test]
    fn a_failed_try_is_not_repeated_until_what_it_depended_on_changes() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        let list = dir.path().join("games.lpl");
        std::fs::write(&list, b"old").unwrap();
        mark_follow_pending(&journal, "one");
        note(&journal, "one", &Waiting::List(list.clone()), &moves());
        // First start: tried.
        assert_eq!(due(&journal, true), ["one"]);
        remember_failure(&journal, "one");
        // The next ticks, at start or not: not tried again.
        assert!(due(&journal, true).is_empty());
        assert!(due(&journal, false).is_empty());
        assert!(waiting_words(&journal).contains("tries again when that changes"));
        // The blocking list changes: tried again.
        std::fs::write(&list, b"a different, longer list").unwrap();
        assert_eq!(due(&journal, true), ["one"]);
        assert!(!waiting_words(&journal).contains("tries again when that changes"));
        // Failed again, then the person asks: tried at once.
        remember_failure(&journal, "one");
        assert!(due(&journal, true).is_empty());
        forget_failures(&journal);
        assert_eq!(due(&journal, true), ["one"]);
    }

    #[test]
    fn a_failure_in_one_journal_does_not_hold_another() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let (a, b) = (first.path().join("j"), second.path().join("j"));
        for journal in [&a, &b] {
            mark_follow_pending(journal, "one");
            note(journal, "one", &Waiting::DriveAway, &moves());
        }
        remember_failure(&a, "one");
        assert!(due(&a, true).is_empty());
        assert_eq!(due(&b, true), ["one"]);
        forget_failures(&a);
        assert_eq!(due(&a, true), ["one"]);
    }
}

//! Changing the title EmuWiz shows for a game, and nothing else.
//!
//! For a game whose file cannot be renamed (one read in place from a
//! collection archive) the library title is the only name there is to change.
//! No file, folder, archive member, save, artwork or identity is touched: only
//! `display_name` and its search form.
//!
//! Every change is recorded in a receipt file, written before the database is,
//! holding each old title. Undo reads it. A row whose title has changed again
//! since is left alone, both ways, so an interrupted apply is safe to undo.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::Database;

/// Folder beside the rename journals that holds the title receipts.
pub(super) const RECEIPT_FOLDER: &str = "title-changes";
const MAX_TITLE_CHARS: usize = 200;

/// Where receipts are kept in the app's data folder.
pub fn default_title_receipt_dir() -> crate::Result<PathBuf> {
    Ok(crate::app_dirs::data_dir()?.join(RECEIPT_FOLDER))
}

/// Where a new title came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TitleOrigin {
    /// A catalogue name proved against the game's own bytes.
    VerifiedCatalogue(String),
    /// A catalogue name the person accepted without it being proved against
    /// the file. A title only: it never makes the game's identity verified.
    SuggestedCatalogue(String),
    /// A title EmuWiz read from the game itself (a disc header, a detector)
    /// that the person chose to use. Not checked against any catalogue: a
    /// title only, it never makes the game's identity verified.
    DetectedFromFile(String),
    /// Typed, or made by the person's own rename rule.
    Manual,
}

/// One title the person asked to change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TitleRequest {
    pub path: PathBuf,
    /// The title the person was shown; a different one now is not overwritten.
    pub seen_title: String,
    pub new_title: String,
    pub origin: TitleOrigin,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TitleChange {
    pub archive_id: i64,
    pub path: PathBuf,
    pub old_title: String,
    pub old_search: String,
    pub new_title: String,
    pub origin: TitleOrigin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TitleState {
    /// Written before the database change; a crash can leave it like this.
    Applying,
    Applied,
    Undone,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TitleReceipt {
    pub id: String,
    pub created_at_unix: u64,
    pub state: TitleState,
    /// The system whose titles EmuWiz set here by itself; none for a change
    /// the person asked for. Earlier versions pass over this field and undo
    /// such a change like any other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automatic: Option<String>,
    /// Not all of its titles may be saved yet: the old ones of an Undo that
    /// was noted, or the new ones of a change written in portions.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unfinished: bool,
    pub changes: Vec<TitleChange>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TitleApplied {
    pub receipt_id: Option<String>,
    pub changed: usize,
    /// Games left alone, each with why in plain words.
    pub skipped: Vec<(PathBuf, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TitleUndone {
    pub restored: usize,
    /// Changed again since, so left as they are.
    pub kept: usize,
}

/// The title as it would be stored, or why it cannot be.
pub fn clean_new_title(title: &str) -> Result<String, String> {
    let title = title.trim();
    if title.is_empty() {
        Err("A title cannot be empty.".into())
    } else if title.chars().any(char::is_control) {
        Err("A title cannot contain line breaks or control characters.".into())
    } else if title.chars().count() > MAX_TITLE_CHARS {
        Err(format!(
            "A title can be up to {MAX_TITLE_CHARS} characters."
        ))
    } else {
        Ok(title.to_string())
    }
}

/// How much is written before other saves get their turn. Another save waits
/// five seconds at most and then fails, so one of these has to stay well
/// below that on a slow disk too.
#[derive(Clone, Copy, Debug)]
pub(super) struct Portion {
    /// A change of up to this many titles is one write, whole or not at all.
    pub least: usize,
    /// Beyond that, a portion ends after this long.
    pub time: Duration,
    /// A waiting save looks every 100 ms whether it can go on.
    pub pause: Duration,
}

pub(super) const PORTION: Portion = Portion {
    least: 250,
    time: Duration::from_millis(300),
    pause: Duration::from_millis(150),
};

/// Title changes, Undos and the finishing of either come one after another:
/// between two portions nobody else may take the change for a cut-off one.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn one_at_a_time() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|held| held.into_inner())
}

/// What [`Database::settle_title_changes`] found cut off and finished.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TitlesSettled {
    /// Old titles put back for an Undo.
    pub put_back: usize,
    /// New titles set, with the system for a change EmuWiz made by itself.
    pub set: Vec<(Option<String>, usize)>,
}

/// One title to write, where it is still `from`.
struct TitleWrite<'a> {
    archive_id: i64,
    from: &'a str,
    to: &'a str,
    search: String,
}

impl<'a> TitleWrite<'a> {
    fn forward(change: &'a TitleChange) -> Self {
        Self {
            archive_id: change.archive_id,
            from: &change.old_title,
            to: &change.new_title,
            search: search_form(&change.new_title),
        }
    }

    fn back(change: &'a TitleChange) -> Self {
        Self {
            archive_id: change.archive_id,
            from: &change.new_title,
            to: &change.old_title,
            search: change.old_search.clone(),
        }
    }
}

/// A write that stopped: how many of the titles had their turn and are saved,
/// how many of them changed, and why it stopped.
struct Stopped {
    through: usize,
    changed: usize,
    why: String,
}

fn search_form(title: &str) -> String {
    crate::safe_mount_name(title.replace('/', " ")).to_lowercase()
}

fn receipt_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}

fn save_receipt(dir: &Path, receipt: &TitleReceipt) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not record the change: {e}"))?;
    let text = serde_json::to_string_pretty(receipt).map_err(|e| e.to_string())?;
    crate::atomic_write_text(&receipt_path(dir, &receipt.id), &text)
        .map_err(|e| format!("Could not record the change: {e}"))
}

/// Every readable receipt, newest first.
pub fn title_receipts(dir: &Path) -> Vec<TitleReceipt> {
    all_title_receipts(dir).0
}

/// [`title_receipts`], and whether these are all there are: `false` when one
/// of them, or the folder, could not be read.
pub(super) fn all_title_receipts(dir: &Path) -> (Vec<TitleReceipt>, bool) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => return (Vec::new(), error.kind() == std::io::ErrorKind::NotFound),
    };
    let mut all = true;
    let mut receipts: Vec<TitleReceipt> = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            all = false;
            continue;
        };
        if entry.path().extension().is_none_or(|e| e != "json") {
            continue;
        }
        let read = std::fs::read_to_string(entry.path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok());
        match read {
            Some(receipt) => receipts.push(receipt),
            None => all = false,
        }
    }
    receipts.sort_by(|a, b| (b.created_at_unix, &b.id).cmp(&(a.created_at_unix, &a.id)));
    (receipts, all)
}

/// The records in `dir` that can be read and make no sense: damaged, and not
/// merely out of reach for the moment.
pub fn damaged_title_records(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut damaged: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .filter(|path| {
            std::fs::read(path)
                .is_ok_and(|bytes| serde_json::from_slice::<TitleReceipt>(&bytes).is_err())
        })
        .collect();
    damaged.sort();
    damaged
}

/// Puts the damaged records aside under another name in the same folder.
/// Nothing is deleted. How many there were.
pub fn set_damaged_title_records_aside(dir: &Path) -> Result<usize, String> {
    let damaged = damaged_title_records(dir);
    for path in &damaged {
        let aside = (0..)
            .map(|n| {
                let mut name = path.as_os_str().to_os_string();
                name.push(if n == 0 {
                    ".damaged".to_string()
                } else {
                    format!(".damaged-{n}")
                });
                PathBuf::from(name)
            })
            .find(|free| std::fs::symlink_metadata(free).is_err())
            .unwrap_or_default();
        std::fs::rename(path, aside)
            .map_err(|error| format!("The record could not be set aside: {error}"))?;
    }
    Ok(damaged.len())
}

/// The titles the person set that have not been undone, read from the title
/// receipts beside the library database at `database` (the app's data
/// folder, as for the rename journals): record id -> the title set last.
/// Whether one is still in place is for the caller to compare.
pub(crate) fn titles_set_by_the_person(database: &Path) -> std::collections::HashMap<i64, String> {
    let mut set = std::collections::HashMap::new();
    let Some(dir) = database.parent().map(|dir| dir.join(RECEIPT_FOLDER)) else {
        return set;
    };
    // Oldest first, so a later title replaces an earlier one.
    for receipt in title_receipts(&dir).into_iter().rev() {
        // A title EmuWiz set by itself is nobody's choice.
        if receipt.state != TitleState::Applied || receipt.automatic.is_some() {
            continue;
        }
        for change in receipt.changes {
            set.insert(change.archive_id, change.new_title);
        }
    }
    set
}

/// Whether `raw` is the library refusing a write because it was busy.
pub fn is_library_busy(raw: &str) -> bool {
    let lower = raw.to_lowercase();
    lower.contains("database is locked") || lower.contains("database is busy")
}

enum TitlesAre {
    AllOld,
    AllNew,
    Mixed,
}

/// What the person reads when the library refused a write: never the raw
/// database text, which stays as technical detail (MORPHEUS 2026-12-25).
/// `nothing_changed` only where the write is known not to have happened.
pub fn library_busy_words(raw: &str, nothing_changed: bool) -> String {
    let head = if is_library_busy(raw) {
        "EmuWiz is saving something else in your library right now. Try again in a moment."
    } else {
        "EmuWiz could not save this in your library."
    };
    let tail = if nothing_changed {
        " Nothing was changed."
    } else {
        " Check History before trying again."
    };
    format!("{head}{tail} (Technical details: {raw})")
}

impl Database {
    /// A receipt left `Applying` (EmuWiz stopped between writing it and the
    /// library change) is shown as done only once the library shows the
    /// change: then it is marked applied, so its Undo is offered. Otherwise
    /// it stays as it is and the page does not list it.
    ///
    /// An Undo that was noted and cut off before the old titles were saved is
    /// finished: each title only where it is still the undone one, and not
    /// where a later change is about the same game. A change that was cut off
    /// between two portions is finished in the same way.
    pub(super) fn settle_title_receipts(&mut self, dir: &Path) -> TitlesSettled {
        let _turn = one_at_a_time();
        self.settle_in_turn(dir, PORTION)
    }

    fn settle_in_turn(&mut self, dir: &Path, portion: Portion) -> TitlesSettled {
        let mut settled = TitlesSettled::default();
        let mut later = std::collections::HashSet::new();
        for mut receipt in title_receipts(dir) {
            // Nothing of it was written: below it is forgotten.
            let never_begun = receipt.state == TitleState::Applying
                && receipt.unfinished
                && matches!(self.where_titles_are(&receipt), TitlesAre::AllOld);
            if receipt.unfinished && !never_begun {
                let back = receipt.state == TitleState::Undone;
                let writes: Vec<TitleWrite<'_>> = receipt
                    .changes
                    .iter()
                    .filter(|change| !later.contains(&change.archive_id))
                    .map(if back {
                        TitleWrite::back
                    } else {
                        TitleWrite::forward
                    })
                    .collect();
                let (changed, stopped) = match self.write_titles(&writes, portion, || {}) {
                    Ok(changed) => (changed, None),
                    Err(stopped) => (stopped.changed, Some(stopped.why)),
                };
                if back {
                    settled.put_back += changed;
                } else if changed > 0 {
                    settled.set.push((receipt.automatic.clone(), changed));
                }
                match stopped {
                    None => {
                        receipt.unfinished = false;
                        if !back {
                            receipt.state = TitleState::Applied;
                        }
                        let _ = save_receipt(dir, &receipt);
                    }
                    Some(why) => log::warn!("a change of titles is still unfinished: {why}"),
                }
            }
            later.extend(receipt.changes.iter().map(|change| change.archive_id));
            if receipt.state != TitleState::Applying || (receipt.unfinished && !never_begun) {
                continue;
            }
            match self.where_titles_are(&receipt) {
                TitlesAre::AllNew => {
                    receipt.state = TitleState::Applied;
                    let _ = save_receipt(dir, &receipt);
                }
                // Verifiably nothing happened: the receipt has nothing to undo.
                TitlesAre::AllOld => {
                    let _ = std::fs::remove_file(receipt_path(dir, &receipt.id));
                }
                TitlesAre::Mixed => {}
            }
        }
        settled
    }

    /// Writes `titles` in portions, each saved whole, and lets other saves in
    /// between. `first_saved` runs once, when a first portion is saved and
    /// more follow.
    fn write_titles(
        &mut self,
        titles: &[TitleWrite<'_>],
        portion: Portion,
        first_saved: impl FnOnce(),
    ) -> Result<usize, Stopped> {
        let mut first_saved = Some(first_saved);
        let mut changed = 0;
        let mut through = 0;
        while through < titles.len() {
            if through > 0 {
                std::thread::sleep(portion.pause);
            }
            let written = (|| {
                let transaction = self.connection.savepoint().map_err(|e| e.to_string())?;
                let mut count = 0;
                let mut next = through;
                // From the first write on: waiting for a turn is no work.
                let mut began = None;
                for title in &titles[through..] {
                    if next - through >= portion.least
                        && began.is_some_and(|at: Instant| at.elapsed() >= portion.time)
                    {
                        break;
                    }
                    count += set_title(
                        &transaction,
                        title.archive_id,
                        title.from,
                        title.to,
                        &title.search,
                    )?;
                    began.get_or_insert_with(Instant::now);
                    next += 1;
                }
                transaction.commit().map_err(|e| e.to_string())?;
                Ok::<_, String>((count, next))
            })();
            match written {
                Ok((count, next)) => {
                    changed += count;
                    through = next;
                }
                Err(why) => {
                    return Err(Stopped {
                        through,
                        changed,
                        why,
                    });
                }
            }
            if through < titles.len()
                && let Some(first_saved) = first_saved.take()
            {
                first_saved();
            }
        }
        Ok(changed)
    }

    /// Reads back every title a receipt changes (ORACLE 2026-12-25: what is
    /// said after a failure is proved, not assumed). Unreadable is Mixed.
    fn where_titles_are(&self, receipt: &TitleReceipt) -> TitlesAre {
        let mut old = 0;
        let mut new = 0;
        for change in &receipt.changes {
            match self
                .connection
                .query_row(
                    "SELECT display_name FROM archives WHERE id = ?1",
                    [change.archive_id],
                    |row| row.get::<_, String>(0),
                )
                .ok()
            {
                Some(title) if title == change.new_title => new += 1,
                Some(title) if title == change.old_title => old += 1,
                _ => return TitlesAre::Mixed,
            }
        }
        match (old, new) {
            (_, 0) => TitlesAre::AllOld,
            (0, _) => TitlesAre::AllNew,
            _ => TitlesAre::Mixed,
        }
    }

    /// Changes the shown titles of `requests` as one undoable change.
    pub fn apply_title_changes(
        &mut self,
        dir: &Path,
        requests: &[TitleRequest],
    ) -> Result<TitleApplied, String> {
        self.change_titles(dir, requests, None)
    }

    pub(super) fn change_titles(
        &mut self,
        dir: &Path,
        requests: &[TitleRequest],
        automatic: Option<&str>,
    ) -> Result<TitleApplied, String> {
        self.change_titles_in(dir, requests, automatic, PORTION)
    }

    /// One change with one receipt. A large one is saved in portions: cut off
    /// between two of them, the next look finishes it, and an earlier version
    /// lists what is there with its Undo.
    pub(super) fn change_titles_in(
        &mut self,
        dir: &Path,
        requests: &[TitleRequest],
        automatic: Option<&str>,
        portion: Portion,
    ) -> Result<TitleApplied, String> {
        let _turn = one_at_a_time();
        let mut done = TitleApplied::default();
        self.settle_in_turn(dir, portion);
        // Read here, where no Undo can come between: what the person undid
        // since these titles were looked up stays undone.
        let facts = automatic.map(|_| super::automatic_titles::TitleFacts::read(dir));
        let mut changes = Vec::new();
        for request in requests {
            let skip = |why: &str| (request.path.clone(), why.to_string());
            let new_title = match clean_new_title(&request.new_title) {
                Ok(title) => title,
                Err(why) => {
                    done.skipped.push(skip(&why));
                    continue;
                }
            };
            let Some(archive_id) = self
                .find_archive_id_by_absolute_path(&request.path)
                .map_err(|e| e.to_string())?
            else {
                done.skipped.push(skip("It is no longer in the library."));
                continue;
            };
            let held = (facts.as_ref()).and_then(|f| f.held_back(archive_id, &request.path));
            if let Some(doubt) = held {
                done.skipped.push(skip(doubt.words()));
                continue;
            }
            let installed: bool = self
                .connection
                .query_row(
                    "SELECT archive_kind = 'installed_game' FROM archives WHERE id = ?1",
                    [archive_id],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;
            if installed {
                // A library load takes its title from the install record.
                done.skipped.push(skip(
                    "An installed game takes its title from its installation.",
                ));
                continue;
            }
            let current: Option<(String, String)> = self
                .connection
                .query_row(
                    "SELECT display_name, normalized_name FROM archives WHERE id = ?1",
                    [archive_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            match current {
                Some((old, _)) if old != request.seen_title => done
                    .skipped
                    .push(skip("Its title changed since it was shown.")),
                Some((old, _)) if old == new_title => {}
                Some((old_title, old_search)) => changes.push(TitleChange {
                    archive_id,
                    path: request.path.clone(),
                    old_title,
                    old_search,
                    new_title,
                    origin: request.origin.clone(),
                }),
                None => done.skipped.push(skip("It is no longer in the library.")),
            }
        }
        if changes.is_empty() {
            return Ok(done);
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let mut receipt = TitleReceipt {
            id: format!("titles-{}-{}", now.as_nanos(), std::process::id()),
            created_at_unix: now.as_secs(),
            state: TitleState::Applying,
            automatic: automatic.map(str::to_owned),
            unfinished: changes.len() > portion.least,
            changes,
        };
        save_receipt(dir, &receipt)?;
        let writes: Vec<TitleWrite<'_>> = receipt.changes.iter().map(TitleWrite::forward).collect();
        let written = self.write_titles(&writes, portion, || {
            // From here on there is something to undo.
            let begun = TitleReceipt {
                state: TitleState::Applied,
                ..receipt.clone()
            };
            if let Err(why) = save_receipt(dir, &begun) {
                log::warn!("a change of titles that has begun was not noted: {why}");
            }
        });
        let changed = match written {
            Ok(changed) => changed,
            // What is saved has its Undo; the rest follows at the next look.
            Err(stopped) if stopped.through > 0 => {
                log::warn!("a change of titles is still unfinished: {}", stopped.why);
                let rest = receipt.changes[stopped.through..].iter().map(|change| {
                    let why = "EmuWiz was saving something else. This title follows by itself.";
                    (change.path.clone(), why.to_string())
                });
                done.skipped.extend(rest);
                done.changed += stopped.changed;
                done.receipt_id = Some(receipt.id);
                return Ok(done);
            }
            Err(Stopped { why: raw, .. }) => match self.where_titles_are(&receipt) {
                // Read back, not assumed: every title still the old one.
                // The receipt goes, so the page never says a title "is now"
                // anything (if it cannot go, it stays Applying, which the
                // page never lists).
                TitlesAre::AllOld => {
                    let _ = std::fs::remove_file(receipt_path(dir, &receipt.id));
                    return Err(library_busy_words(&raw, true));
                }
                // The failure was reported after the change had landed.
                TitlesAre::AllNew => receipt.changes.len(),
                TitlesAre::Mixed => return Err(library_busy_words(&raw, false)),
            },
        };
        done.changed += changed;
        receipt.state = TitleState::Applied;
        receipt.unfinished = false;
        // The titles are changed and the receipt that undoes them is on disk;
        // failing to mark it finished must not report the change as failed.
        let _ = save_receipt(dir, &receipt);
        done.receipt_id = Some(receipt.id);
        Ok(done)
    }

    /// Puts back the titles one receipt changed.
    pub fn undo_title_changes(&mut self, dir: &Path, id: &str) -> Result<TitleUndone, String> {
        self.undo_title_changes_in(dir, id, PORTION)
    }

    pub(super) fn undo_title_changes_in(
        &mut self,
        dir: &Path,
        id: &str,
        portion: Portion,
    ) -> Result<TitleUndone, String> {
        let _turn = one_at_a_time();
        self.settle_in_turn(dir, portion);
        let mut receipt = title_receipts(dir)
            .into_iter()
            .find(|receipt| receipt.id == id)
            .ok_or("That change is no longer recorded.")?;
        if receipt.state == TitleState::Undone {
            return Err("That change has already been undone.".into());
        }
        // Noted before the titles are saved: an Undo that is not remembered
        // would not last, so without the note nothing is put back.
        let before = std::mem::replace(&mut receipt.state, TitleState::Undone);
        let unfinished = std::mem::replace(&mut receipt.unfinished, true);
        save_receipt(dir, &receipt).map_err(|why| format!("Nothing was put back. {why}"))?;
        let writes: Vec<TitleWrite<'_>> = receipt.changes.iter().map(TitleWrite::back).collect();
        let restored = match self.write_titles(&writes, portion, || {}) {
            Ok(restored) => restored,
            Err(stopped) if stopped.through > 0 => {
                // Noted as undone and unfinished: the next look goes on.
                return Err(format!(
                    "{} of {} titles are put back. EmuWiz was saving something else; the others \
                     follow by themselves, at the latest when EmuWiz is started again. \
                     (Technical details: {})",
                    stopped.changed,
                    receipt.changes.len(),
                    stopped.why
                ));
            }
            Err(stopped) => {
                receipt.state = before;
                receipt.unfinished = unfinished;
                let _ = save_receipt(dir, &receipt);
                return Err(library_busy_words(&stopped.why, true));
            }
        };
        let undone = TitleUndone {
            restored,
            kept: receipt.changes.len() - restored,
        };
        receipt.unfinished = false;
        // When this fails, the next look finds the old titles in place.
        let _ = save_receipt(dir, &receipt);
        Ok(undone)
    }
}

/// Sets the title only while it is still `from`. The scan cache follows, so a
/// cached rescan shows the same title.
fn set_title(
    connection: &rusqlite::Connection,
    archive_id: i64,
    from: &str,
    to: &str,
    search: &str,
) -> Result<usize, String> {
    let changed = connection
        .execute(
            "UPDATE archives SET display_name = ?1, normalized_name = ?2 \
             WHERE id = ?3 AND display_name = ?4",
            params![to, search, archive_id, from],
        )
        .map_err(|e| e.to_string())?;
    if changed == 1 {
        connection
            .execute(
                "UPDATE scan_fingerprints SET display_name = ?1, normalized_name = ?2 \
                 WHERE (source_folder_id, relative_path) = \
                     (SELECT source_folder_id, relative_path FROM archives WHERE id = ?3) \
                 AND display_name = ?4",
                params![to, search, archive_id, from],
            )
            .map_err(|e| e.to_string())?;
    }
    Ok(changed)
}

#[cfg(test)]
#[path = "library_titles_tests.rs"]
mod tests;

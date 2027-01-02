//! The names a game's catalogues give it when they disagree, and what the
//! person decided (owner, 2027-01-01: "Persist all relevant candidate titles,
//! catalogue sources and matching evidence so decisions survive restarts.";
//! "Remember my decision and do not repeatedly ask about the same unchanged
//! game."). Kept apart from verification: nothing here is read by a check,
//! and a decision never makes a game verified.
//!
//! Kept in a small file of its own beside the library
//! ([`name_decisions_path`]), not in the library (owner, 2027-01-01: "Avoid
//! a mandatory schema 34 upgrade if the new name-decision table can be added
//! safely and independently." "Ensure r14 can continue opening the database
//! and preserving existing records."). A table added to the library itself
//! without a schema number is not safe: adding found games to the library,
//! and the Undo of that, compare the library's whole schema with the
//! reviewed one and refuse when anything is in it that they do not know, in
//! this version and in every earlier one. So the library is not touched at
//! all: nothing is migrated, an older EmuWiz uses the same library exactly
//! as before and never sees this file, and the decisions are there again
//! when the newer one returns. The file is made by the first save; while it
//! is not there every reader says "nothing saved", never an error. A row
//! counts only while the library still has that game at that path, so a
//! library restored from a backup never shows another game's names.

use super::*;
use crate::dat::name_preference::{NameCandidate, OwnerChoice, OwnerDecision};

/// What is saved for one game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedNameCandidates {
    pub archive_id: i64,
    pub path: PathBuf,
    /// The file the names were found for: [`crate::dat::name_candidates::file_key`].
    pub file: String,
    pub candidates: Vec<NameCandidate>,
    pub noted_at: String,
    /// As the person made it. Whether it still holds is
    /// [`SavedNameCandidates::standing_decision`].
    pub decision: Option<OwnerDecision>,
    pub decided_at: Option<String>,
}

impl SavedNameCandidates {
    /// The person's decision, while it is about this file as it was noted and
    /// these very names. A changed file or a name the person never saw gives
    /// `None`: the game is asked about once more.
    pub fn standing_decision(&self) -> Option<&OwnerDecision> {
        // A rename changes only the time the file's entry changed: the
        // decision was made on this same file.
        self.decision.as_ref().filter(|decision| {
            same_file(&decision.file, &self.file)
                && decision.still_applies(&decision.file, &self.candidates)
        })
    }

    /// The name the person chose to use, while that decision stands: what a
    /// rename preview proposes for the game, also after a restart. `None`
    /// for "keep the current name", "later" and no decision.
    pub fn chosen(&self) -> Option<&NameCandidate> {
        match &self.standing_decision()?.choice {
            OwnerChoice::Use(key) => self.candidates.iter().find(|one| one.key() == *key),
            OwnerChoice::KeepCurrent | OwnerChoice::Deferred => None,
        }
    }
}

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<SavedNameCandidates>> {
    let path: Vec<u8> = row.get(1)?;
    let candidates: Vec<u8> = row.get(3)?;
    let decision: Option<Vec<u8>> = row.get(5)?;
    // A row this build cannot read is no row: the page keeps its plain text.
    let Ok(candidates) = serde_json::from_slice(&candidates) else {
        return Ok(None);
    };
    Ok(Some(SavedNameCandidates {
        archive_id: row.get(0)?,
        path: PathBuf::from(OsString::from_vec(path)),
        file: row.get(2)?,
        candidates,
        noted_at: row.get(4)?,
        decision: decision.and_then(|bytes| serde_json::from_slice(&bytes).ok()),
        decided_at: row.get(6)?,
    }))
}

/// One row per game. `file_key` is the file the names were found for (size,
/// times, device, inode); `decision_json` the person's decision with what it
/// was made on.
const TABLE: &str = "CREATE TABLE IF NOT EXISTS dat_name_candidates (
    archive_id      INTEGER PRIMARY KEY,
    archive_path    BLOB NOT NULL,
    file_key        TEXT NOT NULL,
    candidates_json BLOB NOT NULL,
    noted_at        TEXT NOT NULL,
    decision_json   BLOB,
    decided_at      TEXT
) WITHOUT ROWID";

const COLUMNS: &str = "archive_id, archive_path, file_key, candidates_json, noted_at, \
                       decision_json, decided_at";

/// Whether two [`crate::dat::name_candidates::file_key`]s are of one file:
/// the same size, time of last writing, device and inode. The time its
/// entry last changed is left out, because a rename changes it and nothing
/// else; a file put in another's place differs in the rest.
pub fn same_file(one: &str, other: &str) -> bool {
    let parts = |key: &str| -> Option<[String; 4]> {
        let fields: Vec<&str> = key.split(':').collect();
        let [size, written, _changed, device, inode] = fields.as_slice() else {
            return None;
        };
        Some([size, written, device, inode].map(|field| (*field).to_owned()))
    };
    match (parts(one), parts(other)) {
        (Some(one), Some(other)) => one == other,
        _ => false,
    }
}

/// Whether two file keys differ in nothing but the number the system gave
/// the drive, which can change each time it is connected.
fn same_but_for_the_drive(one: &str, other: &str) -> bool {
    let without_drive = |key: &str| -> Option<String> {
        let fields: Vec<&str> = key.split(':').collect();
        let [size, written, _changed, _device, inode] = fields.as_slice() else {
            return None;
        };
        Some(format!("{size}:{written}:{inode}"))
    };
    without_drive(one).is_some_and(|one| Some(one) == without_drive(other))
}

/// What was read of the file the names are for: its size and strongest
/// checksum. The same for every name of one file; `None` when no checksum
/// was kept.
fn content_of(candidates: &[NameCandidate]) -> Option<(Option<u64>, String)> {
    let first = candidates.first()?;
    let checksum = first
        .sha1
        .as_ref()
        .map(|sha1| format!("sha1:{}", sha1.to_ascii_lowercase()))
        .or_else(|| {
            first
                .md5
                .as_ref()
                .map(|md5| format!("md5:{}", md5.to_ascii_lowercase()))
        })?;
    Some((first.size, checksum))
}

/// Where the names and decisions of the library at `library` are kept: a
/// small file of its own beside it.
pub fn name_decisions_path(library: &Path) -> PathBuf {
    let mut name = library.as_os_str().to_os_string();
    name.push(BACKUP_SIDECAR_SUFFIX);
    PathBuf::from(name)
}

/// The file of names for reading; `None` while nothing was ever saved.
fn for_reading(library: &Path) -> rusqlite::Result<Option<Connection>> {
    let path = name_decisions_path(library);
    if !path.exists() {
        return Ok(None);
    }
    let connection = Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(std::time::Duration::from_secs(5))?;
    let made: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema \
         WHERE type = 'table' AND name = 'dat_name_candidates')",
        [],
        |row| row.get(0),
    )?;
    Ok(made.then_some(connection))
}

/// How the message about a damaged file of names begins, for a page that
/// shows it as it is.
pub const CHOICES_DAMAGED: &str = "The small file that keeps your choices of name is damaged.";

/// Why the names of `library` could not be read. A damaged file stays
/// damaged, so it is said what is not affected and what to do about it.
fn not_readable(library: &Path, error: rusqlite::Error) -> ArchiveFsError {
    use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
    match error.sqlite_error_code() {
        Some(DatabaseCorrupt | NotADatabase) => ArchiveFsError::Database(format!(
            "{CHOICES_DAMAGED} Your games and your \
             library are not affected. To go on, close EmuWiz and move this file to another \
             folder: {}. EmuWiz then asks about those names again; restoring a library backup \
             brings back the choices kept with it.",
            name_decisions_path(library).display()
        )),
        _ => db_error("failed to read the names the catalogues give", error),
    }
}

/// The file of names for writing, made when it is not there: only a save
/// or a decision comes here.
fn for_writing(library: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open(name_decisions_path(library))?;
    connection.busy_timeout(std::time::Duration::from_secs(5))?;
    connection.execute(TABLE, [])?;
    Ok(connection)
}

/// The decision to keep with the names now noted for game `archive_id`
/// (its file `file`), with when it was made: the one already in its row, or
/// one made for the same content under a number the library no longer has a
/// game of that file for (that row is then taken over). Only for the same bytes: the
/// same file, or the same size and checksum. For its own row at the unchanged
/// path a drive that only got another number changes nothing, as in
/// [`about_the_game`]. Rewritten to name `file`.
fn carried_decision(
    names: &Connection,
    library: &Database,
    archive_id: i64,
    path: &Path,
    file: &str,
    candidates: &[NameCandidate],
) -> rusqlite::Result<Option<(Vec<u8>, String)>> {
    let content = content_of(candidates);
    let mut statement = names.prepare(
        "SELECT archive_id, file_key, candidates_json, decision_json, decided_at, archive_path \
         FROM dat_name_candidates WHERE decision_json IS NOT NULL \
         ORDER BY archive_id = ?1 DESC, archive_id",
    )?;
    let rows = statement
        .query_map(params![archive_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, Vec<u8>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Vec<u8>>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, old_file, old_candidates, decision, decided_at, old_path) in rows {
        let Ok(mut decision) = serde_json::from_slice::<OwnerDecision>(&decision) else {
            continue;
        };
        // A decision left in the row after another file took the game's
        // place is not about the file the row names now: never carried on.
        if !same_file(&decision.file, &old_file) {
            continue;
        }
        let old_candidates: Vec<NameCandidate> =
            serde_json::from_slice(&old_candidates).unwrap_or_default();
        let same_bytes = same_file(&old_file, file)
            || (id == archive_id
                && old_path == path.as_os_str().as_bytes()
                && same_but_for_the_drive(&old_file, file))
            || (content.is_some() && content_of(&old_candidates) == content);
        if !same_bytes {
            continue;
        }
        if id != archive_id {
            // Another number: only a row that is no longer about a game of
            // the library (the number is free, or another file has it now).
            let there: Option<Vec<u8>> = library
                .connection
                .query_row(
                    "SELECT absolute_path_cached FROM archives WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?;
            let still_its_game = there.is_some_and(|bytes| {
                let path = PathBuf::from(OsString::from_vec(bytes));
                match crate::dat::name_candidates::file_key(&path) {
                    Some(key) => same_file(&key, &old_file),
                    // Nothing to look at there. When the row is of the very
                    // file now noted, that file has moved here (renamed
                    // outside EmuWiz: the library then lists it under a new
                    // number). Otherwise its drive may be away: left alone.
                    None => !same_file(&old_file, file),
                }
            });
            if still_its_game {
                continue;
            }
        }
        decision.file = file.to_owned();
        let Ok(json) = serde_json::to_vec(&decision) else {
            continue;
        };
        if id != archive_id {
            names.execute(
                "DELETE FROM dat_name_candidates WHERE archive_id = ?1",
                params![id],
            )?;
        }
        return Ok(Some((json, decided_at.unwrap_or_default())));
    }
    Ok(None)
}

/// The saved row as it applies to the library's game of that number now, or
/// `None` when it is about another game.
///
/// A row is about the game only while the file the library has under that
/// number is the very file the names were noted for ([`same_file`]). So a
/// game renamed since, by this version or an earlier one, keeps its names
/// and decision (and is returned with the path it has now); a number given
/// to another game, another file put at the old path, or a library restored
/// from a backup never shows a decision made for something else. At the
/// unchanged path a drive that only got another number from the system (after
/// a restart, or in another port) changes nothing. While the file cannot be
/// looked at (its drive is away) the row stands only at the unchanged path.
///
/// With `only`, a game whose path now is not among them is left out before
/// its file is looked at.
fn about_the_game(
    library: &Connection,
    mut saved: SavedNameCandidates,
    only: Option<&std::collections::HashSet<PathBuf>>,
) -> rusqlite::Result<Option<SavedNameCandidates>> {
    let now: Option<Vec<u8>> = library
        .query_row(
            "SELECT absolute_path_cached FROM archives WHERE id = ?1",
            params![saved.archive_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(now) = now.map(|bytes| PathBuf::from(OsString::from_vec(bytes))) else {
        return Ok(None);
    };
    if only.is_some_and(|only| !only.contains(&now)) {
        return Ok(None);
    }
    let same = match crate::dat::name_candidates::file_key(&now) {
        Some(key) => {
            same_file(&key, &saved.file)
                || (now == saved.path && same_but_for_the_drive(&key, &saved.file))
        }
        None => now == saved.path,
    };
    if !same {
        return Ok(None);
    }
    saved.path = now;
    Ok(Some(saved))
}

/// What the file of names is called after the library, or the backup, it is
/// beside.
pub const BACKUP_SIDECAR_SUFFIX: &str = ".name-decisions";

/// Copies the names and decisions of `library` beside its finished backup,
/// for its owner only and never over anything. `false` when there are none.
/// The backup is complete without them.
pub(crate) fn back_up(library: &Path, backup: &Path) -> std::result::Result<bool, String> {
    let failed = |error: &dyn std::fmt::Display| {
        format!("your name decisions could not be copied beside the backup ({error})")
    };
    let Some(names) = for_reading(library).map_err(|error| failed(&error))? else {
        return Ok(false);
    };
    let copy = name_decisions_path(backup);
    let Some(copy_name) = copy.to_str() else {
        return Err(failed(&"its folder has a name that is not plain text"));
    };
    let claimed = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&copy)
        .map_err(|error| failed(&error))?;
    // One consistent copy, also while another connection is writing.
    names
        .execute("VACUUM INTO ?1", params![copy_name])
        .map_err(|error| error.to_string())
        .and_then(|_| claimed.sync_all().map_err(|error| error.to_string()))
        .map_err(|error| {
            let _ = fs::remove_file(&copy);
            failed(&error)
        })?;
    Ok(true)
}

/// What a restore made of the decisions kept with the backup.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RestoredDecisions {
    /// Put back with their game.
    pub put_back: usize,
    /// Left out: the restored library has no such game, or another file is
    /// there now.
    pub not_applied: usize,
}

impl RestoredDecisions {
    /// For the person; empty when there is nothing to say.
    pub fn sentence(self) -> String {
        let games = |count: usize| if count == 1 { "game" } else { "games" };
        let mut said = Vec::new();
        if self.put_back > 0 {
            said.push(format!(
                "Your choice of name was put back for {} {}.",
                self.put_back,
                games(self.put_back)
            ));
        }
        if self.not_applied > 0 {
            said.push(format!(
                "Your choice of name was not applied for {} {}, because the file it was made for is not there now.",
                self.not_applied,
                games(self.not_applied)
            ));
        }
        said.join(" ")
    }
}

/// After `backup` was put in place of `library`: puts back the names and
/// decisions kept with it, each only when the library as it is now has that
/// very file under that number. A row that is there and is about its game
/// always wins, so a decision made or taken back since is not changed.
pub(crate) fn restore(
    library: &Path,
    backup: &Path,
) -> std::result::Result<RestoredDecisions, String> {
    let read = || -> rusqlite::Result<Vec<SavedNameCandidates>> {
        let Some(kept) = for_reading(backup)? else {
            return Ok(Vec::new());
        };
        let mut statement = kept.prepare(&format!("SELECT {COLUMNS} FROM dat_name_candidates"))?;
        statement
            .query_map([], from_row)?
            .filter_map(std::result::Result::transpose)
            .collect()
    };
    let kept = read().map_err(|error| error.to_string())?;
    let mut done = RestoredDecisions::default();
    if kept.is_empty() {
        return Ok(done);
    }
    let games = open_read_only_connection(library).map_err(|error| error.to_string())?;
    let put = || -> rusqlite::Result<()> {
        let mut names = for_writing(library)?;
        let tx = names.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for saved in kept {
            let decided = usize::from(saved.decision.is_some());
            let Some(saved) = about_the_game(&games, saved, None)? else {
                done.not_applied += decided;
                continue;
            };
            let there = tx
                .query_row(
                    &format!("SELECT {COLUMNS} FROM dat_name_candidates WHERE archive_id = ?1"),
                    params![saved.archive_id],
                    from_row,
                )
                .optional()?
                .flatten();
            if let Some(there) = there
                && about_the_game(&games, there, None)?.is_some()
            {
                continue;
            }
            let (Ok(candidates), Ok(decision)) = (
                serde_json::to_vec(&saved.candidates),
                saved.decision.as_ref().map(serde_json::to_vec).transpose(),
            ) else {
                done.not_applied += decided;
                continue;
            };
            tx.execute(
                &format!(
                    "INSERT OR REPLACE INTO dat_name_candidates ({COLUMNS}) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"
                ),
                params![
                    saved.archive_id,
                    saved.path.as_os_str().as_bytes(),
                    saved.file,
                    candidates,
                    saved.noted_at,
                    decision,
                    saved.decided_at
                ],
            )?;
            done.put_back += decided;
        }
        tx.commit()
    };
    put().map_err(|error| error.to_string())?;
    Ok(done)
}

impl Database {
    /// Whether the library has the game `archive_id` at `path` now.
    fn is_the_game_at(&self, archive_id: i64, path: &Path) -> rusqlite::Result<bool> {
        self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM archives a \
             WHERE a.id = ?1 AND a.absolute_path_cached = ?2)",
            params![archive_id, path.as_os_str().as_bytes()],
            |row| row.get(0),
        )
    }

    /// [`about_the_game`] for this library.
    fn about_the_game_now(
        &self,
        saved: SavedNameCandidates,
        only: Option<&std::collections::HashSet<PathBuf>>,
    ) -> rusqlite::Result<Option<SavedNameCandidates>> {
        about_the_game(&self.connection, saved, only)
    }

    /// Saves the names found for each game (id, path, file, names). The
    /// person's decision stays in the row: it says itself what it was made
    /// on. Nothing is written for a row no longer in the library at that path.
    pub fn save_name_candidates(
        &mut self,
        found: &[(i64, PathBuf, String, Vec<NameCandidate>)],
    ) -> Result<usize> {
        if found.is_empty() {
            return Ok(0);
        }
        let failed = |error| db_error("failed to save the names the catalogues give", error);
        let now = now_utc_string();
        let mut names = for_writing(&self.path).map_err(failed)?;
        let tx = names
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(failed)?;
        let mut written = 0;
        for (archive_id, path, file, candidates) in found {
            if !self.is_the_game_at(*archive_id, path).map_err(failed)? {
                continue;
            }
            let json = serde_json::to_vec(candidates).map_err(|error| {
                ArchiveFsError::Database(format!("failed to write the names: {error}"))
            })?;
            // The decision belongs to the game's content. Read again as
            // another file (copied to another drive, restored, given a new
            // number after it was removed and found again) it is the same
            // game with the same bytes: the decision is kept and now names
            // this file. Anything else about an earlier row is not.
            let carried =
                carried_decision(&tx, self, *archive_id, path, file, candidates).map_err(failed)?;
            written += tx
                .execute(
                    "INSERT INTO dat_name_candidates \
                     (archive_id, archive_path, file_key, candidates_json, noted_at, \
                      decision_json, decided_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                     ON CONFLICT(archive_id) DO UPDATE SET \
                      archive_path = excluded.archive_path, file_key = excluded.file_key, \
                      candidates_json = excluded.candidates_json, noted_at = excluded.noted_at, \
                      decision_json = COALESCE(excluded.decision_json, decision_json), \
                      decided_at = COALESCE(excluded.decided_at, decided_at)",
                    params![
                        archive_id,
                        path.as_os_str().as_bytes(),
                        file,
                        json,
                        now,
                        carried.as_ref().map(|(decision, _)| decision),
                        carried.as_ref().map(|(_, decided_at)| decided_at)
                    ],
                )
                .map_err(failed)?;
        }
        tx.commit().map_err(failed)?;
        Ok(written)
    }

    /// The names saved for one game.
    pub fn name_candidates(&self, archive_id: i64) -> Result<Option<SavedNameCandidates>> {
        let failed = |error| not_readable(&self.path, error);
        let Some(names) = for_reading(&self.path).map_err(failed)? else {
            return Ok(None);
        };
        let saved = names
            .query_row(
                &format!("SELECT {COLUMNS} FROM dat_name_candidates WHERE archive_id = ?1"),
                params![archive_id],
                from_row,
            )
            .optional()
            .map(Option::flatten)
            .map_err(failed)?;
        match saved {
            Some(saved) => self.about_the_game_now(saved, None).map_err(failed),
            None => Ok(None),
        }
    }

    /// The names saved for every game of the library.
    pub fn all_name_candidates(&self) -> Result<Vec<SavedNameCandidates>> {
        self.saved_name_candidates(None)
    }

    /// The names saved for the games at these paths. No other game's file is
    /// looked at: a drive that does not answer holds up only its own games.
    pub fn name_candidates_at(
        &self,
        paths: &std::collections::HashSet<PathBuf>,
    ) -> Result<Vec<SavedNameCandidates>> {
        self.saved_name_candidates(Some(paths))
    }

    fn saved_name_candidates(
        &self,
        only: Option<&std::collections::HashSet<PathBuf>>,
    ) -> Result<Vec<SavedNameCandidates>> {
        let failed = |error| not_readable(&self.path, error);
        let Some(names) = for_reading(&self.path).map_err(failed)? else {
            return Ok(Vec::new());
        };
        let mut statement = names
            .prepare(&format!("SELECT {COLUMNS} FROM dat_name_candidates"))
            .map_err(failed)?;
        let rows = statement.query_map([], from_row).map_err(failed)?;
        let mut all = Vec::new();
        for row in rows {
            if let Some(saved) = row.map_err(failed)? {
                all.extend(self.about_the_game_now(saved, only).map_err(failed)?);
            }
        }
        Ok(all)
    }

    /// Saves the person's decision for a game, made on the names and the file
    /// that are saved for it now. `false` when nothing is saved for the game.
    pub fn set_name_decision(&mut self, archive_id: i64, choice: OwnerChoice) -> Result<bool> {
        let Some(saved) = self.name_candidates(archive_id)? else {
            return Ok(false);
        };
        let failed = |error| db_error("failed to save the decision", error);
        let decision = OwnerDecision::new(choice, &saved.file, &saved.candidates);
        let json = serde_json::to_vec(&decision).map_err(|error| {
            ArchiveFsError::Database(format!("failed to write the decision: {error}"))
        })?;
        let changed = for_writing(&self.path)
            .map_err(failed)?
            .execute(
                "UPDATE dat_name_candidates SET decision_json = ?2, decided_at = ?3 \
                 WHERE archive_id = ?1 AND file_key = ?4",
                params![archive_id, json, now_utc_string(), saved.file],
            )
            .map_err(failed)?;
        Ok(changed == 1)
    }

    /// Takes the person's decision back: the game is asked about again.
    pub fn clear_name_decision(&mut self, archive_id: i64) -> Result<bool> {
        if self.name_candidates(archive_id)?.is_none() {
            return Ok(false);
        }
        let failed = |error| db_error("failed to take the decision back", error);
        let changed = for_writing(&self.path)
            .map_err(failed)?
            .execute(
                "UPDATE dat_name_candidates SET decision_json = NULL, decided_at = NULL \
                 WHERE archive_id = ?1 AND decision_json IS NOT NULL",
                params![archive_id],
            )
            .map_err(failed)?;
        Ok(changed == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::name_preference::CandidateKey;

    /// A library nothing was saved for (an older one, a restored backup, one
    /// an older EmuWiz was using meanwhile) has no file of names: every
    /// reader says "nothing saved", none fails, and none makes the file.
    /// Only a save does, and the library itself is never changed by any of
    /// it: same schema number, same tables.
    #[test]
    fn the_names_are_kept_beside_the_library_which_is_never_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite3");
        let names = name_decisions_path(&path);
        let mut db = Database::open_or_create(&path).unwrap();
        let schema = db.schema_version().unwrap();
        let tables = |db: &Database| -> Vec<String> {
            db.connection
                .prepare("SELECT type || ' ' || name FROM sqlite_schema ORDER BY 1")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let before = tables(&db);
        assert_eq!(db.all_name_candidates().unwrap(), Vec::new());
        assert_eq!(db.name_candidates(1).unwrap(), None);
        assert!(!db.set_name_decision(1, OwnerChoice::Deferred).unwrap());
        assert!(!db.clear_name_decision(1).unwrap());
        assert!(!names.exists(), "a read made the file");
        drop(db);
        let read_only = Database::open_read_only(&path).unwrap();
        assert_eq!(read_only.all_name_candidates().unwrap(), Vec::new());
        assert_eq!(read_only.name_candidates(1).unwrap(), None);
        drop(read_only);
        assert!(!names.exists(), "a read made the file");

        // A save makes the file (here for a game that is not in the
        // library, so no row is written).
        let mut db = Database::open_or_create(&path).unwrap();
        let none = db
            .save_name_candidates(&[(
                1,
                PathBuf::from("/nowhere/game.bin"),
                "k".into(),
                Vec::new(),
            )])
            .unwrap();
        assert_eq!(none, 0);
        assert!(names.exists());
        assert_eq!(db.all_name_candidates().unwrap(), Vec::new());
        // The library is as it was: what adding found games and its Undo
        // compare with the reviewed schema.
        assert_eq!(db.schema_version().unwrap(), schema);
        assert_eq!(tables(&db), before);
        assert!(
            !before
                .iter()
                .any(|name| name.contains("dat_name_candidates"))
        );
        db.require_discovery_import_schema().unwrap();
    }

    /// A library with one source folder and the games `files` (number, file
    /// name) in the folder `root`, each file written with its name as content.
    fn library(root: &Path, files: &[(i64, &str)]) -> Database {
        let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
        db.connection
            .execute(
                "INSERT INTO source_folders(id,path,first_seen_at,last_seen_in_config_at,last_scan_status) \
                 VALUES(1,?1,'2026-01-01','2026-01-01','success')",
                params![root.as_os_str().as_bytes()],
            )
            .unwrap();
        for (id, name) in files {
            std::fs::write(root.join(name), name.as_bytes()).unwrap();
            add(&mut db, root, *id, name);
        }
        db
    }

    fn add(db: &mut Database, root: &Path, id: i64, name: &str) {
        db.connection
            .execute(
                "INSERT INTO archives(id,source_folder_id,relative_path,absolute_path_cached,file_name_cached,\
                 archive_kind,display_name,normalized_name,first_seen_at,last_seen_at,created_at,updated_at) \
                 VALUES(?1,1,CAST(?2 AS BLOB),?3,CAST(?2 AS BLOB),'zip',?2,?2,\
                 '2026-01-01','2026-01-02','2026-01-01','2026-01-02')",
                params![id, name, root.join(name).as_os_str().as_bytes()],
            )
            .unwrap();
    }

    /// What an earlier EmuWiz does when it renames a game: the file moves
    /// and the library's row follows. It knows nothing of the names file.
    fn renamed_by_an_earlier_version(
        db: &mut Database,
        root: &Path,
        id: i64,
        from: &str,
        to: &str,
    ) {
        std::fs::rename(root.join(from), root.join(to)).unwrap();
        db.connection
            .execute(
                "UPDATE archives SET relative_path = CAST(?2 AS BLOB), absolute_path_cached = ?3, \
                 file_name_cached = CAST(?2 AS BLOB) WHERE id = ?1",
                params![id, to, root.join(to).as_os_str().as_bytes()],
            )
            .unwrap();
    }

    fn names(sha1: &str) -> Vec<NameCandidate> {
        ["list-a", "list-b"]
            .into_iter()
            .map(|source| NameCandidate {
                source_id: source.into(),
                catalogue: format!("Catalogue {source}"),
                entry_name: format!("Game as {source} names it"),
                size: Some(9),
                sha1: Some(sha1.into()),
                md5: None,
                crc: None,
                member: None,
            })
            .collect()
    }

    fn note(db: &mut Database, root: &Path, id: i64, name: &str, sha1: &str) -> usize {
        let path = root.join(name);
        let file = crate::dat::name_candidates::file_key(&path).unwrap();
        db.save_name_candidates(&[(id, path, file, names(sha1))])
            .unwrap()
    }

    fn use_first(db: &mut Database, id: i64) -> CandidateKey {
        let key = db.name_candidates(id).unwrap().unwrap().candidates[0].key();
        assert!(
            db.set_name_decision(id, OwnerChoice::Use(key.clone()))
                .unwrap()
        );
        key
    }

    /// Names without a checksum (a likely match), noted again after the
    /// drive only got another number: the decision stays. At another path,
    /// or with another size, it does not.
    #[test]
    fn a_decision_without_a_checksum_outlives_another_drive_number() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut db = library(root, &[(1, "one.zip")]);
        let path = root.join("one.zip");
        let now = crate::dat::name_candidates::file_key(&path).unwrap();
        let other_drive = |size_too: bool| {
            let mut fields: Vec<String> = now.split(':').map(str::to_owned).collect();
            fields[3] = "987654".into();
            if size_too {
                fields[0] = "1".into();
            }
            fields.join(":")
        };
        let likely: Vec<NameCandidate> = names("aa")
            .into_iter()
            .map(|one| NameCandidate { sha1: None, ..one })
            .collect();
        let save = |db: &mut Database, file: String| {
            let found = [(1, path.clone(), file, likely.clone())];
            assert_eq!(db.save_name_candidates(&found).unwrap(), 1);
        };
        for (size_too, kept) in [(false, true), (true, false)] {
            save(&mut db, other_drive(size_too));
            let connection = for_writing(&db.path).unwrap();
            let decision =
                OwnerDecision::new(OwnerChoice::KeepCurrent, &other_drive(size_too), &likely);
            connection
                .execute(
                    "UPDATE dat_name_candidates SET decision_json = ?1, decided_at = 't'",
                    params![serde_json::to_vec(&decision).unwrap()],
                )
                .unwrap();
            drop(connection);
            save(&mut db, now.clone());
            let saved = db.name_candidates(1).unwrap().unwrap();
            assert_eq!(saved.standing_decision().is_some(), kept, "{size_too}");
        }
    }

    /// Another file put in the game's place never takes its decision over,
    /// however often it is checked, with and without a checksum.
    #[test]
    fn a_replaced_file_never_takes_over_the_decision_on_a_later_check() {
        for checksum in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let mut db = library(root, &[(1, "one.zip")]);
            let path = root.join("one.zip");
            let check = |db: &mut Database, sha1: &str| {
                let file = crate::dat::name_candidates::file_key(&path).unwrap();
                let found = names(sha1)
                    .into_iter()
                    .map(|one| NameCandidate {
                        sha1: one.sha1.filter(|_| checksum),
                        ..one
                    })
                    .collect();
                db.save_name_candidates(&[(1, path.clone(), file, found)])
                    .unwrap();
                db.name_candidates(1)
                    .unwrap()
                    .unwrap()
                    .standing_decision()
                    .is_some()
            };
            assert!(!check(&mut db, "aa"));
            use_first(&mut db, 1);
            assert!(check(&mut db, "aa"), "the same file keeps it");
            std::fs::write(&path, b"another game with the same names").unwrap();
            for again in 0..3 {
                assert!(!check(&mut db, "bb"), "check {again}, {checksum}");
            }
        }
    }

    /// A damaged file of names stays damaged: the person is told what is not
    /// affected and which file to move away, and after that all goes on.
    #[test]
    fn a_damaged_file_of_names_says_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let db = library(dir.path(), &[(1, "one.zip")]);
        let names = name_decisions_path(&db.path);
        std::fs::write(&names, [b'x'; 8192]).unwrap();
        for said in [
            db.all_name_candidates().unwrap_err().to_string(),
            db.name_candidates(1).unwrap_err().to_string(),
        ] {
            assert!(said.contains("library are not affected"), "{said}");
            assert!(said.contains(&names.display().to_string()), "{said}");
        }
        std::fs::remove_file(&names).unwrap();
        assert!(db.all_name_candidates().unwrap().is_empty());
    }

    /// Owner, 2027-01-01: "complete the r15 -> r14 -> r15 compatibility
    /// test, including prevention of stale name decisions attaching to
    /// different games after rollback." What the earlier version may do to
    /// the library while this one is away, and what is found on return:
    /// a renamed game keeps its decision; a game that was removed takes its
    /// decision with it, also when its number or its path is given to
    /// another game; a game added meanwhile has none.
    #[test]
    fn a_decision_follows_its_game_through_a_rename_and_never_attaches_to_another() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut db = library(root, &[(1, "one.zip"), (2, "two.zip"), (3, "three.zip")]);
        for (id, name, sha1) in [
            (1, "one.zip", "aa"),
            (2, "two.zip", "bb"),
            (3, "three.zip", "cc"),
        ] {
            assert_eq!(note(&mut db, root, id, name, sha1), 1);
        }
        let chosen: CandidateKey = use_first(&mut db, 1);
        use_first(&mut db, 2);
        use_first(&mut db, 3);
        drop(db);

        // The earlier version, on the same library. It never opens the file
        // of names, and what it does needs nothing from it.
        let mut earlier = Database::open_or_create(root.join("library.sqlite3")).unwrap();
        earlier.require_discovery_import_schema().unwrap();
        // 1: renamed.
        renamed_by_an_earlier_version(&mut earlier, root, 1, "one.zip", "One (Europe).zip");
        // 2: removed, and ANOTHER game put at its path under its number.
        earlier
            .connection
            .execute("DELETE FROM archives WHERE id = 2", [])
            .unwrap();
        std::fs::remove_file(root.join("two.zip")).unwrap();
        std::fs::write(root.join("two.zip"), b"a different game entirely").unwrap();
        add(&mut earlier, root, 2, "two.zip");
        // 3: removed; its number given to a new game elsewhere.
        earlier
            .connection
            .execute("DELETE FROM archives WHERE id = 3", [])
            .unwrap();
        std::fs::write(root.join("new.zip"), b"new").unwrap();
        add(&mut earlier, root, 3, "new.zip");
        // 4: a game added meanwhile.
        std::fs::write(root.join("four.zip"), b"four").unwrap();
        add(&mut earlier, root, 4, "four.zip");
        drop(earlier);

        // Back: read as a page reads it, the library opened read-only.
        let db = Database::open_read_only(root.join("library.sqlite3")).unwrap();
        let all = db.all_name_candidates().unwrap();
        assert_eq!(
            all.iter().map(|one| one.archive_id).collect::<Vec<_>>(),
            vec![1],
            "only the renamed game: nothing of the removed ones shows for another game"
        );
        // Asked for some games, no other game's file is looked at: one may
        // be on a drive that does not answer.
        let looked = || crate::dat::name_candidates::LOOKED_AT.take();
        let at = |name: &str| std::collections::HashSet::from([root.join(name)]);
        looked();
        assert_eq!(db.name_candidates_at(&at("One (Europe).zip")).unwrap(), all);
        assert_eq!(looked(), [root.join("One (Europe).zip")]);
        assert_eq!(db.name_candidates_at(&at("four.zip")).unwrap(), []);
        assert!(looked().is_empty());
        let one = &all[0];
        assert_eq!(
            one.path,
            root.join("One (Europe).zip"),
            "with the path it has now"
        );
        assert_eq!(one.chosen().map(NameCandidate::key), Some(chosen.clone()));
        for id in [2, 3, 4] {
            assert_eq!(db.name_candidates(id).unwrap(), None, "game {id}");
        }
        drop(db);

        // A decision for one of them attaches to nothing either.
        let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
        assert!(!db.set_name_decision(2, OwnerChoice::KeepCurrent).unwrap());
        // The next check notes the renamed game's names again (the same
        // bytes, its entry changed by the rename): the decision is kept.
        assert_eq!(note(&mut db, root, 1, "One (Europe).zip", "aa"), 1);
        let again = db.name_candidates(1).unwrap().unwrap();
        assert_eq!(again.chosen().map(NameCandidate::key), Some(chosen.clone()));
        // It notes the different game at number 2: its own names, no
        // decision from the game that was there.
        assert_eq!(note(&mut db, root, 2, "two.zip", "dd"), 1);
        let other = db.name_candidates(2).unwrap().unwrap();
        assert_eq!(other.standing_decision(), None);
        // The game that was number 3 is found again under a new number,
        // the same bytes in a new file: its decision comes back to it, and
        // only to it.
        std::fs::write(root.join("three-again.zip"), b"three.zip").unwrap();
        add(&mut db, root, 9, "three-again.zip");
        assert_eq!(note(&mut db, root, 9, "three-again.zip", "cc"), 1);
        assert!(db.name_candidates(9).unwrap().unwrap().chosen().is_some());
        assert_eq!(db.name_candidates(3).unwrap(), None);
        assert_eq!(note(&mut db, root, 3, "new.zip", "ee"), 1);
        assert_eq!(
            db.name_candidates(3).unwrap().unwrap().standing_decision(),
            None
        );
    }

    /// A game renamed outside EmuWiz: a scan marks the old number missing
    /// and lists the file under a new one. The decision goes with the file.
    /// A copy with the same bytes does not take it from a game whose drive
    /// is only away.
    #[test]
    fn a_decision_follows_a_file_renamed_outside_emuwiz_to_its_new_number() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut db = library(root, &[(1, "one.zip"), (2, "two.zip")]);
        note(&mut db, root, 1, "one.zip", "aa");
        note(&mut db, root, 2, "two.zip", "bb");
        let chosen = use_first(&mut db, 1);
        use_first(&mut db, 2);

        std::fs::rename(root.join("one.zip"), root.join("moved.zip")).unwrap();
        add(&mut db, root, 7, "moved.zip");
        assert_eq!(db.name_candidates(7).unwrap(), None, "not noted yet");
        assert_eq!(note(&mut db, root, 7, "moved.zip", "aa"), 1);
        let moved = db.name_candidates(7).unwrap().unwrap();
        assert_eq!(moved.chosen().map(NameCandidate::key), Some(chosen));
        assert_eq!(db.name_candidates(1).unwrap(), None, "in one place only");

        // Game 2 cannot be looked at; a copy of it is noted elsewhere.
        std::fs::rename(root.join("two.zip"), root.join("away")).unwrap();
        std::fs::write(root.join("copy.zip"), b"two.zip").unwrap();
        add(&mut db, root, 8, "copy.zip");
        assert_eq!(note(&mut db, root, 8, "copy.zip", "bb"), 1);
        let copy = db.name_candidates(8).unwrap().unwrap();
        assert_eq!(copy.standing_decision(), None);
        std::fs::rename(root.join("away"), root.join("two.zip")).unwrap();
        assert!(db.name_candidates(2).unwrap().unwrap().chosen().is_some());
    }

    /// A library backup takes the decisions along. After a restore each one
    /// is put back with its very file only; what is there for its game wins.
    #[test]
    fn a_library_backup_takes_the_decisions_along_and_a_restore_applies_only_matching_ones() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut db = library(
            root,
            &[
                (1, "one.zip"),
                (2, "two.zip"),
                (3, "three.zip"),
                (4, "four.zip"),
            ],
        );
        for (id, name) in [
            (1, "one.zip"),
            (2, "two.zip"),
            (3, "three.zip"),
            (4, "four.zip"),
        ] {
            note(&mut db, root, id, name, &format!("a{id}"));
        }
        use_first(&mut db, 1);
        use_first(&mut db, 2);
        use_first(&mut db, 3);
        let path = root.join("library.sqlite3");
        let backup = create_verified_library_backup(&path, "test")
            .unwrap()
            .backup_path;
        let copy = name_decisions_path(&backup);
        assert!(copy.is_file());
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&copy).unwrap().permissions())
                & 0o777,
            0o600
        );

        // Since the backup: the file of names is lost, game 1 is decided
        // otherwise, game 3's file is replaced by a different one.
        fs::remove_file(name_decisions_path(&path)).unwrap();
        note(&mut db, root, 1, "one.zip", "a1");
        assert!(db.set_name_decision(1, OwnerChoice::KeepCurrent).unwrap());
        fs::remove_file(root.join("three.zip")).unwrap();
        fs::write(root.join("three.zip"), b"another game altogether").unwrap();

        let done = restore(&path, &backup).unwrap();
        assert_eq!(
            done,
            RestoredDecisions {
                put_back: 1,
                not_applied: 1
            }
        );
        assert!(done.sentence().contains("not applied for 1 game,"));
        let decision = |db: &Database, id| {
            db.name_candidates(id)
                .unwrap()
                .and_then(|saved| saved.standing_decision().map(|one| one.choice.clone()))
        };
        assert_eq!(
            decision(&db, 1),
            Some(OwnerChoice::KeepCurrent),
            "the later one"
        );
        assert!(matches!(decision(&db, 2), Some(OwnerChoice::Use(_))));
        assert_eq!(db.name_candidates(3).unwrap(), None, "another file");
        assert_eq!(decision(&db, 4), None);
        assert!(
            db.name_candidates(4).unwrap().is_some(),
            "names, no decision"
        );
        // Once more changes nothing.
        assert_eq!(restore(&path, &backup).unwrap().put_back, 0);
    }

    /// The system can give a drive another number each time. At the same
    /// path the same file is still the same file; anywhere else it is not
    /// taken for it on that evidence.
    #[test]
    fn a_drive_with_another_number_keeps_its_decisions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut db = library(root, &[(1, "one.zip")]);
        note(&mut db, root, 1, "one.zip", "aa");
        use_first(&mut db, 1);
        let key = crate::dat::name_candidates::file_key(&root.join("one.zip")).unwrap();
        let mut fields: Vec<&str> = key.split(':').collect();
        fields[3] = "99999";
        let other_drive = fields.join(":");
        for_writing(&root.join("library.sqlite3"))
            .unwrap()
            .execute(
                "UPDATE dat_name_candidates SET file_key = ?1, \
                 decision_json = CAST(replace(CAST(decision_json AS TEXT), ?2, ?1) AS BLOB)",
                params![other_drive, key],
            )
            .unwrap();
        assert!(db.name_candidates(1).unwrap().unwrap().chosen().is_some());
        renamed_by_an_earlier_version(&mut db, root, 1, "one.zip", "moved.zip");
        assert_eq!(db.name_candidates(1).unwrap(), None);
    }

    #[test]
    fn one_file_is_told_from_another_by_what_a_rename_leaves_alone() {
        assert!(same_file(
            "9:100.000000001:200.5:64:7",
            "9:100.000000001:999.9:64:7"
        ));
        for other in [
            "8:100.000000001:200.5:64:7",
            "9:100.000000002:200.5:64:7",
            "9:100.000000001:200.5:65:7",
            "9:100.000000001:200.5:64:8",
            "",
            "9:100",
        ] {
            assert!(!same_file("9:100.000000001:200.5:64:7", other), "{other}");
        }
    }
}

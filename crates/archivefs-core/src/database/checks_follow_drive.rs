//! Saved checks when the drive of a source folder got another device number
//! (a restart, or plugging it in again, can do that).
//!
//! A saved check names the file that was hashed by device, inode, size and
//! times. Under another number every check on the drive reads "not current",
//! and every game would be read again. When the person confirms the folder,
//! and the recorded folder proves that it is the same drive
//! ([`SourceRootBinding::same_storage`]: inode, filesystem type and the
//! filesystem's own identity), the old number means the new one: it is
//! replaced in the checks under that folder. This is the only time both
//! numbers are known.
//!
//! Only the number is replaced, and only where it is exactly the old one. No
//! game is read or looked at: whether a check is still current is decided
//! afterwards by the same comparison as ever, so a file changed since stays
//! "not current", confirmed folder or not. An unproven drive changes nothing.
//! The history of earlier checks keeps what it recorded.
//!
//! A check that already has the new number is left alone: background checking
//! does not wait for the confirmation, so games read since the restart have it.
//! Should it be from another drive that once had that number, it still names
//! that drive's inode and times, and never passes for the file here now.
//!
//! A large folder has a hundred thousand checks, and nobody else can write to
//! the library while they are changed. So the work is in three steps:
//!
//! 1. Without a lock, the records that will change are copied, as they are, to
//!    a file beside the library ([`unfinished_path`]): a line with the folder
//!    and the two numbers, then a line per record with its table, its key, its
//!    game and its old value, which is all that putting it back needs.
//! 2. They are changed in small transactions, each record only where it is
//!    still exactly what was copied. Before each transaction the drive is
//!    looked at again, and after it others get their turn.
//! 3. The caller confirms the folder, and [`finish`] gives the file its final
//!    name ([`copy_path`]), where it replaces the one of the change before.
//!
//! Interrupted, the folder still has its old number on record: the next
//! confirmation adds what is new to the unfinished file and changes the rest.
//! Should the drive have yet another number by then, the unfinished file tells
//! which one the first part got. So a record can be in the file twice; the
//! later line is the newer value. Put back by hand, `facts_json` has to be
//! written as a BLOB; as text it is a record that cannot be read.
//!
//! The old number stands only in the folder's record, and confirming replaces
//! it. So whatever may pass (a busy library, another EmuWiz at the same work,
//! a folder that changed) stops the confirmation, to be tried again. Without
//! a copy (no space, a file that cannot be written, an unfinished file that
//! cannot be read) or without proof, no check is changed; the folder is
//! confirmed and its games are checked again.
use super::*;
use crate::catalogue_health::{SavedChecks, SourceRebindReview, SourceRootBinding};
use crate::identity_source::hashing::FileFingerprint;
use rusqlite::types::ValueRef;
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt;

/// The tables with saved facts (`facts_json`), and their key.
const FACTS: [(&str, &str); 2] = [
    ("library_dat_identities", "id"),
    ("dat_catalogue_set_no_matches", "archive_id"),
];
const IDENTITY: &str = "verified_identity_facts";

/// Records read in one go. Reading, too, keeps others from committing.
const READ_RECORDS: i64 = 1000;

/// One transaction ends after so many records or so much time.
const BATCH_RECORDS: usize = 2000;
const BATCH_TIME: Duration = Duration::from_millis(200);

/// SQLite asks again after at most 100 ms, so whoever waits gets the library.
const OTHERS_TURN: Duration = Duration::from_millis(120);

/// Space that stays free beside the copy, as for a backup of the library.
const SPARE_BYTES: u64 = 512 * 1024 * 1024;

type Hash = [u8; 32];

/// A record that names a file by an old number.
struct Found {
    was: Was,
    key: i64,
    archive: i64,
}

/// Its value when it was copied.
enum Was {
    /// In the table of this index in [`FACTS`].
    Facts(usize, Hash),
    /// The number in [`IDENTITY`].
    Device(u64),
}

/// Why no check can be changed.
enum Failure {
    /// It stays that way: the folder is confirmed, its games checked again.
    Answer(SavedChecks),
    /// It may pass: the folder is not confirmed.
    TryAgain(ArchiveFsError),
}

impl From<SavedChecks> for Failure {
    fn from(answer: SavedChecks) -> Self {
        Self::Answer(answer)
    }
}

fn review_again() -> Failure {
    Failure::TryAgain(ArchiveFsError::Database(
        crate::catalogue_health::REBIND_REVIEW_AGAIN.into(),
    ))
}

fn try_again(error: &dyn std::fmt::Display) -> Failure {
    Failure::TryAgain(ArchiveFsError::Database(format!(
        "The saved checks of this folder could not be carried over just now, so it was not \
         confirmed. Try again in a moment. If this stays, restart EmuWiz: it offers a repair \
         when a change to the library was cut off ({error})"
    )))
}

/// What became of the checks before the folder is confirmed.
pub(crate) struct Carried {
    pub(crate) checks: SavedChecks,
    /// Games whose checks have the new number now.
    pub(crate) games: usize,
    /// Do not confirm, for this reason.
    pub(crate) not_now: Option<ArchiveFsError>,
    /// Held until the folder is confirmed: nobody else does this work.
    lock: Option<fs::File>,
}

/// Steps 1 and 2 for a folder the person confirmed.
pub(crate) fn carry(database: &mut Database, review: &SourceRebindReview) -> Carried {
    let mut carried = Carried {
        checks: SavedChecks::None,
        games: 0,
        not_now: None,
        lock: None,
    };
    let mut games = BTreeSet::new();
    match carry_locked(database, review, &mut carried.lock, &mut games) {
        Ok(0) if games.is_empty() => {}
        Ok(0) => carried.checks = SavedChecks::Kept(games.len()),
        Ok(unreadable) => {
            carried.checks = SavedChecks::KeptReadable {
                games: games.len(),
                unreadable,
            }
        }
        Err(Failure::Answer(checks)) => carried.checks = checks,
        Err(Failure::TryAgain(error)) => carried.not_now = Some(error),
    }
    carried.games = games.len();
    carried
}

/// How many records could not be read. They stay as they are.
fn carry_locked(
    database: &mut Database,
    review: &SourceRebindReview,
    lock: &mut Option<fs::File>,
    games: &mut BTreeSet<i64>,
) -> std::result::Result<usize, Failure> {
    let Some(recorded) = review
        .recorded
        .as_ref()
        .filter(|known| known.device != review.current.device)
    else {
        return Ok(0);
    };
    // Before that there were no such records.
    if schema_version(&database.connection).map_err(|error| try_again(&error))? < 29 {
        return Ok(0);
    }
    let library = database.path.clone();
    // A file of its own that is never renamed. Where it cannot be made, the
    // copy cannot either.
    *lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(lock_path(&library))
        .ok();
    if let Some(file) = lock {
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                return Err(Failure::TryAgain(ArchiveFsError::Database(
                    "another EmuWiz window is confirming a folder right now, so this one was not \
                     confirmed. Try again when it is done"
                        .into(),
                )));
            }
            Err(fs::TryLockError::Error(_)) => *lock = None,
        }
    }
    // Looked at again under the lock. The confirmation itself would accept a
    // folder in which only fewer of the games are found than was shown.
    if !database
        .review_source_rebind(review.source_id)
        .is_ok_and(|again| again.says_the_same_as(review))
    {
        return Err(review_again());
    }
    let mut drive =
        Drive::of(&database.connection, review, recorded).map_err(|error| try_again(&error))?;
    if !recorded.same_storage(&review.current) {
        // One is enough to know.
        drive.read(&database.connection, |_, _| {
            Err(SavedChecks::DriveNotProven.into())
        })?;
        return Ok(0);
    }
    if lock.is_none() {
        return Err(SavedChecks::NotCopied.into());
    }
    let found = drive.copy_beside(&database.connection, &library)?;
    drive.change(&mut database.connection, &found, games)?;
    Ok(drive.unreadable.get())
}

/// Step 3, after the folder was confirmed: the copy is complete and has its
/// final name. Should this fail, the next change adds to the unfinished one.
pub(crate) fn finish(library: &Path, source: i64, carried: &Carried) {
    if carried.lock.is_some()
        && !matches!(
            carried.checks,
            SavedChecks::NotCopied | SavedChecks::DamagedCopy(_)
        )
    {
        let _ = fs::rename(unfinished_path(library, source), copy_path(library, source));
    }
}

/// The folder, and the two numbers of its drive.
struct Drive<'a> {
    source: i64,
    root: &'a Path,
    /// The folder's record in the library, and what the folder is on.
    recorded: String,
    current: &'a SourceRootBinding,
    /// Other drives mounted inside the folder: never part of it.
    nested: Vec<PathBuf>,
    /// The number on record, and those an interrupted change gave since.
    old: Vec<u64>,
    now: u64,
    /// Records that [`Self::read`] could not make sense of.
    unreadable: Cell<usize>,
}

impl<'a> Drive<'a> {
    fn of(
        connection: &Connection,
        review: &'a SourceRebindReview,
        recorded: &SourceRootBinding,
    ) -> Result<Self> {
        let nested = connection
            .prepare(
                "SELECT CAST(relative_path AS BLOB) FROM source_nested_boundaries \
                 WHERE source_folder_id=?1",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([review.source_id], |r| r.get::<_, Vec<u8>>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|e| db_error("read the drives inside the folder", e))?
            .into_iter()
            .map(|relative| review.path.join(OsString::from_vec(relative)))
            .collect();
        Ok(Self {
            source: review.source_id,
            root: &review.path,
            recorded: serde_json::to_string(recorded)
                .map_err(|e| ArchiveFsError::Database(e.to_string()))?,
            current: &review.current,
            nested,
            old: vec![recorded.device],
            now: review.current.device,
            unreadable: Cell::new(0),
        })
    }

    /// Every record that names the old number, a thousand rows at a time;
    /// `each` gets the record and its line for the copy.
    fn read(
        &self,
        connection: &Connection,
        mut each: impl FnMut(Found, String) -> std::result::Result<(), Failure>,
    ) -> std::result::Result<(), Failure> {
        let failed = |error: rusqlite::Error| try_again(&error);
        for (table, (name, key)) in FACTS.iter().enumerate() {
            // CROSS JOIN: by the key, so that every part starts where the last ended.
            let sql = format!(
                "SELECT t.{key},t.archive_id,t.facts_json FROM {name} t \
                 CROSS JOIN archives a ON a.id=t.archive_id \
                 WHERE a.source_folder_id=?1 AND t.{key}>?2 ORDER BY t.{key} LIMIT ?3"
            );
            let mut last = i64::MIN;
            loop {
                let rows: Vec<(i64, i64, Option<Vec<u8>>)> = connection
                    .prepare(&sql)
                    .and_then(|mut statement| {
                        statement
                            .query_map(params![self.source, last, READ_RECORDS], |r| {
                                Ok((r.get(0)?, r.get(1)?, blob(r, 2)?))
                            })?
                            .collect()
                    })
                    .map_err(failed)?;
                let Some(row) = rows.last() else { break };
                last = row.0;
                for (key, archive, stored) in rows {
                    let old = match stored.as_deref().map(|stored| self.renumbered(stored)) {
                        Some(Ok(None)) => continue,
                        Some(Ok(Some(_))) => stored.and_then(|old| String::from_utf8(old).ok()),
                        // One bad record is no reason to stop for.
                        None | Some(Err(Unreadable)) => None,
                    };
                    let Some(old) = old else {
                        self.unreadable.set(self.unreadable.get() + 1);
                        continue;
                    };
                    let hash = hash_of(old.as_bytes());
                    let line = serde_json::json!({
                        "table": name, "key": key, "archive_id": archive, "facts_json": old
                    });
                    each(
                        Found {
                            was: Was::Facts(table, hash),
                            key,
                            archive,
                        },
                        line.to_string(),
                    )?;
                }
            }
        }
        for &old in &self.old {
            let mut last = i64::MIN;
            loop {
                let rows: Vec<(i64, i64, Option<Vec<u8>>)> = connection
                    .prepare(
                        "SELECT f.id,f.archive_id,a.absolute_path_cached \
                     FROM verified_identity_facts f CROSS JOIN archives a ON a.id=f.archive_id \
                     WHERE a.source_folder_id=?1 AND f.file_device=?2 AND f.id>?3 \
                     ORDER BY f.id LIMIT ?4",
                    )
                    .and_then(|mut statement| {
                        statement
                            .query_map(params![self.source, old as i64, last, READ_RECORDS], |r| {
                                Ok((r.get(0)?, r.get(1)?, blob(r, 2)?))
                            })?
                            .collect()
                    })
                    .map_err(failed)?;
                let Some(row) = rows.last() else { break };
                last = row.0;
                for (key, archive, path) in rows {
                    let Some(path) = path else {
                        self.unreadable.set(self.unreadable.get() + 1);
                        continue;
                    };
                    if !self.holds(Path::new(OsStr::from_bytes(&path))) {
                        continue;
                    }
                    let line = serde_json::json!({
                        "table": IDENTITY, "key": key, "archive_id": archive, "file_device": old
                    });
                    each(
                        Found {
                            was: Was::Device(old),
                            key,
                            archive,
                        },
                        line.to_string(),
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Step 1. Nothing in the library was changed when this fails. The records
    /// it returns are all in the unfinished file, written and read back.
    fn copy_beside(
        &mut self,
        connection: &Connection,
        library: &Path,
    ) -> std::result::Result<Vec<Found>, Failure> {
        let folder = library.parent().ok_or(SavedChecks::NotCopied)?;
        // One name, so that an interrupted one is written over and not left.
        let part = beside(library, self.source, ".part");
        let file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&part)
            .map_err(|_| SavedChecks::NotCopied)?;
        let written = self.write_copy(connection, library, folder, &part, &file);
        if !matches!(written, Ok((_, true))) {
            let _ = fs::remove_file(&part);
        }
        written.map(|(found, _)| found)
    }

    /// The records, and whether `part` became the unfinished file (it does not
    /// when that one already has them all).
    fn write_copy(
        &mut self,
        connection: &Connection,
        library: &Path,
        folder: &Path,
        part: &Path,
        file: &fs::File,
    ) -> std::result::Result<(Vec<Found>, bool), Failure> {
        let failed = |_| SavedChecks::NotCopied;
        let unfinished = unfinished_path(library, self.source);
        let mut out = Copy {
            out: BufWriter::new(file),
            hash: Sha256::new(),
            unchecked: 0,
            folder,
        };
        out.space()?;
        let known = self.take_over(&unfinished, &mut out)?;
        let heading = serde_json::json!({
            "folder": self.root.to_string_lossy(),
            "source_folder_id": self.source,
            "recorded": self.recorded,
            "old_number": self.old[0],
            "new_number": self.now,
        })
        .to_string();
        out.line(&heading)?;
        // Another number is news even when every record is known already.
        let mut new = !known.contains(&hash_of(heading.as_bytes()));
        let mut found = Vec::new();
        self.read(connection, |record, line| {
            if !known.contains(&hash_of(line.as_bytes())) {
                out.line(&line)?;
                new = true;
            }
            found.push(record);
            Ok(())
        })?;
        if found.is_empty() || !new {
            return Ok((found, false));
        }
        out.out.flush().map_err(failed)?;
        file.sync_all().map_err(failed)?;
        let expected: Hash = out.hash.finalize().into();
        let mut again = BufReader::new(fs::File::open(part).map_err(failed)?);
        let mut hash = Sha256::new();
        loop {
            let bytes = again.fill_buf().map_err(failed)?;
            if bytes.is_empty() {
                break;
            }
            hash.update(bytes);
            let read = bytes.len();
            again.consume(read);
        }
        if Hash::from(hash.finalize()) != expected {
            return Err(SavedChecks::NotCopied.into());
        }
        fs::rename(part, &unfinished).map_err(failed)?;
        fs::File::open(folder)
            .and_then(|folder| folder.sync_all())
            .map_err(failed)?;
        Ok((found, true))
    }

    /// Copies the unfinished file of an interrupted change to `out`, line by
    /// line. The hashes of its lines; an error when it is not one of this
    /// folder in every line, or damaged. What the same change had already
    /// carried has the number it gave, so that is an old number too.
    fn take_over(
        &mut self,
        unfinished: &Path,
        out: &mut Copy<'_>,
    ) -> std::result::Result<HashSet<Hash>, SavedChecks> {
        let damaged = || SavedChecks::DamagedCopy(unfinished.to_path_buf());
        let mut known = HashSet::new();
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(unfinished)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(known),
            Err(_) => return Err(damaged()),
        };
        let mut lines = BufReader::new(file);
        let mut line = String::new();
        let mut first = true;
        while lines.read_line(&mut line).map_err(|_| damaged())? > 0 {
            let text = line.strip_suffix('\n').ok_or_else(damaged)?;
            let value: serde_json::Value = serde_json::from_str(text).map_err(|_| damaged())?;
            let heading = value["source_folder_id"].as_i64() == Some(self.source)
                && value["old_number"].is_u64();
            let record = value["table"].is_string()
                && value["key"].is_i64()
                && value["archive_id"].is_i64()
                && (value["facts_json"].is_string() || value["file_device"].is_u64());
            if !(heading || record && !first) {
                return Err(damaged());
            }
            if heading && value["recorded"].as_str() == Some(&self.recorded) {
                let gave = value["new_number"].as_u64().ok_or_else(damaged)?;
                if gave != self.now && !self.old.contains(&gave) {
                    self.old.push(gave);
                }
            }
            first = false;
            known.insert(hash_of(text.as_bytes()));
            out.line(text)?;
            line.clear();
        }
        // An empty file is not one that was written here.
        if first {
            return Err(damaged());
        }
        Ok(known)
    }

    /// Step 2. `games` are those that were changed, also when it ends early.
    fn change(
        &self,
        connection: &mut Connection,
        found: &[Found],
        games: &mut BTreeSet<i64>,
    ) -> std::result::Result<(), Failure> {
        let mut done = 0;
        while done < found.len() {
            if done > 0 {
                std::thread::sleep(OTHERS_TURN);
            }
            if SourceRootBinding::inspect(self.root).as_ref() != Some(self.current) {
                return Err(review_again());
            }
            let (records, changed) = self
                .batch(connection, &found[done..])
                .map_err(|error| try_again(&error))?
                .ok_or_else(review_again)?;
            done += records;
            games.extend(changed);
            #[cfg(test)]
            test_after_batch();
        }
        Ok(())
    }

    /// One small transaction: how many of `found` were looked at, and the
    /// games that were changed. `None` when the folder's record in the library
    /// is no longer the reviewed one.
    fn batch(
        &self,
        connection: &mut Connection,
        found: &[Found],
    ) -> Result<Option<(usize, Vec<i64>)>> {
        let failed = |e| db_error("keep a saved check", e);
        let tx = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(failed)?;
        let started = Instant::now();
        let recorded: Option<String> = tx
            .query_row(
                "SELECT b.root_identity_json FROM source_scan_bindings b \
                 JOIN source_folders s ON s.id=b.source_folder_id \
                 WHERE s.id=?1 AND s.path=?2 AND s.removed_from_config_at IS NULL",
                params![self.source, self.root.as_os_str().as_bytes()],
                |r| r.get(0),
            )
            .optional()
            .map_err(failed)?;
        if recorded.as_ref() != Some(&self.recorded) {
            return Ok(None);
        }
        let (mut looked_at, mut games) = (0, Vec::new());
        let mut statements = Statements::of(&tx).map_err(failed)?;
        for record in found.iter().take(batch_records()) {
            if self.change_one(&mut statements, record).map_err(failed)? {
                games.push(record.archive);
            }
            looked_at += 1;
            if started.elapsed() > BATCH_TIME {
                break;
            }
        }
        drop(statements);
        tx.commit().map_err(failed)?;
        Ok(Some((looked_at, games)))
    }

    /// Whether the record was still what was copied, and has the new number now.
    fn change_one(&self, on: &mut Statements<'_>, record: &Found) -> rusqlite::Result<bool> {
        let (table, hash) = match &record.was {
            Was::Facts(table, hash) => (*table, hash),
            Was::Device(old) => {
                let changed = on.device.execute(params![
                    self.now as i64,
                    record.key,
                    record.archive,
                    *old as i64
                ])?;
                return Ok(changed == 1);
            }
        };
        let stored = on.read[table]
            .query_row(params![record.key, record.archive], |r| blob(r, 0))
            .optional()?
            .flatten();
        let Some(new) = stored
            .filter(|stored| hash_of(stored) == *hash)
            .and_then(|stored| self.renumbered(&stored).ok().flatten())
        else {
            return Ok(false);
        };
        Ok(on.write[table].execute(params![new, record.key])? == 1)
    }

    /// Whether `path` is on the drive of the folder, by its place.
    fn holds(&self, path: &Path) -> bool {
        path.starts_with(self.root) && !self.nested.iter().any(|drive| path.starts_with(drive))
    }

    /// `stored` with the new number for every recorded file under the folder
    /// that has an old one; `None` when there is none.
    fn renumbered(&self, stored: &[u8]) -> std::result::Result<Option<Vec<u8>>, Unreadable> {
        let mut facts: serde_json::Value =
            serde_json::from_slice(stored).map_err(|_| Unreadable)?;
        let (mut changed, mut unreadable) = (false, false);
        let mut files: Vec<&mut serde_json::Value> = Vec::new();
        for (name, value) in facts.as_object_mut().ok_or(Unreadable)? {
            match name.as_str() {
                "audit_file" => files.push(value),
                "disc_members" => files.extend(value.as_array_mut().into_iter().flatten()),
                _ => {}
            }
        }
        for file in files.into_iter().filter(|file| !file.is_null()) {
            let Ok(known) = serde_json::from_value::<FileFingerprint>(file.clone()) else {
                unreadable = true;
                continue;
            };
            let old = known
                .object
                .is_some_and(|object| self.old.contains(&object.device));
            if old && self.holds(&known.path) {
                file["object"]["device"] = self.now.into();
                changed = true;
            }
        }
        match (changed, unreadable) {
            (_, true) => Err(Unreadable),
            (false, false) => Ok(None),
            (true, false) => serde_json::to_vec(&facts).map(Some).map_err(|_| Unreadable),
        }
    }
}

/// A record that is not what EmuWiz writes. It proves nothing and stays as it is.
struct Unreadable;

/// The value of a column that holds bytes; `None` when it holds something else.
fn blob(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<Option<Vec<u8>>> {
    Ok(match row.get_ref(column)? {
        ValueRef::Blob(bytes) => Some(bytes.to_vec()),
        _ => None,
    })
}

/// What one transaction reads and writes, by the index in [`FACTS`].
struct Statements<'a> {
    read: [rusqlite::Statement<'a>; 2],
    write: [rusqlite::Statement<'a>; 2],
    device: rusqlite::Statement<'a>,
}

impl<'a> Statements<'a> {
    fn of(tx: &'a Connection) -> rusqlite::Result<Self> {
        let read = |(name, key): (&str, &str)| {
            tx.prepare(&format!(
                "SELECT facts_json FROM {name} WHERE {key}=?1 AND archive_id=?2"
            ))
        };
        let write = |(name, key): (&str, &str)| {
            tx.prepare(&format!("UPDATE {name} SET facts_json=?1 WHERE {key}=?2"))
        };
        Ok(Self {
            read: [read(FACTS[0])?, read(FACTS[1])?],
            write: [write(FACTS[0])?, write(FACTS[1])?],
            device: tx.prepare(
                "UPDATE verified_identity_facts SET file_device=?1 \
                 WHERE id=?2 AND archive_id=?3 AND file_device=?4",
            )?,
        })
    }
}

/// The copy while it is written.
struct Copy<'a> {
    out: BufWriter<&'a fs::File>,
    hash: Sha256,
    /// Bytes since the free space was last looked at.
    unchecked: usize,
    folder: &'a Path,
}

impl Copy<'_> {
    fn space(&self) -> std::result::Result<(), SavedChecks> {
        match free_bytes(self.folder) {
            Ok(free) if free >= SPARE_BYTES => Ok(()),
            Ok(_) => Err(SavedChecks::NoSpace),
            Err(_) => Err(SavedChecks::NotCopied),
        }
    }

    fn line(&mut self, text: &str) -> std::result::Result<(), SavedChecks> {
        for bytes in [text.as_bytes(), b"\n"] {
            self.out
                .write_all(bytes)
                .map_err(|_| SavedChecks::NotCopied)?;
            self.hash.update(bytes);
        }
        self.unchecked += text.len();
        if self.unchecked > 16 * 1024 * 1024 {
            self.unchecked = 0;
            self.space()?;
        }
        Ok(())
    }
}

fn hash_of(bytes: &[u8]) -> Hash {
    Sha256::digest(bytes).into()
}

fn beside(library: &Path, source: i64, state: &str) -> PathBuf {
    let mut name = library.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".before-drive-number-{source}{state}.jsonl"));
    library.with_file_name(name)
}

/// Where the copy for the last completed change of the folder `source` lies.
pub(super) fn copy_path(library: &Path, source: i64) -> PathBuf {
    beside(library, source, "")
}

/// Where the copy lies until the folder is confirmed.
pub(super) fn unfinished_path(library: &Path, source: i64) -> PathBuf {
    beside(library, source, ".unfinished")
}

/// One for the library: held by the EmuWiz that carries checks over.
pub(super) fn lock_path(library: &Path) -> PathBuf {
    let mut name = library.file_name().unwrap_or_default().to_os_string();
    name.push(".before-drive-number.lock");
    library.with_file_name(name)
}

fn free_bytes(folder: &Path) -> std::result::Result<u64, String> {
    #[cfg(test)]
    if let Some(free) = TEST_FREE_BYTES.get() {
        return Ok(free);
    }
    crate::archive_workflow::available_bytes(folder)
}

fn batch_records() -> usize {
    #[cfg(test)]
    if let Some(records) = TEST_BATCH_RECORDS.get() {
        return records;
    }
    BATCH_RECORDS
}

#[cfg(test)]
type AfterBatch = Box<dyn FnMut()>;

#[cfg(test)]
thread_local! {
    pub(super) static TEST_FREE_BYTES: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
    pub(super) static TEST_BATCH_RECORDS: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    pub(super) static TEST_AFTER_BATCH: std::cell::RefCell<Option<AfterBatch>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn test_after_batch() {
    TEST_AFTER_BATCH.with_borrow_mut(|then| {
        if let Some(then) = then {
            then();
        }
    });
}

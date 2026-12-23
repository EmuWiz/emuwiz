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
//! Without a copy (no space, or an unfinished file that cannot be read) no
//! check is changed; the folder is confirmed and its games are checked again.
use super::*;
use crate::catalogue_health::{SavedChecks, SourceRebindReview, SourceRootBinding};
use crate::identity_source::hashing::FileFingerprint;
use sha2::{Digest, Sha256};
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

/// A record that names a file by the old number.
struct Found {
    /// Index in [`FACTS`] and the hash of the value; `None` for [`IDENTITY`].
    facts: Option<(usize, Hash)>,
    key: i64,
    archive: i64,
}

/// What became of the checks before the folder is confirmed.
pub(crate) struct Carried {
    pub(crate) checks: SavedChecks,
    /// Games whose checks have the new number now.
    pub(crate) games: usize,
    /// The drive or the folder's record changed meanwhile: do not confirm.
    pub(crate) stopped: bool,
}

impl Carried {
    fn nothing(checks: SavedChecks) -> Self {
        Self {
            checks,
            games: 0,
            stopped: false,
        }
    }
}

/// Steps 1 and 2 for a folder the person confirmed. Never an error: what
/// cannot be done leaves games to be checked again, and the answer says so.
pub(crate) fn carry(database: &mut Database, review: &SourceRebindReview) -> Carried {
    let Some(recorded) = review
        .recorded
        .as_ref()
        .filter(|known| known.device != review.current.device)
    else {
        return Carried::nothing(SavedChecks::None);
    };
    // Before that there were no such records.
    if !schema_version(&database.connection).is_ok_and(|version| version >= 29) {
        return Carried::nothing(SavedChecks::None);
    }
    // A review that is out of date is refused by the confirmation itself.
    if !database
        .review_source_rebind(review.source_id)
        .is_ok_and(|again| again.says_the_same_as(review))
    {
        return Carried::nothing(SavedChecks::None);
    }
    let drive = match Drive::of(&database.connection, review, recorded) {
        Ok(drive) => drive,
        Err(_) => return Carried::nothing(SavedChecks::NotUpdated),
    };
    if !recorded.same_storage(&review.current) {
        // One is enough to know.
        let read = drive.read(&database.connection, |_, _| {
            Err(SavedChecks::DriveNotProven)
        });
        return Carried::nothing(read.err().unwrap_or(SavedChecks::None));
    }
    let library = database.path.clone();
    match drive.copy_beside(&database.connection, &library) {
        Ok(found) if found.is_empty() => Carried::nothing(SavedChecks::None),
        Ok(found) => drive.change(&mut database.connection, &found),
        Err(reason) => Carried::nothing(reason),
    }
}

/// Step 3, after the folder was confirmed: the copy is complete and has its
/// final name. Should this fail, the next change adds to the unfinished one.
pub(crate) fn finish(library: &Path, source: i64, checks: SavedChecks) {
    if checks != SavedChecks::NotCopied {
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
    old: u64,
    now: u64,
}

impl<'a> Drive<'a> {
    fn of(
        connection: &Connection,
        review: &'a SourceRebindReview,
        recorded: &SourceRootBinding,
    ) -> Result<Self> {
        let nested = connection
            .prepare("SELECT relative_path FROM source_nested_boundaries WHERE source_folder_id=?1")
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
            old: recorded.device,
            now: review.current.device,
        })
    }

    /// Every record that names the old number, a thousand rows at a time;
    /// `each` gets the record and its line for the copy.
    fn read(
        &self,
        connection: &Connection,
        mut each: impl FnMut(Found, String) -> std::result::Result<(), SavedChecks>,
    ) -> std::result::Result<(), SavedChecks> {
        let failed = |_| SavedChecks::NotUpdated;
        for (table, (name, key)) in FACTS.iter().enumerate() {
            // CROSS JOIN: by the key, so that every part starts where the last ended.
            let sql = format!(
                "SELECT t.{key},t.archive_id,t.facts_json FROM {name} t \
                 CROSS JOIN archives a ON a.id=t.archive_id \
                 WHERE a.source_folder_id=?1 AND t.{key}>?2 ORDER BY t.{key} LIMIT ?3"
            );
            let mut last = i64::MIN;
            loop {
                let rows: Vec<(i64, i64, Vec<u8>)> = connection
                    .prepare_cached(&sql)
                    .and_then(|mut statement| {
                        statement
                            .query_map(params![self.source, last, READ_RECORDS], |r| {
                                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                            })?
                            .collect()
                    })
                    .map_err(failed)?;
                let Some(row) = rows.last() else { break };
                last = row.0;
                for (key, archive, stored) in rows {
                    if self.renumbered(&stored).is_none() {
                        continue;
                    }
                    let hash = Sha256::digest(&stored).into();
                    let Ok(old) = String::from_utf8(stored) else {
                        continue;
                    };
                    let line = serde_json::json!({
                        "table": name, "key": key, "archive_id": archive, "facts_json": old
                    });
                    each(
                        Found {
                            facts: Some((table, hash)),
                            key,
                            archive,
                        },
                        line.to_string(),
                    )?;
                }
            }
        }
        let mut last = i64::MIN;
        loop {
            let rows: Vec<(i64, i64, Vec<u8>)> = connection
                .prepare_cached(
                    "SELECT f.id,f.archive_id,a.absolute_path_cached \
                     FROM verified_identity_facts f CROSS JOIN archives a ON a.id=f.archive_id \
                     WHERE a.source_folder_id=?1 AND f.file_device=?2 AND f.id>?3 \
                     ORDER BY f.id LIMIT ?4",
                )
                .and_then(|mut statement| {
                    statement
                        .query_map(
                            params![self.source, self.old as i64, last, READ_RECORDS],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )?
                        .collect()
                })
                .map_err(failed)?;
            let Some(row) = rows.last() else { break };
            last = row.0;
            for (key, archive, path) in rows {
                if !self.holds(Path::new(OsStr::from_bytes(&path))) {
                    continue;
                }
                let line = serde_json::json!({
                    "table": IDENTITY, "key": key, "archive_id": archive, "file_device": self.old
                });
                each(
                    Found {
                        facts: None,
                        key,
                        archive,
                    },
                    line.to_string(),
                )?;
            }
        }
        Ok(())
    }

    /// Step 1. Nothing in the library was changed when this fails. The records
    /// it returns are all in the unfinished file, written and read back.
    fn copy_beside(
        &self,
        connection: &Connection,
        library: &Path,
    ) -> std::result::Result<Vec<Found>, SavedChecks> {
        let failed = |_| SavedChecks::NotCopied;
        let folder = library.parent().ok_or(SavedChecks::NotCopied)?;
        // One name, so that an interrupted one is written over and not left.
        let part = beside(library, self.source, ".part");
        let file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&part)
            .map_err(failed)?;
        // Another EmuWiz at the same folder.
        file.try_lock().map_err(|_| SavedChecks::NotCopied)?;
        let written = file
            .set_len(0)
            .map_err(failed)
            .and_then(|()| self.write_copy(connection, library, folder, &part, &file));
        if !matches!(written, Ok((_, true))) {
            let _ = fs::remove_file(&part);
        }
        written.map(|(found, _)| found)
    }

    /// The records, and whether `part` became the unfinished file (it does not
    /// when that one already has them all).
    fn write_copy(
        &self,
        connection: &Connection,
        library: &Path,
        folder: &Path,
        part: &Path,
        file: &fs::File,
    ) -> std::result::Result<(Vec<Found>, bool), SavedChecks> {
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
        out.line(
            &serde_json::json!({
                "folder": self.root.to_string_lossy(),
                "source_folder_id": self.source,
                "old_number": self.old,
                "new_number": self.now,
            })
            .to_string(),
        )?;
        let (mut found, mut new) = (Vec::new(), false);
        self.read(connection, |record, line| {
            if !known.contains(&hash_of(line.as_bytes())) {
                out.line(&line)?;
                new = true;
            }
            found.push(record);
            Ok(())
        })?;
        if !new {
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
            return Err(SavedChecks::NotCopied);
        }
        fs::rename(part, &unfinished).map_err(failed)?;
        fs::File::open(folder)
            .and_then(|folder| folder.sync_all())
            .map_err(failed)?;
        Ok((found, true))
    }

    /// Copies the unfinished file of an interrupted change to `out`, line by
    /// line. The hashes of its lines; an error when it is not one of this
    /// folder in every line, or damaged.
    fn take_over(
        &self,
        unfinished: &Path,
        out: &mut Copy<'_>,
    ) -> std::result::Result<HashSet<Hash>, SavedChecks> {
        let failed = |_| SavedChecks::NotCopied;
        let mut known = HashSet::new();
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(unfinished)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(known),
            Err(_) => return Err(SavedChecks::NotCopied),
        };
        let mut lines = BufReader::new(file);
        let mut line = String::new();
        let mut first = true;
        while lines.read_line(&mut line).map_err(failed)? > 0 {
            let text = line.strip_suffix('\n').ok_or(SavedChecks::NotCopied)?;
            let value: serde_json::Value =
                serde_json::from_str(text).map_err(|_| SavedChecks::NotCopied)?;
            let heading = value["source_folder_id"].as_i64() == Some(self.source)
                && value["old_number"].is_u64();
            let record = value["table"].is_string()
                && value["key"].is_i64()
                && value["archive_id"].is_i64()
                && (value["facts_json"].is_string() || value["file_device"].is_u64());
            if !(heading || record && !first) {
                return Err(SavedChecks::NotCopied);
            }
            first = false;
            known.insert(hash_of(text.as_bytes()));
            out.line(text)?;
            line.clear();
        }
        // An empty file is not one that was written here.
        if first {
            return Err(SavedChecks::NotCopied);
        }
        Ok(known)
    }

    /// Step 2.
    fn change(&self, connection: &mut Connection, found: &[Found]) -> Carried {
        let mut games = BTreeSet::new();
        let mut done = 0;
        let answer = |checks, games: &BTreeSet<i64>, stopped| Carried {
            checks,
            games: games.len(),
            stopped,
        };
        while done < found.len() {
            if done > 0 {
                std::thread::sleep(OTHERS_TURN);
            }
            if SourceRootBinding::inspect(self.root).as_ref() != Some(self.current) {
                return answer(SavedChecks::NotUpdated, &games, true);
            }
            match self.batch(connection, &found[done..]) {
                Ok(Some((records, changed))) => {
                    done += records;
                    games.extend(changed);
                }
                Ok(None) => return answer(SavedChecks::NotUpdated, &games, true),
                Err(_) => return answer(SavedChecks::NotUpdated, &games, false),
            }
            #[cfg(test)]
            test_after_batch();
        }
        let checks = match games.len() {
            0 => SavedChecks::None,
            kept => SavedChecks::Kept(kept),
        };
        answer(checks, &games, false)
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
        for record in found.iter().take(batch_records()) {
            if self.change_one(&tx, record).map_err(failed)? {
                games.push(record.archive);
            }
            looked_at += 1;
            if started.elapsed() > BATCH_TIME {
                break;
            }
        }
        tx.commit().map_err(failed)?;
        Ok(Some((looked_at, games)))
    }

    /// Whether the record was still what was copied, and has the new number now.
    fn change_one(&self, tx: &Connection, record: &Found) -> rusqlite::Result<bool> {
        let Some((table, hash)) = &record.facts else {
            return Ok(tx
                .prepare_cached(
                    "UPDATE verified_identity_facts SET file_device=?1 \
                     WHERE id=?2 AND archive_id=?3 AND file_device=?4",
                )?
                .execute(params![
                    self.now as i64,
                    record.key,
                    record.archive,
                    self.old as i64
                ])?
                == 1);
        };
        let (name, key) = FACTS[*table];
        let stored: Option<Vec<u8>> = tx
            .prepare_cached(&format!(
                "SELECT facts_json FROM {name} WHERE {key}=?1 AND archive_id=?2"
            ))?
            .query_row(params![record.key, record.archive], |r| r.get(0))
            .optional()?;
        let Some(new) = stored
            .filter(|stored| hash_of(stored) == *hash)
            .and_then(|stored| self.renumbered(&stored))
        else {
            return Ok(false);
        };
        Ok(tx
            .prepare_cached(&format!("UPDATE {name} SET facts_json=?1 WHERE {key}=?2"))?
            .execute(params![new, record.key])?
            == 1)
    }

    /// Whether `path` is on the drive of the folder, by its place.
    fn holds(&self, path: &Path) -> bool {
        path.starts_with(self.root) && !self.nested.iter().any(|drive| path.starts_with(drive))
    }

    /// `stored` with the new number for every recorded file under the folder
    /// that has the old one. `None` when there is none, or when the record
    /// cannot be read: it proves nothing and stays as it is.
    fn renumbered(&self, stored: &[u8]) -> Option<Vec<u8>> {
        let mut facts: serde_json::Value = serde_json::from_slice(stored).ok()?;
        let mut changed = false;
        let mut files: Vec<&mut serde_json::Value> = Vec::new();
        for (name, value) in facts.as_object_mut()? {
            match name.as_str() {
                "audit_file" => files.push(value),
                "disc_members" => files.extend(value.as_array_mut().into_iter().flatten()),
                _ => {}
            }
        }
        for file in files {
            let Ok(known) = serde_json::from_value::<FileFingerprint>(file.clone()) else {
                continue;
            };
            let old = known.object.is_some_and(|object| object.device == self.old);
            if old && self.holds(&known.path) {
                file["object"]["device"] = self.now.into();
                changed = true;
            }
        }
        changed.then(|| serde_json::to_vec(&facts).ok()).flatten()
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

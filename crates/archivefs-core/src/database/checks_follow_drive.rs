//! Saved checks when the drive of a source folder got another device number
//! (a restart, or plugging it in again, can do that).
//!
//! A saved check names the file that was hashed by device, inode, size and
//! times. Under another number every check on the drive reads "not current",
//! and every game would be read again. When the person confirms the folder,
//! and the recorded folder proves that it is the same drive
//! ([`SourceRootBinding::same_storage`]: inode, filesystem type and the
//! filesystem's own identity), the old number means the new one: it is
//! replaced in the checks under that folder, in the confirmation's own
//! transaction. This is the only time both numbers are known.
//!
//! Only the number is replaced, and only where it is exactly the old one. No
//! game is read or looked at: whether a check is still current is decided
//! afterwards by the same comparison as ever, so a file changed since stays
//! "not current". An unproven drive changes nothing. The history of earlier
//! checks keeps what it recorded.
//!
//! A check that already has the new number is left alone: background checking
//! does not wait for the confirmation, so games read since the restart have it.
//! Should it be from another drive that once had that number, it still names
//! that drive's inode and times, and never passes for the file here now.
//!
//! The records that will change are first copied, as they are, to a small file
//! beside the library (`<library>.before-drive-number-<folder>.jsonl`): one
//! line for the folder and the two numbers, then one line per record with its
//! table, its key, its game and its old value, which is all that putting it back needs.
//! Each folder has one such file; the next change replaces it, and only after
//! the new one was written and read back. Without that copy (no space, say)
//! the folder is confirmed all the same and its games are checked again.
use super::*;
use crate::catalogue_health::{SavedChecks, SourceRootBinding};
use crate::identity_source::hashing::FileFingerprint;
use std::ffi::OsStr;
use std::io::Write;

/// The tables with saved facts (`facts_json`), and their key.
const FACTS: [(&str, &str); 2] = [
    ("library_dat_identities", "id"),
    ("dat_catalogue_set_no_matches", "archive_id"),
];

/// Space that stays free beside the copy, as for a backup of the library.
const SPARE_BYTES: u64 = 512 * 1024 * 1024;

/// A saved check that names a file by the old number.
struct Record {
    archive: i64,
    value: Value,
}

enum Value {
    Facts {
        table: usize,
        key: i64,
        old: String,
        new: Vec<u8>,
    },
    Identity(i64),
}

/// The saved checks of a folder whose drive has another number.
pub(super) struct DriveRenumbered {
    source: i64,
    root: PathBuf,
    /// Other drives mounted inside the folder: never part of it.
    nested: Vec<PathBuf>,
    old: u64,
    now: u64,
    proven: bool,
    records: Vec<Record>,
    games: BTreeSet<i64>,
}

impl DriveRenumbered {
    /// Reads which checks name the old number. `None` when the drive has the
    /// number it had, or none was recorded.
    pub(super) fn find(
        connection: &Connection,
        source: i64,
        root: &Path,
        recorded: Option<&SourceRootBinding>,
        current: &SourceRootBinding,
    ) -> Result<Option<Self>> {
        let Some(recorded) = recorded.filter(|known| known.device != current.device) else {
            return Ok(None);
        };
        // Before that there were no such records.
        if schema_version(connection)? < 29 {
            return Ok(None);
        }
        let nested = connection
            .prepare("SELECT relative_path FROM source_nested_boundaries WHERE source_folder_id=?1")
            .and_then(|mut statement| {
                statement
                    .query_map([source], |r| r.get::<_, Vec<u8>>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|e| db_error("read the drives inside the folder", e))?
            .into_iter()
            .map(|relative| root.join(PathBuf::from(OsString::from_vec(relative))))
            .collect();
        let mut drive = Self {
            source,
            root: root.to_path_buf(),
            nested,
            old: recorded.device,
            now: current.device,
            proven: recorded.same_storage(current),
            records: Vec::new(),
            games: BTreeSet::new(),
        };
        drive.read_facts(connection)?;
        drive.read_identity_facts(connection)?;
        Ok(Some(drive))
    }

    /// Replaces the number in every record found, after copying them beside
    /// `library`. Runs inside the caller's transaction, so all of it is kept
    /// or none; that the copy cannot be made is an answer and not an error.
    pub(super) fn keep(self, transaction: &Connection, library: &Path) -> Result<SavedChecks> {
        if self.records.is_empty() {
            return Ok(SavedChecks::None);
        }
        if !self.proven {
            return Ok(SavedChecks::DriveNotProven);
        }
        if let Err(reason) = self.copy_beside(library) {
            return Ok(reason);
        }
        self.apply(transaction)?;
        Ok(SavedChecks::Kept(self.games.len()))
    }

    fn read_facts(&mut self, connection: &Connection) -> Result<()> {
        let read = |e| db_error("read saved checks", e);
        for (table, (name, key)) in FACTS.iter().enumerate() {
            let mut statement = connection
                .prepare(&format!(
                    "SELECT t.{key},t.archive_id,t.facts_json FROM {name} t \
                     JOIN archives a ON a.id=t.archive_id WHERE a.source_folder_id=?1"
                ))
                .map_err(read)?;
            let mut rows = statement.query([self.source]).map_err(read)?;
            while let Some(row) = rows.next().map_err(read)? {
                let stored: Vec<u8> = row.get(2).map_err(read)?;
                // An unreadable record proves nothing and stays as it is.
                let Ok(old) = String::from_utf8(stored) else {
                    continue;
                };
                let Ok(mut facts) = serde_json::from_str(&old) else {
                    continue;
                };
                if !self.renumber(&mut facts) {
                    continue;
                }
                let new = serde_json::to_vec(&facts)
                    .map_err(|e| ArchiveFsError::Database(e.to_string()))?;
                let archive = row.get(1).map_err(read)?;
                let key = row.get(0).map_err(read)?;
                self.games.insert(archive);
                self.records.push(Record {
                    archive,
                    value: Value::Facts {
                        table,
                        key,
                        old,
                        new,
                    },
                });
            }
        }
        Ok(())
    }

    /// The same for the facts read from inside the games.
    fn read_identity_facts(&mut self, connection: &Connection) -> Result<()> {
        let read = |e| db_error("read saved identity facts", e);
        let mut statement = connection
            .prepare(
                "SELECT f.id,f.archive_id,a.absolute_path_cached \
                 FROM verified_identity_facts f JOIN archives a ON a.id=f.archive_id \
                 WHERE a.source_folder_id=?1 AND f.file_device=?2",
            )
            .map_err(read)?;
        let mut rows = statement
            .query(params![self.source, self.old as i64])
            .map_err(read)?;
        while let Some(row) = rows.next().map_err(read)? {
            let path: Vec<u8> = row.get(2).map_err(read)?;
            if self.holds(Path::new(OsStr::from_bytes(&path))) {
                let archive = row.get(1).map_err(read)?;
                let value = Value::Identity(row.get(0).map_err(read)?);
                self.games.insert(archive);
                self.records.push(Record { archive, value });
            }
        }
        Ok(())
    }

    fn apply(&self, transaction: &Connection) -> Result<()> {
        let write = |e| db_error("keep a saved check", e);
        let [first, second] = FACTS.map(|(name, key)| {
            transaction.prepare(&format!("UPDATE {name} SET facts_json=?1 WHERE {key}=?2"))
        });
        let mut facts = [first.map_err(write)?, second.map_err(write)?];
        let mut identity = transaction
            .prepare("UPDATE verified_identity_facts SET file_device=?1 WHERE id=?2")
            .map_err(write)?;
        for record in &self.records {
            match &record.value {
                Value::Facts {
                    table, key, new, ..
                } => facts[*table].execute(params![new, key]),
                Value::Identity(id) => identity.execute(params![self.now as i64, id]),
            }
            .map_err(write)?;
        }
        Ok(())
    }

    /// The copy of the records as they are now. Nothing in the library was
    /// changed yet when this fails.
    fn copy_beside(&self, library: &Path) -> std::result::Result<(), SavedChecks> {
        let failed = |_| SavedChecks::NotCopied;
        let mut text = serde_json::json!({
            "folder": self.root.to_string_lossy(),
            "source_folder_id": self.source,
            "old_number": self.old,
            "new_number": self.now,
            "records": self.records.len(),
        })
        .to_string();
        for record in &self.records {
            let line = match &record.value {
                Value::Facts {
                    table, key, old, ..
                } => serde_json::json!({
                    "table": FACTS[*table].0, "key": key, "archive_id": record.archive,
                    "facts_json": old
                }),
                Value::Identity(id) => serde_json::json!({
                    "table": "verified_identity_facts", "key": id, "archive_id": record.archive,
                    "file_device": self.old
                }),
            };
            text.push('\n');
            text.push_str(&line.to_string());
        }
        text.push('\n');
        let folder = library.parent().ok_or(SavedChecks::NotCopied)?;
        let free = free_bytes(folder).map_err(failed)?;
        if free < (text.len() as u64).saturating_add(SPARE_BYTES) {
            return Err(SavedChecks::NoSpace);
        }
        let failed = |_| SavedChecks::NotCopied;
        let mut file = tempfile::Builder::new()
            .prefix(".before-drive-number-")
            .tempfile_in(folder)
            .map_err(failed)?;
        file.write_all(text.as_bytes()).map_err(failed)?;
        file.as_file().sync_all().map_err(failed)?;
        if fs::read(file.path()).map_err(failed)? != text.as_bytes() {
            return Err(SavedChecks::NotCopied);
        }
        file.persist(copy_path(library, self.source))
            .map_err(|_| SavedChecks::NotCopied)?;
        fs::File::open(folder)
            .and_then(|folder| folder.sync_all())
            .map_err(failed)
    }

    /// Whether `path` is on the drive of the folder, by its place.
    fn holds(&self, path: &Path) -> bool {
        path.starts_with(&self.root) && !self.nested.iter().any(|drive| path.starts_with(drive))
    }

    /// Replaces the number of every recorded file under the folder that has
    /// the old one. Whether there was one.
    fn renumber(&self, facts: &mut serde_json::Value) -> bool {
        let mut changed = false;
        let mut files: Vec<&mut serde_json::Value> = Vec::new();
        for (name, value) in facts.as_object_mut().into_iter().flatten() {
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
        changed
    }
}

/// Where the copy for the folder `source` lies.
pub(super) fn copy_path(library: &Path, source: i64) -> PathBuf {
    let mut name = library.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".before-drive-number-{source}.jsonl"));
    library.with_file_name(name)
}

fn free_bytes(folder: &Path) -> std::result::Result<u64, String> {
    #[cfg(test)]
    if let Some(free) = TEST_FREE_BYTES.get() {
        return Ok(free);
    }
    crate::archive_workflow::available_bytes(folder)
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_FREE_BYTES: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
}

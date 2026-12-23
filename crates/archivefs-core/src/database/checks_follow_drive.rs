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
use super::*;
use crate::catalogue_health::SourceRootBinding;
use crate::identity_source::hashing::FileFingerprint;
use std::ffi::OsStr;

/// The tables with saved facts (`facts_json`), and their key.
const FACTS: [(&str, &str); 2] = [
    ("library_dat_identities", "id"),
    ("dat_catalogue_set_no_matches", "archive_id"),
];

/// The folder and the numbers of a proven drive.
pub(super) struct DriveRenumbered {
    source: i64,
    root: PathBuf,
    /// Other drives mounted inside the folder: never part of it.
    nested: Vec<PathBuf>,
    old: u64,
    now: u64,
}

impl DriveRenumbered {
    /// `None` when the number is the same or nothing proves the drive.
    pub(super) fn proven(
        connection: &Connection,
        source: i64,
        root: &Path,
        recorded: Option<&SourceRootBinding>,
        current: &SourceRootBinding,
    ) -> Result<Option<Self>> {
        let Some(recorded) = recorded
            .filter(|known| known.device != current.device && known.same_storage(current))
        else {
            return Ok(None);
        };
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
        Ok(Some(Self {
            source,
            root: root.to_path_buf(),
            nested,
            old: recorded.device,
            now: current.device,
        }))
    }

    /// How many games have a saved check that [`Self::apply`] would keep.
    pub(super) fn games(&self, connection: &Connection) -> Result<usize> {
        self.walk(connection, false)
    }

    /// Replaces the number. Runs inside the caller's transaction, so all of
    /// it is kept or none. Returns how many games keep their checks.
    pub(super) fn apply(&self, transaction: &rusqlite::Transaction<'_>) -> Result<usize> {
        self.walk(transaction, true)
    }

    fn walk(&self, connection: &Connection, write: bool) -> Result<usize> {
        let read = |e| db_error("read saved checks", e);
        let mut games = BTreeSet::new();
        for (table, key) in FACTS {
            let mut statement = connection
                .prepare(&format!(
                    "SELECT t.{key},t.archive_id,t.facts_json FROM {table} t \
                     JOIN archives a ON a.id=t.archive_id WHERE a.source_folder_id=?1"
                ))
                .map_err(read)?;
            let mut rows = statement.query([self.source]).map_err(read)?;
            let mut changed = Vec::new();
            while let Some(row) = rows.next().map_err(read)? {
                let stored: Vec<u8> = row.get(2).map_err(read)?;
                // An unreadable record proves nothing and stays as it is.
                let Ok(mut facts) = serde_json::from_slice(&stored) else {
                    continue;
                };
                if !self.renumber(&mut facts) {
                    continue;
                }
                games.insert(row.get(1).map_err(read)?);
                if write {
                    let facts = serde_json::to_vec(&facts)
                        .map_err(|e| ArchiveFsError::Database(e.to_string()))?;
                    changed.push((row.get::<_, i64>(0).map_err(read)?, facts));
                }
            }
            let mut update = connection
                .prepare(&format!("UPDATE {table} SET facts_json=?1 WHERE {key}=?2"))
                .map_err(read)?;
            for (id, facts) in changed {
                update
                    .execute(params![facts, id])
                    .map_err(|e| db_error("keep a saved check", e))?;
            }
        }
        self.walk_identity_facts(connection, write, &mut games)?;
        Ok(games.len())
    }

    /// The same for the facts read from inside the games.
    fn walk_identity_facts(
        &self,
        connection: &Connection,
        write: bool,
        games: &mut BTreeSet<i64>,
    ) -> Result<()> {
        let read = |e| db_error("read saved identity facts", e);
        let (old, now) = (self.old as i64, self.now as i64);
        let rows: Vec<(i64, i64, Vec<u8>)> = connection
            .prepare(
                "SELECT f.id,f.archive_id,a.absolute_path_cached \
                 FROM verified_identity_facts f JOIN archives a ON a.id=f.archive_id \
                 WHERE a.source_folder_id=?1 AND f.file_device=?2",
            )
            .and_then(|mut statement| {
                statement
                    .query_map(params![self.source, old], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })?
                    .collect()
            })
            .map_err(read)?;
        let mut changed = Vec::new();
        for (id, archive, path) in rows {
            if !self.holds(Path::new(OsStr::from_bytes(&path))) {
                continue;
            }
            games.insert(archive);
            changed.push(id);
        }
        if write {
            let mut update = connection
                .prepare(
                    "UPDATE verified_identity_facts SET file_device=?1 \
                     WHERE id=?2 AND file_device=?3",
                )
                .map_err(read)?;
            for id in changed {
                update
                    .execute(params![now, id, old])
                    .map_err(|e| db_error("keep a saved identity fact", e))?;
            }
        }
        Ok(())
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

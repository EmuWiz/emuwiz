//! Shared transactional inventory writes. The digest is optional for legacy
//! validation callers, and is replaced atomically with the entry list.
use super::*;

/// The moment this run of the program first saved an expected list, as
/// `now_utc_string` writes it. Every row a save of this run writes is
/// stamped at that moment or later; a row stamped earlier was written by an
/// earlier run, which may have been another version of the program.
fn first_list_save_of_this_run() -> &'static str {
    static FIRST_SAVE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    FIRST_SAVE.get_or_init(now_utc_string)
}

/// Makes `entries` the stored expected list of `dat_source_id`, with its
/// metadata row, inside the caller's transaction.
///
/// The first save of a catalogue in each run of the program writes its whole
/// list, as every save once did. Later saves in the same run leave the list
/// alone while it is still the one for these exact catalogue bytes: the
/// metadata row carries this same checksum, revision, ecosystem, entry count
/// and duplicate count, the list holds that many rows, and all of them were
/// written during this run. Only the row's validation time is refreshed
/// then. Identifying games saves batch after batch against the same
/// catalogue, and deleting and inserting its whole list each time kept the
/// library's write lock for as long as the catalogue is big.
///
/// A list written by an earlier run is never trusted in this way, whatever
/// its checksum says: another version of the program may read different
/// entries from the same bytes, and the first save of each run is what
/// brings such a list up to date. A stored list without a checksum, and a
/// caller that has none, are always replaced.
///
/// Returns how many entries the source's stored list holds afterwards: the
/// rows written, or, when nothing was rewritten, the same number of rows
/// already there.
pub(super) fn replace_inventory(
    tx: &rusqlite::Connection,
    dat_source_id: &str,
    source_revision: Option<&str>,
    ecosystem: Option<crate::dat::model::DatEcosystem>,
    entries: &[crate::dat::expected_inventory::ExpectedDatEntryRecord],
    duplicate_names_skipped: u64,
    catalogue_sha256: Option<&str>,
) -> Result<usize> {
    use crate::dat::expected_inventory::ExpectedDatEntryMetadata;

    let ecosystem_json = ecosystem
        .map(|value| serde_json::to_string(&value))
        .transpose()
        .map_err(|error| {
            ArchiveFsError::Database(format!("failed to encode DAT ecosystem: {error}"))
        })?;
    // Taken before `now`, so that no row this call writes is stamped earlier.
    let this_run_since = first_list_save_of_this_run();
    let now = now_utc_string();

    if let Some(sha256) = catalogue_sha256 {
        // One statement, and a write: like the DELETE below it takes the
        // write lock before it reads, so a caller's deferred transaction
        // still waits for another writer instead of failing at once because
        // it had read first. The comparison and the refresh cannot come
        // apart, and a stored NULL checksum never compares equal.
        //
        // The last condition compares two texts written by `now_utc_string`,
        // `YYYY-MM-DDTHH:MM:SSZ`: always UTC, every field of fixed width
        // with leading zeros, the largest unit first. Such texts sort as
        // their moments do. They count whole seconds, hence `>=`: a row
        // written in the second this run first saved in belongs to this run.
        // A list with no rows has no oldest row; the comparison is then NULL
        // and the list is written.
        let unchanged = tx
            .execute(
                "UPDATE dat_expected_inventory_meta \
                 SET validated_at = ?7, updated_at = ?7 \
                 WHERE dat_source_id = ?1 \
                   AND catalogue_sha256 = ?2 \
                   AND source_revision IS ?3 \
                   AND ecosystem IS ?4 \
                   AND entry_count = ?5 \
                   AND duplicate_names_skipped = ?6 \
                   AND (SELECT COUNT(*) FROM dat_expected_entries \
                        WHERE dat_source_id = ?1) = ?5 \
                   AND (SELECT MIN(updated_at) FROM dat_expected_entries \
                        WHERE dat_source_id = ?1) >= ?8",
                params![
                    dat_source_id,
                    sha256,
                    source_revision,
                    ecosystem_json,
                    entries.len() as i64,
                    duplicate_names_skipped as i64,
                    now,
                    this_run_since,
                ],
            )
            .map_err(|error| {
                db_error("failed to refresh unchanged expected DAT inventory", error)
            })?;
        if unchanged == 1 {
            return Ok(entries.len());
        }
    }

    tx.execute(
        "DELETE FROM dat_expected_entries WHERE dat_source_id = ?1",
        params![dat_source_id],
    )
    .map_err(|error| db_error("failed to clear prior expected DAT inventory", error))?;
    tx.execute(
        "INSERT INTO dat_expected_inventory_meta \
             (dat_source_id, source_revision, ecosystem, entry_count, \
              duplicate_names_skipped, validated_at, updated_at, catalogue_sha256) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7) \
             ON CONFLICT(dat_source_id) DO UPDATE SET \
              catalogue_sha256 = excluded.catalogue_sha256, \
              source_revision = excluded.source_revision, \
              ecosystem = excluded.ecosystem, \
              entry_count = excluded.entry_count, \
              duplicate_names_skipped = excluded.duplicate_names_skipped, \
              validated_at = excluded.validated_at, \
              updated_at = excluded.updated_at",
        params![
            dat_source_id,
            source_revision,
            ecosystem_json,
            entries.len() as i64,
            duplicate_names_skipped as i64,
            now,
            catalogue_sha256,
        ],
    )
    .map_err(|error| db_error("failed to replace expected DAT inventory metadata", error))?;

    let mut written = 0usize;
    {
        let mut statement = tx
            .prepare(
                "INSERT INTO dat_expected_entries \
                     (dat_source_id, canonical_identity, display_name, source_revision, \
                      ecosystem, metadata_json, created_at, updated_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            )
            .map_err(|error| db_error("failed to prepare expected DAT inventory insert", error))?;
        for entry in entries {
            let metadata = ExpectedDatEntryMetadata {
                dat_game_id: entry.dat_game_id.clone(),
                rom_count: entry.rom_count,
            };
            let metadata_bytes = serde_json::to_vec(&metadata).map_err(|error| {
                ArchiveFsError::Database(format!(
                    "failed to encode expected DAT entry metadata: {error}"
                ))
            })?;
            statement
                .execute(params![
                    dat_source_id,
                    entry.canonical_identity,
                    entry.display_name,
                    source_revision,
                    ecosystem_json,
                    metadata_bytes,
                    now,
                ])
                .map_err(|error| db_error("failed to persist expected DAT entry", error))?;
            written += 1;
        }
    }
    Ok(written)
}

/// Runs one catalogue's whole save again while the library answers busy,
/// then says plainly that nothing was changed when the wait runs out. The
/// sentence keeps the words `says_library_is_busy` looks for.
fn retry_inventory_save_while_busy<T>(mut attempt: impl FnMut() -> Result<T>) -> Result<T> {
    let mut tries = 0;
    loop {
        match attempt() {
            Err(ArchiveFsError::Database(message))
                if says_library_is_busy(&message) && tries + 1 < SAVE_BUSY_TRIES =>
            {
                tries += 1;
                std::thread::sleep(SAVE_BUSY_PAUSE);
            }
            Err(ArchiveFsError::Database(message)) if says_library_is_busy(&message) => {
                return Err(ArchiveFsError::Database(format!(
                    "Not saved: your library is busy right now: other work (such as identifying \
                     games) kept it for the whole wait. This catalogue's previous saved list is \
                     unchanged and nothing is damaged. Validate it again in a moment. ({message})"
                )));
            }
            other => return other,
        }
    }
}

impl Database {
    pub fn expected_dat_inventory_sha256(&self, source_id: &str) -> Result<Option<String>> {
        self.connection
            .query_row(
                "SELECT catalogue_sha256 FROM dat_expected_inventory_meta WHERE dat_source_id = ?1",
                params![source_id],
                |row| row.get(0),
            )
            .optional()
            .map(Option::flatten)
            .map_err(|error| db_error("failed to read DAT inventory digest", error))
    }
}

impl Database {
    /// Saves only a successful complete catalogue validation, binding the
    /// inventory to the bytes consumed by that validation's streaming parser.
    ///
    /// Returns how many entries the catalogue's stored list then holds. A
    /// list this run of the program has already stored for these exact
    /// bytes is not written again and still counts in full.
    pub fn persist_validated_dat_inventory(
        &mut self,
        report: &crate::dat::sources::validation::DatValidationReport,
        expected: &crate::dat::expected_inventory::ExpectedDatInventoryProjection,
    ) -> Result<usize> {
        use crate::dat::sources::{DatFileOutcome, DatHealthState};
        if !matches!(
            report.state,
            DatHealthState::Valid | DatHealthState::ValidWithWarnings
        ) || report.truncated
        {
            return Err(ArchiveFsError::Database(
                "incomplete or invalid DAT inventory was not saved".into(),
            ));
        }
        let (ecosystem, revision) = report
            .files
            .iter()
            .find_map(|file| match &file.outcome {
                DatFileOutcome::Parsed {
                    ecosystem, version, ..
                } => Some((Some(*ecosystem), version.as_deref())),
                _ => None,
            })
            .unwrap_or((None, None));
        // One IMMEDIATE transaction, taken before anything is read or deleted:
        // it either waits for another writer (see `SAVE_BUSY_TRIES`) or never
        // starts, and a failure at any later step rolls the whole replacement
        // back, so the previous saved list of this catalogue is exactly as it
        // was. The identification pass writes to the same library in batches:
        // a save that gave up after one 5 s wait lost the whole validation.
        let connection = &mut self.connection;
        let count = retry_inventory_save_while_busy(|| {
            let tx = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(|error| {
                    db_error("failed to start validated DAT inventory transaction", error)
                })?;
            let count = replace_inventory(
                &tx,
                &report.source_id,
                revision,
                ecosystem,
                &expected.entries,
                expected.duplicate_names_skipped as u64,
                expected.catalogue_sha256.as_deref(),
            )?;
            tx.commit()
                .map_err(|error| db_error("failed to commit validated DAT inventory", error))?;
            Ok(count)
        })?;
        Ok(count)
    }
}

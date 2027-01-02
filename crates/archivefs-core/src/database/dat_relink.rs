//! Keeps saved catalogue results when a catalogue list gets a new id but not
//! new content.
//!
//! A TOSEC release pack names each list by a hash of the pack and the list's
//! place in it, so a newer pack gives every list a new id although most lists
//! are byte for byte what they were. A saved result remembers the id of the
//! list it came from and the SHA-256 of that list's content; with its id gone
//! from the installed lists the result stopped counting, and the game was
//! checked again from scratch. This moves such a result to the current id of
//! the list whose content is the very same, and only then. Nothing is read
//! from a game; a result is never made, only kept.
use super::*;

/// One installed list: its id, the SHA-256 of its content and where it is.
#[derive(Debug, Clone)]
pub struct InstalledList {
    pub source_id: String,
    pub sha256: String,
    pub path: PathBuf,
}

/// A list as verified results name it that is not in use with that content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReplacedList {
    pub source_id: String,
    pub sha256: String,
    pub name: Option<String>,
    pub revision: Option<String>,
}

/// What a relink did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RelinkReport {
    /// Results moved to the id of the list with the same content.
    pub relinked: usize,
    /// Results whose list content equals more than one installed list: left.
    pub ambiguous: usize,
    /// Results whose list is not installed in any form, or has other content
    /// now: left as they were (they need a new check).
    pub no_equal_list: usize,
    /// Results that keep no digest of their list: left as they were.
    pub no_digest: usize,
    /// Results left because the game already has a result from the new id.
    pub already_there: usize,
    /// Results a check saved anew between the reading and the move: left.
    pub changed_meanwhile: usize,
    /// A step could not be done: results may still wait to be carried over.
    pub incomplete: bool,
    /// Re-check notes moved with them.
    pub notes_moved: usize,
}

impl RelinkReport {
    /// Results left as they were, for any reason.
    pub fn left(&self) -> usize {
        self.ambiguous
            + self.no_equal_list
            + self.no_digest
            + self.already_there
            + self.changed_meanwhile
    }

    /// One line for a log: what moved and why the rest did not.
    pub fn line(&self) -> String {
        format!(
            "kept {}; left {}: no digest {}, list content changed or not installed {}, \
             several equal lists {}, already present {}, saved anew meanwhile {}",
            self.relinked,
            self.left(),
            self.no_digest,
            self.no_equal_list,
            self.ambiguous,
            self.already_there,
            self.changed_meanwhile
        )
    }
}

/// So many results are moved in one transaction: another save of EmuWiz waits
/// its turn between two portions instead of giving up. Each is complete in
/// itself, and one that was cut off is finished by the next carry-over.
const PORTION: usize = 2_000;

/// Lets a waiting save in before the next portion.
fn between_portions() {
    std::thread::sleep(std::time::Duration::from_millis(if cfg!(test) {
        0
    } else {
        120
    }));
}

impl Database {
    fn portion(&mut self, doing: &'static str) -> Result<rusqlite::Transaction<'_>> {
        // Nobody else can write between its first look and its last change.
        self.connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| db_error(doing, error))
    }

    /// Moves every saved result whose list id is no longer installed to the
    /// installed list with exactly the same content digest, in
    /// portions, keeping each replaced row in the identity history
    /// (`replaced_by_state = 'relinked'`) so the earlier id can be seen.
    /// A result without a digest, or one whose digest is held by no list or
    /// by several, is left alone: it is never promoted.
    pub fn relink_results_to_unchanged_lists(
        &mut self,
        installed: &[InstalledList],
    ) -> Result<RelinkReport> {
        let mut by_digest: HashMap<&str, Vec<&InstalledList>> = HashMap::new();
        for list in installed {
            by_digest
                .entry(list.sha256.as_str())
                .or_default()
                .push(list);
        }
        let known: HashSet<&str> = installed.iter().map(|l| l.source_id.as_str()).collect();
        // The ids in use first (an index read), so a library with nothing
        // to move costs no more than that.
        let in_use: Vec<String> = self
            .connection
            .prepare("SELECT DISTINCT dat_source_id FROM library_dat_identities")
            .and_then(|mut statement| statement.query_map([], |row| row.get(0))?.collect())
            .map_err(|error| db_error("failed to read the lists saved results name", error))?;
        let gone: Vec<&String> = in_use
            .iter()
            .filter(|id| !known.contains(id.as_str()))
            .collect();
        if gone.is_empty() {
            return Ok(RelinkReport::default());
        }
        let mut rows: Vec<(i64, i64, String, Option<String>)> = Vec::new();
        for old_id in gone {
            let mut found: Vec<(i64, i64, String, Option<String>)> = self
                .connection
                .prepare(
                    "SELECT id, archive_id, dat_source_id, \
                            json_extract(CAST(facts_json AS TEXT), '$.source.catalogue_sha256') \
                     FROM library_dat_identities WHERE dat_source_id = ?1",
                )
                .and_then(|mut statement| {
                    statement
                        .query_map([old_id], |row| {
                            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                        })?
                        .collect()
                })
                .map_err(|error| db_error("failed to read saved results for a relink", error))?;
            rows.append(&mut found);
        }
        let mut report = RelinkReport::default();
        let mut moves = Vec::new();
        for (id, archive_id, old_id, digest) in rows {
            if known.contains(old_id.as_str()) {
                continue;
            }
            let Some(digest) = digest else {
                report.no_digest += 1;
                continue;
            };
            match by_digest.get(digest.as_str()).map(Vec::as_slice) {
                Some([one]) => moves.push((id, archive_id, old_id, digest, *one)),
                Some(_) => report.ambiguous += 1,
                None => report.no_equal_list += 1,
            }
        }
        if moves.is_empty() {
            return Ok(report);
        }
        let now = now_utc_string();
        for (number, portion) in moves.chunks(PORTION).enumerate() {
            if number > 0 {
                between_portions();
            }
            let transaction = self.portion("failed to start a relink of saved results")?;
            for (id, archive_id, old_id, digest, list) in portion {
                let taken: bool = transaction
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM library_dat_identities \
                     WHERE archive_id = ?1 AND dat_source_id = ?2)",
                        params![archive_id, list.source_id],
                        |row| row.get(0),
                    )
                    .map_err(|error| db_error("failed to check a result before a relink", error))?;
                if taken {
                    report.already_there += 1;
                    continue;
                }
                // Only the result that was read: a check may have saved another
                // one in its place since. From here on nobody else writes.
                let kept = transaction
                    .execute(
                        "INSERT INTO library_dat_identity_history \
                     (archive_id, archive_path, dat_source_id, verification_state, completeness, \
                      audited_at, revision_marked_stale, facts_json, row_created_at, \
                      row_updated_at, replaced_at, replaced_by_state) \
                     SELECT d.archive_id, (SELECT absolute_path_cached FROM archives \
                            WHERE id = d.archive_id), \
                            d.dat_source_id, d.verification_state, d.completeness, d.audited_at, \
                            d.revision_marked_stale, d.facts_json, d.created_at, d.updated_at, \
                            ?2, 'relinked' \
                     FROM library_dat_identities d WHERE d.id = ?1 AND d.dat_source_id = ?3 \
                       AND json_extract(CAST(d.facts_json AS TEXT), \
                             '$.source.catalogue_sha256') = ?4",
                        params![id, now, old_id, digest],
                    )
                    .map_err(|error| db_error("failed to keep a result before a relink", error))?;
                if kept == 0 {
                    report.changed_meanwhile += 1;
                    continue;
                }
                transaction
                    .execute(
                        "UPDATE library_dat_identities SET dat_source_id = ?2, updated_at = ?3, \
                     facts_json = CAST(json_set(CAST(facts_json AS TEXT), \
                         '$.source.source_id', ?2, '$.source.dat_path', ?4) AS BLOB) \
                     WHERE id = ?1",
                        params![id, list.source_id, now, list.path.to_string_lossy()],
                    )
                    .map_err(|error| db_error("failed to move a result to its list", error))?;
                // A note of a single-list answer holds the list's digest; one of
                // a group's answer holds it qualified by the system.
                let platform: Option<String> = transaction
                    .query_row(
                        "SELECT platform FROM platform_assignments \
                     WHERE archive_id = ?1 AND is_current = 1",
                        params![archive_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|error| db_error("failed to read a system before a relink", error))?;
                let qualified = platform
                    .as_deref()
                    .map(|platform| crate::dat::dim_contents::answer_digest(platform, digest));
                report.notes_moved += transaction
                    .execute(
                        "UPDATE OR IGNORE dat_recheck_attempts SET dat_source_id = ?3 \
                     WHERE archive_id = ?1 AND dat_source_id = ?2 \
                       AND (catalogue_sha256 = ?4 OR catalogue_sha256 = ?5)",
                        params![archive_id, old_id, list.source_id, digest, qualified],
                    )
                    .map_err(|error| db_error("failed to move a re-check note", error))?;
                report.relinked += 1;
            }
            transaction
                .commit()
                .map_err(|error| db_error("failed to save a relink of saved results", error))?;
        }
        Ok(report)
    }

    /// A list whose file moved (a pack taken in again is kept in a new place)
    /// had its results marked stale with the save. Where it has the very same
    /// content they are as good as before: the mark goes, and they name the new
    /// place. A mark made for another reason finds the list where the result
    /// has it and stays, and so does one of a list that is for another system
    /// (`systems`, by list id) than when the game was checked.
    pub fn clear_marks_of_moved_lists(
        &mut self,
        installed: &[InstalledList],
        systems: &std::collections::HashMap<String, String>,
    ) -> Result<usize> {
        let failed = |error| db_error("failed to keep results of a moved list", error);
        let marked: HashSet<String> = self
            .connection
            .prepare(
                "SELECT DISTINCT dat_source_id FROM library_dat_identities \
                 WHERE revision_marked_stale = 1",
            )
            .and_then(|mut statement| statement.query_map([], |row| row.get(0))?.collect())
            .map_err(failed)?;
        let now = now_utc_string();
        let transaction = self.connection.transaction().map_err(failed)?;
        let mut cleared = 0;
        for list in installed
            .iter()
            .filter(|list| marked.contains(&list.source_id))
        {
            cleared += transaction
                .execute(
                    "UPDATE library_dat_identities SET revision_marked_stale = 0, updated_at = ?4, \
                       facts_json = CAST(json_set(CAST(facts_json AS TEXT), \
                         '$.source.dat_path', ?3) AS BLOB) \
                     WHERE dat_source_id = ?1 AND revision_marked_stale = 1 \
                       AND json_extract(CAST(facts_json AS TEXT), \
                             '$.source.catalogue_sha256') = ?2 \
                       AND json_extract(CAST(facts_json AS TEXT), '$.source.dat_path') <> ?3 \
                       AND json_extract(CAST(facts_json AS TEXT), \
                             '$.source.configured_platform') IS ?5",
                    params![
                        list.source_id,
                        list.sha256,
                        list.path.to_string_lossy(),
                        now,
                        systems.get(&list.source_id)
                    ],
                )
                .map_err(failed)?;
        }
        transaction.commit().map_err(failed)?;
        Ok(cleared)
    }

    /// Verified results whose list id is not among `known`: the entry each
    /// matched, as its facts recorded it. Nothing is read from a game.
    pub fn verified_results_of_gone_lists(&self, known: &HashSet<&str>) -> Result<Vec<GoneResult>> {
        let in_use: Vec<String> = self
            .connection
            .prepare(
                "SELECT DISTINCT dat_source_id FROM library_dat_identities \
                 WHERE verification_state = 'verified_single_match'",
            )
            .and_then(|mut statement| statement.query_map([], |row| row.get(0))?.collect())
            .map_err(|error| db_error("failed to read the lists saved results name", error))?;
        let mut out = Vec::new();
        for old_id in in_use.iter().filter(|id| !known.contains(id.as_str())) {
            self.verified_entries_of(old_id, "", rusqlite::params![old_id], &mut out)?;
        }
        Ok(out)
    }

    /// Verified results of lists that are installed under the same id with
    /// other content than the result was saved against (a managed list
    /// updated in place): the entry each matched. Nothing is read from a game.
    ///
    /// Saved facts are looked into only where a cheap sign says the list
    /// changed: the result is marked stale, its revision is not the list's
    /// (`revision_of`), or the list's verified result changed longest ago names
    /// another digest (one carried over is the newest: the rest may be left). A result none of these point at stays as it is.
    pub fn verified_results_of_updated_lists(
        &self,
        installed: &[InstalledList],
        revision_of: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Vec<GoneResult>> {
        const SHA: &str = "json_extract(CAST(facts_json AS TEXT), '$.source.catalogue_sha256')";
        let failed = |error| db_error("failed to read results of an updated list", error);
        let mut out = Vec::new();
        for list in installed {
            let oldest: Option<Option<String>> = self
                .connection
                .query_row(
                    &format!(
                        "SELECT {SHA} FROM library_dat_identities \
                         WHERE dat_source_id = ?1 \
                           AND verification_state = 'verified_single_match' \
                         ORDER BY updated_at LIMIT 1"
                    ),
                    params![list.source_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(failed)?;
            let Some(oldest) = oldest else { continue };
            let revision = revision_of(&list.source_id);
            let pointed_at = if oldest.as_deref() == Some(list.sha256.as_str()) {
                "AND (revision_marked_stale = 1 \
                      OR (?3 IS NOT NULL AND source_revision IS NOT NULL AND source_revision <> ?3))"
            } else {
                "AND (?3 IS NULL OR 1)"
            };
            let only = format!("{pointed_at} AND {SHA} IS NOT NULL AND {SHA} <> ?2");
            self.verified_entries_of(
                &list.source_id,
                &only,
                params![list.source_id, list.sha256, revision],
                &mut out,
            )?;
        }
        Ok(out)
    }

    /// The verified results of list `old_id` (narrowed by `only`, SQL after
    /// the list and state) that matched exactly one entry, with it.
    fn verified_entries_of(
        &self,
        old_id: &str,
        only: &str,
        parameters: &[&dyn rusqlite::ToSql],
        out: &mut Vec<GoneResult>,
    ) -> Result<()> {
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT id, archive_id, \
                   json_extract(f, '$.source.ecosystem'), \
                   json_extract(f, '$.source.catalogue_names[0]'), \
                   json_extract(f, '$.matched_entries[0].game_name'), \
                   json_extract(f, '$.matched_entries[0].rom_name'), \
                   json_extract(f, '$.audited_hashes.size_bytes'), \
                   json_extract(f, '$.hash_evidence.matched_algorithm'), \
                   json_extract(f, '$.hash_evidence.matched_value'), \
                   json_array_length(f, '$.matched_entries'), updated_at, \
                   json_extract(f, '$.source.source_revision'), \
                   json_extract(f, '$.source.dat_path'), \
                   json_extract(f, '$.source.catalogue_sha256'), \
                   json_extract(f, '$.disc_members'), \
                   json_extract(f, '$.disc_member_hashes') \
                 FROM (SELECT id, archive_id, updated_at, CAST(facts_json AS TEXT) AS f \
                       FROM library_dat_identities \
                       WHERE dat_source_id = ?1 \
                         AND verification_state = 'verified_single_match' {only})"
            ))
            .map_err(|error| {
                db_error(
                    "failed to read results of a list no longer installed",
                    error,
                )
            })?;
        let rows = statement
            .query_map(parameters, |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, Option<i64>>(9)?,
                    row.get::<_, String>(10)?,
                    (
                        row.get::<_, Option<String>>(11)?,
                        row.get::<_, Option<String>>(12)?,
                        row.get::<_, Option<String>>(13)?,
                        tracks_of(
                            row.get::<_, Option<String>>(14)?.as_deref(),
                            row.get::<_, Option<String>>(15)?.as_deref(),
                        ),
                    ),
                ))
            })
            .map_err(|error| {
                db_error(
                    "failed to read results of a list no longer installed",
                    error,
                )
            })?;
        for row in rows {
            let (
                id,
                archive_id,
                ecosystem,
                list,
                game,
                rom,
                size,
                algorithm,
                value,
                entries,
                updated_at,
                (revision, path, digest, tracks),
            ) = row.map_err(|error| db_error("failed to read a result", error))?;
            // Found without the file's header: saved without a checksum.
            let value = value.or_else(|| {
                let hashes = crate::dat::header_match::FULL_HASHES_AFTER_HEADER_REMOVAL;
                hashes.contains(&algorithm.as_deref()?).then(String::new)
            });
            // Exactly one matched entry, with everything that names it.
            let (
                Some(ecosystem),
                Some(list),
                Some(game),
                Some(rom),
                Some(size),
                Some(algorithm),
                Some(value),
                Some(1),
            ) = (ecosystem, list, game, rom, size, algorithm, value, entries)
            else {
                continue;
            };
            out.push(GoneResult {
                id,
                archive_id,
                old_id: old_id.to_string(),
                updated_at,
                ecosystem,
                list,
                entry: ListedEntry {
                    game,
                    rom,
                    size: u64::try_from(size).unwrap_or(u64::MAX),
                    algorithm: algorithm.to_ascii_lowercase(),
                    value: value.to_ascii_lowercase(),
                },
                revision,
                its_list: path.map(PathBuf::from).zip(digest),
                tracks,
            });
        }
        Ok(())
    }

    /// Keeps each result in `keeps` with its list, which has new content, in
    /// one transaction: the earlier row goes to the history (`replaced_by_state
    /// = 'relinked_by_entry'`), and the result then names the list's digest
    /// and revision and is no longer marked stale. Only for results whose
    /// matched entry is in the new content unchanged.
    pub fn keep_results_in_updated_lists(
        &mut self,
        keeps: &[(&GoneResult, &InstalledList, Option<String>)],
    ) -> Result<RelinkReport> {
        let mut report = RelinkReport::default();
        if keeps.is_empty() {
            return Ok(report);
        }
        let now = now_utc_string();
        for (number, portion) in keeps.chunks(PORTION).enumerate() {
            if number > 0 {
                between_portions();
            }
            let transaction = self.portion("failed to start keeping results of an updated list")?;
            for (result, list, revision) in portion {
                let id = result.id;
                let kept = transaction
                    .execute(
                        "INSERT INTO library_dat_identity_history \
                     (archive_id, archive_path, dat_source_id, verification_state, completeness, \
                      audited_at, revision_marked_stale, facts_json, row_created_at, \
                      row_updated_at, replaced_at, replaced_by_state) \
                     SELECT d.archive_id, (SELECT absolute_path_cached FROM archives \
                            WHERE id = d.archive_id), \
                            d.dat_source_id, d.verification_state, d.completeness, d.audited_at, \
                            d.revision_marked_stale, d.facts_json, d.created_at, d.updated_at, \
                            ?2, 'relinked_by_entry' \
                     FROM library_dat_identities d WHERE d.id = ?1 AND d.dat_source_id = ?3 \
                       AND d.verification_state = 'verified_single_match' \
                       AND d.updated_at = ?4 \
                       AND COALESCE(lower(json_extract(CAST(d.facts_json AS TEXT), \
                             '$.hash_evidence.matched_value')), '') = ?5",
                        params![
                            id,
                            now,
                            list.source_id,
                            result.updated_at,
                            result.entry.value
                        ],
                    )
                    .map_err(|error| db_error("failed to keep a result before an update", error))?;
                if kept == 0 {
                    report.changed_meanwhile += 1;
                    continue;
                }
                report.relinked += transaction
                .execute(
                    "UPDATE library_dat_identities SET updated_at = ?3, revision_marked_stale = 0, \
                       source_revision = COALESCE(?5, source_revision), \
                       facts_json = CAST(CASE WHEN ?5 IS NULL \
                         THEN json_set(CAST(facts_json AS TEXT), '$.source.catalogue_sha256', ?4, \
                                       '$.source.dat_path', ?6) \
                         ELSE json_set(CAST(facts_json AS TEXT), '$.source.catalogue_sha256', ?4, \
                                       '$.source.dat_path', ?6, \
                                       '$.source.source_revision', ?5) END AS BLOB) \
                     WHERE id = ?1 AND dat_source_id = ?2 \
                       AND verification_state = 'verified_single_match'",
                    params![
                        id,
                        list.source_id,
                        now,
                        list.sha256,
                        revision,
                        list.path.to_string_lossy()
                    ],
                )
                .map_err(|error| {
                    db_error("failed to keep a result with its updated list", error)
                })?;
            }
            transaction.commit().map_err(|error| {
                db_error("failed to save results kept with an updated list", error)
            })?;
        }
        Ok(report)
    }

    /// Names the new place of these lists in the results found in the very same
    /// content, where they are not marked. Nothing else of them changes.
    pub fn name_the_place_of_moved_lists(&mut self, lists: &[InstalledList]) -> Result<usize> {
        let failed = |error| db_error("failed to name the new place of a list", error);
        let mut named = 0;
        for (number, portion) in lists.chunks(50).enumerate() {
            if number > 0 {
                between_portions();
            }
            let transaction = self.portion("failed to name the new place of a list")?;
            for list in portion {
                named += transaction
                    .execute(
                        "UPDATE library_dat_identities \
                         SET facts_json = CAST(json_set(CAST(facts_json AS TEXT), \
                             '$.source.dat_path', ?3) AS BLOB) \
                         WHERE dat_source_id = ?1 AND revision_marked_stale = 0 \
                           AND json_extract(CAST(facts_json AS TEXT), \
                                 '$.source.catalogue_sha256') = ?2 \
                           AND json_extract(CAST(facts_json AS TEXT), \
                                 '$.source.dat_path') <> ?3",
                        params![list.source_id, list.sha256, list.path.to_string_lossy()],
                    )
                    .map_err(failed)?;
            }
            transaction.commit().map_err(failed)?;
        }
        Ok(named)
    }

    /// The verified, unmarked results of these lists that were found in other
    /// content than the list has now (by list id; none: it is not in use), by
    /// that content, each once.
    pub(crate) fn lists_replaced(
        &self,
        ids: &[String],
        content: &HashMap<&str, &str>,
    ) -> Result<Vec<ReplacedList>> {
        let failed = |error| db_error("failed to read results of a replaced list", error);
        let mut statement = self
            .connection
            .prepare(
                "SELECT DISTINCT json_extract(f, '$.source.catalogue_sha256'), \
                   json_extract(f, '$.source.catalogue_names[0]'), \
                   json_extract(f, '$.source.source_revision') \
                 FROM (SELECT CAST(facts_json AS TEXT) AS f FROM library_dat_identities \
                       WHERE dat_source_id = ?1 AND revision_marked_stale = 0 \
                         AND verification_state = 'verified_single_match')",
            )
            .map_err(failed)?;
        let mut out = Vec::new();
        for id in ids {
            let found: Vec<(Option<String>, Option<String>, Option<String>)> = statement
                .query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .and_then(Iterator::collect)
                .map_err(failed)?;
            for (sha256, name, revision) in found {
                let Some(sha256) = sha256 else { continue };
                if content.get(id.as_str()) != Some(&sha256.as_str()) {
                    out.push(ReplacedList {
                        source_id: id.clone(),
                        sha256,
                        name,
                        revision,
                    });
                }
            }
        }
        Ok(out)
    }

    /// Gives the results of each replaced list the id its list has now, where
    /// the next check of the game saves its answer over them. They go on naming
    /// the content, place and revision they were found in. One that finds
    /// another result of its game there, and those of a list that has no id any
    /// more (`None`), get an id of their own ([`dat_current::KEPT_LIST`]).
    pub(crate) fn let_results_follow(
        &mut self,
        moves: &[(ReplacedList, Option<String>)],
    ) -> Result<usize> {
        let mut moved = 0;
        // Two lists may have changed places: the first round frees them.
        for round in 0..3 {
            for (list, now) in moves {
                let own = format!("{}{}", dat_current::KEPT_LIST, list.sha256);
                let target = match now {
                    Some(now) if round < 2 => now,
                    _ => &own,
                };
                loop {
                    let transaction = self.portion("failed to keep results of a replaced list")?;
                    let now = transaction
                        .execute(
                            "UPDATE library_dat_identities SET dat_source_id = ?3, \
                               updated_at = ?4, facts_json = CAST(json_set( \
                                 CAST(facts_json AS TEXT), '$.source.source_id', ?3, \
                                 '$.matched_entries[0].source_id', ?3) AS BLOB) \
                             WHERE id IN (SELECT d.id FROM library_dat_identities d \
                               WHERE d.dat_source_id = ?1 AND d.revision_marked_stale = 0 \
                                 AND d.verification_state = 'verified_single_match' \
                                 AND json_extract(CAST(d.facts_json AS TEXT), \
                                       '$.source.catalogue_sha256') = ?2 \
                                 AND NOT EXISTS (SELECT 1 FROM library_dat_identities other \
                                       WHERE other.archive_id = d.archive_id \
                                         AND other.dat_source_id = ?3) \
                               LIMIT ?5)",
                            params![
                                list.source_id,
                                list.sha256,
                                target,
                                now_utc_string(),
                                PORTION as i64
                            ],
                        )
                        .map_err(|error| {
                            db_error("failed to keep results of a replaced list", error)
                        })?;
                    transaction.commit().map_err(|error| {
                        db_error("failed to keep results of a replaced list", error)
                    })?;
                    moved += now;
                    if now < PORTION {
                        break;
                    }
                    between_portions();
                }
            }
        }
        Ok(moved)
    }

    /// Marks for another check the results of these lists that were found in
    /// other content than the list has now; all of a list without a known
    /// content. What was carried over names the new content and stays as it is,
    /// and a verified one stands by its older revision, except for the lists in
    /// `taken_back`. So does a complete set, but not one of an arcade list:
    /// nothing checks those again by itself.
    pub fn mark_results_of_other_content(
        &mut self,
        lists: &[(String, Option<String>)],
        taken_back: &std::collections::BTreeSet<String>,
    ) -> Result<usize> {
        let failed = |error| db_error("failed to mark results for another check", error);
        let now = now_utc_string();
        let mut marked = 0;
        for (number, portion) in lists.chunks(50).enumerate() {
            if number > 0 {
                between_portions();
            }
            let transaction = self.portion("failed to mark results for another check")?;
            for (source_id, sha256) in portion {
                marked += transaction
                    .execute(
                        "UPDATE library_dat_identities \
                         SET revision_marked_stale = 1, updated_at = ?2 \
                         WHERE dat_source_id = ?1 AND revision_marked_stale = 0 \
                           AND (?4 OR verification_state <> 'verified_single_match') \
                           AND (?3 IS NULL \
                             OR json_extract(CAST(facts_json AS TEXT), \
                                  '$.source.catalogue_sha256') IS NOT ?3)",
                        params![source_id, now, sha256, taken_back.contains(source_id)],
                    )
                    .map_err(failed)?;
                transaction
                    .execute(
                        "UPDATE dat_set_audit_results SET stale = 1 \
                         WHERE source_id = ?1 AND stale = 0 \
                           AND (?2 OR set_state_json <> '\"complete\"' \
                             OR coalesce(ecosystem, '') NOT IN \
                               ('\"no_intro\"', '\"redump\"', '\"tosec\"'))",
                        params![source_id, taken_back.contains(source_id)],
                    )
                    .map_err(failed)?;
            }
            transaction.commit().map_err(failed)?;
        }
        Ok(marked)
    }

    /// Moves each result in `moves` to its list, in one transaction, keeping
    /// the replaced row in the history (`replaced_by_state =
    /// 'relinked_by_entry'`). The result's facts then name the new list and
    /// its digest and revision, and it is no longer marked stale: the entry it
    /// matched is in that list unchanged, or under the name given with it (the
    /// file is not renamed by that). A game that already has a result
    /// from the new list keeps that one.
    pub fn relink_results_by_entry(&mut self, moves: &[EntryMove<'_>]) -> Result<RelinkReport> {
        let mut report = RelinkReport::default();
        if moves.is_empty() {
            return Ok(report);
        }
        let now = now_utc_string();
        // A result may stand where another one goes, and go elsewhere itself.
        let mut waiting: Vec<_> = moves.iter().collect();
        loop {
            let before = waiting.len();
            let mut blocked = Vec::new();
            for (number, portion) in waiting.chunks(PORTION).enumerate() {
                if number > 0 {
                    between_portions();
                }
                let transaction = self.portion("failed to start a relink of saved results")?;
                for one in portion {
                    let (result, list, revision, renamed) = one;
                    let (id, archive_id) = (result.id, result.archive_id);
                    let taken: bool = transaction
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM library_dat_identities \
                     WHERE archive_id = ?1 AND dat_source_id = ?2 \
                       AND id <> ?3)",
                            params![archive_id, list.source_id, id],
                            |row| row.get(0),
                        )
                        .map_err(|error| {
                            db_error("failed to check a result before a relink", error)
                        })?;
                    if taken {
                        blocked.push(*one);
                        continue;
                    }
                    let kept = transaction
                        .execute(
                            "INSERT INTO library_dat_identity_history \
                     (archive_id, archive_path, dat_source_id, verification_state, completeness, \
                      audited_at, revision_marked_stale, facts_json, row_created_at, \
                      row_updated_at, replaced_at, replaced_by_state) \
                     SELECT d.archive_id, (SELECT absolute_path_cached FROM archives \
                            WHERE id = d.archive_id), \
                            d.dat_source_id, d.verification_state, d.completeness, d.audited_at, \
                            d.revision_marked_stale, d.facts_json, d.created_at, d.updated_at, \
                            ?2, 'relinked_by_entry' \
                     FROM library_dat_identities d WHERE d.id = ?1 AND d.dat_source_id = ?3 \
                       AND d.verification_state = 'verified_single_match' \
                       AND d.updated_at = ?4 \
                       AND COALESCE(lower(json_extract(CAST(d.facts_json AS TEXT), \
                             '$.hash_evidence.matched_value')), '') = ?5",
                            params![
                                id,
                                now,
                                result.old_id,
                                result.updated_at,
                                result.entry.value
                            ],
                        )
                        .map_err(|error| {
                            db_error("failed to keep a result before a relink", error)
                        })?;
                    if kept == 0 {
                        report.changed_meanwhile += 1;
                        continue;
                    }
                    transaction
                    .execute(
                        "UPDATE library_dat_identities SET dat_source_id = ?2, updated_at = ?3, \
                     revision_marked_stale = 0, \
                     source_revision = COALESCE(?6, source_revision), \
                     facts_json = CAST(json_set(CAST(facts_json AS TEXT), \
                         '$.source.source_id', ?2, '$.source.dat_path', ?4, \
                         '$.source.catalogue_sha256', ?5, \
                         '$.matched_entries[0].source_id', ?2, \
                         '$.source.source_revision', \
                         COALESCE(?6, json_extract(CAST(facts_json AS TEXT), \
                             '$.source.source_revision'))) AS BLOB) \
                     WHERE id = ?1",
                        params![
                            id,
                            list.source_id,
                            now,
                            list.path.to_string_lossy(),
                            list.sha256,
                            revision
                        ],
                    )
                    .map_err(|error| db_error("failed to move a result to its list", error))?;
                    if let Some((game, rom)) = renamed {
                        let (region, version) =
                            crate::dat::library_identity_summary::region_revision_from_name(game);
                        transaction
                            .execute(
                                "UPDATE library_dat_identities SET facts_json = CAST(json_set( \
                                 CAST(facts_json AS TEXT), \
                                 '$.matched_entries[0].game_name', ?2, \
                                 '$.matched_entries[0].rom_name', ?3, \
                                 '$.canonical.canonical_dat_name', ?2, \
                                 '$.canonical.canonical_rom_name', ?3, \
                                 '$.canonical.region', ?4, \
                                 '$.canonical.revision', ?5) AS BLOB) WHERE id = ?1",
                                params![id, game, rom, region, version],
                            )
                            .map_err(|error| {
                                db_error("failed to save the new name of an entry", error)
                            })?;
                    }
                    report.relinked += 1;
                }
                transaction
                    .commit()
                    .map_err(|error| db_error("failed to save a relink of saved results", error))?;
            }
            waiting = blocked;
            if waiting.is_empty() || waiting.len() == before {
                break;
            }
        }
        report.already_there += waiting.len();
        Ok(report)
    }
}

/// A catalogue entry as a verified result recorded it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ListedEntry {
    pub game: String,
    pub rom: String,
    pub size: u64,
    /// `sha-1`, `crc32`, … lower case, as the result recorded it.
    pub algorithm: String,
    pub value: String,
}

/// A verified result whose list is no longer installed under its id.
#[derive(Debug, Clone)]
pub struct GoneResult {
    pub id: i64,
    pub archive_id: i64,
    pub old_id: String,
    /// When it was saved: one saved anew since is another result.
    pub updated_at: String,
    pub ecosystem: String,
    /// The list's own name (its header), e.g. "Nintendo - Game Boy Advance".
    pub list: String,
    pub entry: ListedEntry,
    /// The version of the list it was found in.
    pub revision: Option<String>,
    /// That list's file then, and its digest.
    pub its_list: Option<(PathBuf, String)>,
    /// For a loose disc: the SHA-1 each track had at the check, sorted.
    pub tracks: Option<Vec<String>>,
}

/// The tracks of a loose disc as its check saved them; the sheet is no track.
fn tracks_of(files: Option<&str>, hashes: Option<&str>) -> Option<Vec<String>> {
    let files: Vec<crate::identity_source::hashing::FileFingerprint> =
        serde_json::from_str(files?).ok()?;
    let hashes: Vec<crate::dat::library_identity_summary::LibraryItemHashes> =
        serde_json::from_str(hashes?).ok()?;
    if files.len() != hashes.len() {
        return None;
    }
    let is_sheet = |path: &Path| {
        path.extension()
            .is_some_and(|kind| kind.eq_ignore_ascii_case("cue"))
    };
    let mut tracks = files
        .iter()
        .zip(hashes)
        .filter(|(file, _)| !is_sheet(&file.path))
        .map(|(_, hashes)| Some(hashes.sha1?.to_ascii_lowercase()))
        .collect::<Option<Vec<_>>>()?;
    tracks.sort();
    (!tracks.is_empty()).then_some(tracks)
}

/// Where a result goes: its list, that list's version, and the (game, file) the
/// list calls the same dump now, where that is another name.
pub type EntryMove<'a> = (
    &'a GoneResult,
    &'a InstalledList,
    Option<String>,
    Option<(String, String)>,
);

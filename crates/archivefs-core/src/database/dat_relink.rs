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
    /// Re-check notes moved with them.
    pub notes_moved: usize,
}

impl RelinkReport {
    /// Results left as they were, for any reason.
    pub fn left(&self) -> usize {
        self.ambiguous + self.no_equal_list + self.no_digest + self.already_there
    }

    /// One line for a log: what moved and why the rest did not.
    pub fn line(&self) -> String {
        format!(
            "kept {}; left {}: no digest {}, list content changed or not installed {}, \
             several equal lists {}, already present {}",
            self.relinked,
            self.left(),
            self.no_digest,
            self.no_equal_list,
            self.ambiguous,
            self.already_there
        )
    }
}

impl Database {
    /// Moves every saved result whose list id is no longer installed to the
    /// installed list with exactly the same content digest, in one
    /// transaction, keeping each replaced row in the identity history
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
        let transaction = self
            .connection
            .transaction()
            .map_err(|error| db_error("failed to start a relink of saved results", error))?;
        for (id, archive_id, old_id, digest, list) in moves {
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
            transaction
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
                     FROM library_dat_identities d WHERE d.id = ?1",
                    params![id, now],
                )
                .map_err(|error| db_error("failed to keep a result before a relink", error))?;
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
                .map(|platform| crate::dat::dim_contents::answer_digest(platform, &digest));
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
        Ok(report)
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
            let mut statement = self
                .connection
                .prepare(
                    "SELECT id, archive_id, \
                       json_extract(f, '$.source.ecosystem'), \
                       json_extract(f, '$.source.catalogue_names[0]'), \
                       json_extract(f, '$.matched_entries[0].game_name'), \
                       json_extract(f, '$.matched_entries[0].rom_name'), \
                       json_extract(f, '$.audited_hashes.size_bytes'), \
                       json_extract(f, '$.hash_evidence.matched_algorithm'), \
                       json_extract(f, '$.hash_evidence.matched_value'), \
                       json_array_length(f, '$.matched_entries') \
                     FROM (SELECT id, archive_id, CAST(facts_json AS TEXT) AS f \
                           FROM library_dat_identities \
                           WHERE dat_source_id = ?1 \
                             AND verification_state = 'verified_single_match')",
                )
                .map_err(|error| {
                    db_error(
                        "failed to read results of a list no longer installed",
                        error,
                    )
                })?;
            let rows = statement
                .query_map([old_id], |row| {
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
                    ))
                })
                .map_err(|error| {
                    db_error(
                        "failed to read results of a list no longer installed",
                        error,
                    )
                })?;
            for row in rows {
                let (id, archive_id, ecosystem, list, game, rom, size, algorithm, value, entries) =
                    row.map_err(|error| db_error("failed to read a result", error))?;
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
                    old_id: old_id.clone(),
                    ecosystem,
                    list,
                    entry: ListedEntry {
                        game,
                        rom,
                        size: u64::try_from(size).unwrap_or(u64::MAX),
                        algorithm: algorithm.to_ascii_lowercase(),
                        value: value.to_ascii_lowercase(),
                    },
                });
            }
        }
        Ok(out)
    }

    /// Moves each result in `moves` to its list, in one transaction, keeping
    /// the replaced row in the history (`replaced_by_state =
    /// 'relinked_by_entry'`). The result's facts then name the new list and
    /// its digest: the entry it matched is in that list unchanged. A game
    /// that already has a result from the new list keeps that one.
    pub fn relink_results_by_entry(
        &mut self,
        moves: &[(i64, i64, &InstalledList)],
    ) -> Result<RelinkReport> {
        let mut report = RelinkReport::default();
        if moves.is_empty() {
            return Ok(report);
        }
        let now = now_utc_string();
        let transaction = self
            .connection
            .transaction()
            .map_err(|error| db_error("failed to start a relink of saved results", error))?;
        for (id, archive_id, list) in moves {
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
            transaction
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
                     FROM library_dat_identities d WHERE d.id = ?1",
                    params![id, now],
                )
                .map_err(|error| db_error("failed to keep a result before a relink", error))?;
            transaction
                .execute(
                    "UPDATE library_dat_identities SET dat_source_id = ?2, updated_at = ?3, \
                     facts_json = CAST(json_set(CAST(facts_json AS TEXT), \
                         '$.source.source_id', ?2, '$.source.dat_path', ?4, \
                         '$.source.catalogue_sha256', ?5, \
                         '$.matched_entries[0].source_id', ?2) AS BLOB) \
                     WHERE id = ?1",
                    params![
                        id,
                        list.source_id,
                        now,
                        list.path.to_string_lossy(),
                        list.sha256
                    ],
                )
                .map_err(|error| db_error("failed to move a result to its list", error))?;
            report.relinked += 1;
        }
        transaction
            .commit()
            .map_err(|error| db_error("failed to save a relink of saved results", error))?;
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
    pub ecosystem: String,
    /// The list's own name (its header), e.g. "Nintendo - Game Boy Advance".
    pub list: String,
    pub entry: ListedEntry,
}

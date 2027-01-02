//! The systems the person's library actually contains (read-only summary).
use super::{Database, db_error};
use std::collections::BTreeMap;

/// System -> (who made the list, how many files), one entry for each maker.
pub type FilesByProvider = BTreeMap<String, Vec<(crate::dat::model::DatEcosystem, usize)>>;

/// Files a list verified by their own contents, with the list's maker; kinds
/// of list shown as one provider have one name.
const FILES_VERIFIED: &str = "SELECT archive_id, CASE dat_ecosystem \
    WHEN 'generic_clr_mame_pro' THEN 'generic_logiqx' \
    WHEN 'm_a_m_e_arcade' THEN 'm_a_m_e_software_list' \
    ELSE dat_ecosystem END \
    FROM library_dat_identities WHERE verification_state='verified_single_match' \
    AND revision_marked_stale=0 AND dat_ecosystem IS NOT NULL";

/// Sets checked as a whole: complete, with every set they need. The maker is
/// saved here as JSON, with quotation marks; a result from before it was
/// noted was an arcade one.
const SETS_COMPLETE: &str = "SELECT archive_id, \
    CASE TRIM(COALESCE(ecosystem, 'm_a_m_e_arcade'), '\"') \
    WHEN 'generic_clr_mame_pro' THEN 'generic_logiqx' \
    WHEN 'm_a_m_e_arcade' THEN 'm_a_m_e_software_list' \
    ELSE TRIM(ecosystem, '\"') END \
    FROM dat_set_audit_results WHERE archive_id IS NOT NULL AND stale=0 \
    AND set_state_json='\"complete\"' \
    AND dependency_state_json IN ('\"satisfied\"', '\"not_applicable\"')";

/// Arcade sets checked as a whole that lack something.
const SETS_INCOMPLETE: &str = "SELECT archive_id, \
    CASE ecosystem WHEN '\"f_b_neo\"' THEN 'f_b_neo' ELSE 'm_a_m_e_software_list' END \
    FROM dat_set_audit_results WHERE archive_id IS NOT NULL AND stale=0 \
    AND (ecosystem IS NULL OR ecosystem IN \
    ('\"m_a_m_e_arcade\"', '\"m_a_m_e_software_list\"', '\"f_b_neo\"')) \
    AND (set_state_json='\"incomplete\"' \
    OR set_state_json='\"complete\"' AND dependency_state_json='\"missing\"')";

impl Database {
    /// Current platform assignment -> number of present games, for every
    /// source folder still configured. Read-only.
    pub fn library_platform_counts(&self) -> crate::Result<BTreeMap<String, usize>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT p.platform, COUNT(*) FROM archives a \
                 JOIN source_folders s ON s.id=a.source_folder_id \
                 JOIN platform_assignments p ON p.archive_id=a.id AND p.is_current=1 \
                 WHERE a.last_verified_missing_at IS NULL AND s.removed_from_config_at IS NULL \
                 AND p.platform IS NOT NULL AND p.platform != '' GROUP BY p.platform",
            )
            .map_err(|e| db_error("prepare library platform counts", e))?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|e| db_error("read library platform counts", e))?;
        let mut counts = BTreeMap::new();
        for row in rows {
            let (platform, count) = row.map_err(|e| db_error("read library platform row", e))?;
            counts.insert(platform, count.max(0) as usize);
        }
        Ok(counts)
    }

    /// System -> who made the list (as saved with the result) -> how many
    /// present files it verified. A file counts once for each of them,
    /// however many of its lists or entries name it; kinds of list shown as
    /// one provider are counted as one. A complete arcade set is saved as a
    /// set result, not as a file's own match; both count, by the rule of
    /// [`crate::dat::collection_counts`]. Read-only.
    pub fn verified_files_by_ecosystem(&self) -> crate::Result<FilesByProvider> {
        self.files_by_ecosystem(&format!("{FILES_VERIFIED} UNION {SETS_COMPLETE}"))
    }

    /// The same for arcade sets that were recognised and lack something: a
    /// file of their own, or another set they need. Never one that
    /// [`Self::verified_files_by_ecosystem`] counts for that provider.
    pub fn incomplete_sets_by_ecosystem(&self) -> crate::Result<FilesByProvider> {
        self.files_by_ecosystem(&format!(
            "{SETS_INCOMPLETE} EXCEPT SELECT * FROM ({FILES_VERIFIED} UNION {SETS_COMPLETE})"
        ))
    }

    /// `results`: a fixed query for (archive_id, made_by).
    fn files_by_ecosystem(&self, results: &str) -> crate::Result<FilesByProvider> {
        let mut statement = self
            .connection
            .prepare(&format!(
                "WITH results(archive_id, made_by) AS ({results}) \
                 SELECT p.platform, r.made_by, COUNT(DISTINCT a.id) \
                 FROM results r \
                 JOIN archives a ON a.id=r.archive_id \
                 JOIN source_folders s ON s.id=a.source_folder_id \
                 JOIN platform_assignments p ON p.archive_id=a.id AND p.is_current=1 \
                 WHERE a.last_verified_missing_at IS NULL AND s.removed_from_config_at IS NULL \
                 AND p.platform IS NOT NULL AND p.platform != '' \
                 GROUP BY p.platform, r.made_by"
            ))
            .map_err(|e| db_error("prepare files by provider", e))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|e| db_error("read files by provider", e))?;
        let mut counts = FilesByProvider::new();
        for row in rows {
            let (platform, ecosystem, files) =
                row.map_err(|e| db_error("read files by provider row", e))?;
            // A word a newer build wrote is left out, not guessed.
            if let Ok(ecosystem) = serde_json::from_value(serde_json::Value::String(ecosystem)) {
                counts
                    .entry(platform)
                    .or_default()
                    .push((ecosystem, files.max(0) as usize));
            }
        }
        Ok(counts)
    }

    /// The file name and full path of every present game of `platform`
    /// (current assignment), for working out which file formats the person
    /// owns. Read-only; no file is opened.
    pub fn library_files_of_platform(
        &self,
        platform: &str,
    ) -> crate::Result<Vec<(String, std::path::PathBuf)>> {
        use std::os::unix::ffi::OsStringExt;
        let mut statement = self
            .connection
            .prepare(
                "SELECT a.file_name_cached, a.absolute_path_cached FROM archives a \
                 JOIN source_folders s ON s.id=a.source_folder_id \
                 JOIN platform_assignments p ON p.archive_id=a.id AND p.is_current=1 \
                 WHERE a.last_verified_missing_at IS NULL AND s.removed_from_config_at IS NULL \
                 AND p.platform = ?1",
            )
            .map_err(|e| db_error("prepare library files of platform", e))?;
        let rows = statement
            .query_map([platform], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .map_err(|e| db_error("read library files of platform", e))?;
        let mut files = Vec::new();
        for row in rows {
            let (name, path) = row.map_err(|e| db_error("read library file row", e))?;
            files.push((
                String::from_utf8_lossy(&name).into_owned(),
                std::path::PathBuf::from(std::ffi::OsString::from_vec(path)),
            ));
        }
        Ok(files)
    }
}

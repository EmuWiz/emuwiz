//! The systems the person's library actually contains (read-only summary).
use super::{Database, db_error};
use std::collections::BTreeMap;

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
    /// one provider are counted as one. Read-only.
    pub fn verified_files_by_ecosystem(
        &self,
    ) -> crate::Result<BTreeMap<String, Vec<(crate::dat::model::DatEcosystem, usize)>>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT p.platform, CASE d.dat_ecosystem \
                 WHEN 'generic_clr_mame_pro' THEN 'generic_logiqx' \
                 WHEN 'm_a_m_e_arcade' THEN 'm_a_m_e_software_list' \
                 ELSE d.dat_ecosystem END AS made_by, COUNT(DISTINCT a.id) \
                 FROM library_dat_identities d \
                 JOIN archives a ON a.id=d.archive_id \
                 JOIN source_folders s ON s.id=a.source_folder_id \
                 JOIN platform_assignments p ON p.archive_id=a.id AND p.is_current=1 \
                 WHERE a.last_verified_missing_at IS NULL AND s.removed_from_config_at IS NULL \
                 AND p.platform IS NOT NULL AND p.platform != '' \
                 AND d.verification_state='verified_single_match' \
                 AND d.revision_marked_stale=0 AND d.dat_ecosystem IS NOT NULL \
                 GROUP BY p.platform, made_by",
            )
            .map_err(|e| db_error("prepare verified files by provider", e))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|e| db_error("read verified files by provider", e))?;
        let mut counts: BTreeMap<String, Vec<_>> = BTreeMap::new();
        for row in rows {
            let (platform, ecosystem, files) =
                row.map_err(|e| db_error("read verified files row", e))?;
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

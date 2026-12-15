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
}

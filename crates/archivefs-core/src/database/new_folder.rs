//! Lists one folder EmuWiz itself just made inside a game folder, without
//! searching that whole game folder again.

use super::catalogue_health::latest_actual_attempt;
use super::{Database, RegisteredSourceFolder, assign_platform_for_scanned_archive, db_error};
use crate::{
    ArchiveFsError, ArchiveScanDiscovery, ArchiveScanner, Config, Result, SourceFolderConfig,
};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub(super) fn refuse(why: &str) -> ArchiveFsError {
    ArchiveFsError::Scanner(why.to_owned())
}

/// Adds what the ordinary scan finds in `folder` to the library, and returns
/// how many entries that is. `folder` must be a real folder inside an enabled
/// game folder. Only entries in it are written: nothing is marked missing and
/// no scan is recorded, so the next search still checks everything.
pub fn list_new_folder_at(
    config_path: &Path,
    database_path: &Path,
    folder: &Path,
) -> Result<usize> {
    let mount_root = crate::configured_mount_root_at(config_path)?;
    let (mut database, source) = open_owner(config_path, database_path, folder)?;
    if std::fs::canonicalize(folder).ok().as_deref() != Some(folder) {
        return Err(refuse("the folder is reached through a link"));
    }
    let mut excluded = source.excluded_source_roots.clone();
    excluded.extend(crate::mount_root_scan_exclusions(&source.path, &mount_root));
    if excluded.iter().any(|root| folder.starts_with(root)) {
        return Err(refuse("the folder is left out of the library scan"));
    }

    let config = Config {
        configured_source_roots: None,
        source_folders: vec![source.path.clone()],
        mount_root: PathBuf::new(),
        ratarmount_bin: String::new(),
        master_rom_root: None,
    };
    let mut found = ArchiveScanDiscovery::default();
    ArchiveScanner::new(&config)
        .with_listed_discs(database.listed_disc_paths(&source)?)
        .scan_source(
            &source.path,
            folder,
            &mut found,
            Some(source.id),
            &HashMap::new(),
            &excluded,
        )?;
    // Anything out of the ordinary is left to the full search.
    if found.stopped
        || found.scan_errors_total > 0
        || !found.nested_areas.is_empty()
        || !found.linked_rows.is_empty()
        || found.archives.is_empty()
    {
        return Err(refuse("the folder needs an ordinary search"));
    }

    database.begin_catalogue_refresh()?;
    let _unfinished = crate::exit_hold::unfinished_write(database.path());
    let saved = save(&mut database, &source, &found.archives)
        .and_then(|()| database.commit_catalogue_refresh());
    if let Err(error) = saved {
        database.rollback_catalogue_refresh();
        return Err(error);
    }
    Ok(found.archives.len())
}

/// The other half: `folder`, taken out of its game folder by an Undo, leaves
/// the library without a new search of that game folder. Returns how many
/// entries were marked missing.
///
/// Only entries in `folder` are looked at, and the ordinary rule decides: the
/// last search of the game folder was complete, on this very drive, and the
/// file is really gone. Anything else is an error that leaves the entries as
/// they were, for the next search.
pub fn unlist_removed_folder_at(
    config_path: &Path,
    database_path: &Path,
    folder: &Path,
) -> Result<usize> {
    let gone = std::fs::symlink_metadata(folder)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
    if !gone {
        return Err(refuse("the folder is still there"));
    }
    let parent = folder.parent();
    if parent
        .and_then(|parent| std::fs::canonicalize(parent).ok())
        .as_deref()
        != parent
    {
        return Err(refuse("the folder was reached through a link"));
    }
    let (mut database, source) = open_owner(config_path, database_path, folder)?;
    let (inside, others) = database.listed_in(source.id, &[folder])?;
    if inside.is_empty() {
        return Ok(0);
    }
    let Some((run, ..)) = latest_actual_attempt(&database.connection, source.id)? else {
        return Err(refuse("the game folder was never searched"));
    };
    let _unfinished = crate::exit_hold::unfinished_write(database.path());
    let marked = database.mark_unseen_archives_missing(run, source.id, &others, &[])?;
    if usize::try_from(marked).ok() != Some(inside.len()) {
        return Err(refuse("not every entry could be taken off the list"));
    }
    Ok(inside.len())
}

/// The library, and the enabled game folder that `folder` belongs to.
fn open_owner(
    config_path: &Path,
    database_path: &Path,
    folder: &Path,
) -> Result<(Database, RegisteredSourceFolder)> {
    let sources = crate::load_source_folder_configs_from(config_path)?;
    let mut database = Database::open_or_create(database_path)?;
    let source = crate::register_configured_sources(&mut database, &sources)?
        .into_iter()
        .filter(|source| folder != source.path && folder.starts_with(&source.path))
        .max_by_key(|source| source.path.components().count())
        .filter(|source| source.role.may_enter_game_scan())
        .filter(|source| is_enabled(&sources, &source.path))
        .ok_or_else(|| refuse("the folder is not inside an enabled game folder"))?;
    Ok((database, source))
}

impl Database {
    /// The entries of `source` not marked missing: at or in `places`, and the
    /// others.
    pub(super) fn listed_in(&self, source: i64, places: &[&Path]) -> Result<(Vec<i64>, Vec<i64>)> {
        let failed = |error| db_error("read the entries of a removed folder", error);
        let mut statement = self
            .connection
            .prepare(
                "SELECT id, absolute_path_cached FROM archives \
                 WHERE source_folder_id = ?1 AND last_verified_missing_at IS NULL",
            )
            .map_err(failed)?;
        let rows = statement
            .query_map([source], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .map_err(failed)?;
        let (mut inside, mut others) = (Vec::new(), Vec::new());
        for row in rows {
            let (id, path) = row.map_err(failed)?;
            let path = Path::new(OsStr::from_bytes(&path));
            if places.iter().any(|place| path.starts_with(place)) {
                inside.push(id);
            } else {
                others.push(id);
            }
        }
        Ok((inside, others))
    }
}

pub(super) fn is_enabled(sources: &[SourceFolderConfig], path: &Path) -> bool {
    sources
        .iter()
        .any(|source| source.enabled && source.path == path)
}

fn save(
    database: &mut Database,
    source: &RegisteredSourceFolder,
    archives: &[crate::Archive],
) -> Result<()> {
    let identity = same_drive(database, source)?;
    for archive in archives {
        if !archive.identity.inspection_problems.is_empty() {
            return Err(refuse("a file could not be read safely"));
        }
        save_row(database, source, identity, archive, false)?;
    }
    Ok(())
}

/// The game folder, on the same drive as last time, as for every scan.
pub(super) fn same_drive(
    database: &mut Database,
    source: &RegisteredSourceFolder,
) -> Result<(u64, u64)> {
    let identity = crate::catalogue_health::source_root_identity(&source.path)
        .ok_or_else(|| refuse("the game folder cannot be read"))?;
    if !database.bind_scan_source(source.id, identity)? {
        return Err(refuse("the game folder is on another drive than before"));
    }
    Ok(identity)
}

/// Lists one entry the scanner found, if it is still the file it looked at.
/// `links`: an entry below a followed system link is taken too. Returns
/// whether it is new.
pub(super) fn save_row(
    database: &mut Database,
    source: &RegisteredSourceFolder,
    identity: (u64, u64),
    archive: &crate::Archive,
    links: bool,
) -> Result<bool> {
    let directory = archive.kind == crate::ArchiveKind::GameDirectory;
    let there = crate::catalogue_health::observe_owned(
        &source.path,
        Some(identity),
        &archive.path,
        directory,
    )
    .is_present()
        || links
            && crate::catalogue_health::owned_link_row(
                &source.path,
                Some(identity),
                &archive.path,
                directory,
                false,
            );
    if !there {
        return Err(refuse("a file could not be read safely"));
    }
    crate::revalidate_archive_within(archive, None)?;
    let row = database.upsert_archive(source.id, &source.path, archive)?;
    // A ZIP's mark is decided by the look inside it, just below.
    if archive.kind != crate::ArchiveKind::Zip {
        database.set_inspection_retry_mark(row.archive_id, false)?;
    }
    database.persist_scan_fingerprint(source.id, &source.path, archive)?;
    assign_platform_for_scanned_archive(
        database,
        source,
        archive,
        row.archive_id,
        true,
        row.change != super::ArchiveChangeKind::Unchanged,
    )?;
    if links && row.change == super::ArchiveChangeKind::Changed {
        // What was read from the file before no longer stands.
        database.persist_identity_report(row.archive_id, archive, None)?;
    }
    Ok(row.change == super::ArchiveChangeKind::New)
}

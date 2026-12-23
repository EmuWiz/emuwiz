//! Lists one folder EmuWiz itself just made inside a game folder, without
//! searching that whole game folder again.

use super::{Database, assign_platform_for_scanned_archive};
use crate::{
    ArchiveFsError, ArchiveScanDiscovery, ArchiveScanner, Config, Result, SourceFolderConfig,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn refuse(why: &str) -> ArchiveFsError {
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
    let sources = crate::load_source_folder_configs_from(config_path)?;
    let mount_root = crate::configured_mount_root_at(config_path)?;
    let mut database = Database::open_or_create(database_path)?;
    let registered = crate::register_configured_sources(&mut database, &sources)?;
    let source = registered
        .into_iter()
        .filter(|source| folder != source.path && folder.starts_with(&source.path))
        .max_by_key(|source| source.path.components().count())
        .filter(|source| source.role.may_enter_game_scan())
        .filter(|source| is_enabled(&sources, &source.path))
        .ok_or_else(|| refuse("the folder is not inside an enabled game folder"))?;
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

fn is_enabled(sources: &[SourceFolderConfig], path: &Path) -> bool {
    sources
        .iter()
        .any(|source| source.enabled && source.path == path)
}

fn save(
    database: &mut Database,
    source: &super::RegisteredSourceFolder,
    archives: &[crate::Archive],
) -> Result<()> {
    // The same drive as last time, as for every scan.
    let identity = crate::catalogue_health::source_root_identity(&source.path);
    let Some(known) = identity else {
        return Err(refuse("the game folder cannot be read"));
    };
    if !database.bind_scan_source(source.id, known)? {
        return Err(refuse("the game folder is on another drive than before"));
    }
    for archive in archives {
        if !archive.identity.inspection_problems.is_empty()
            || !crate::catalogue_health::observe_owned(&source.path, identity, &archive.path, false)
                .is_present()
        {
            return Err(refuse("a file could not be read safely"));
        }
        crate::revalidate_archive_within(archive, None)?;
        let row = database.upsert_archive(source.id, &source.path, archive)?;
        database.set_inspection_retry_mark(row.archive_id, false)?;
        database.persist_scan_fingerprint(source.id, &source.path, archive)?;
        assign_platform_for_scanned_archive(database, source, archive, row.archive_id, true)?;
    }
    Ok(())
}

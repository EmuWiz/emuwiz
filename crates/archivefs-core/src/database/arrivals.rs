//! Lists what arrived in a game folder while EmuWiz was open (a finished
//! download), by the ordinary scan of the one system folder it is in.

use super::catalogue_health::latest_actual_attempt;
use super::new_folder::{is_enabled, refuse, same_drive, save_row};
use super::{Database, RegisteredSourceFolder, db_error};
use crate::{Archive, ArchiveScanner, Config, Result, ScanFingerprint};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A file changed more recently than this may still be growing.
const STILL_FRESH: Duration = Duration::from_secs(15);

/// What came of the paths that were looked at.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Arrived {
    /// Games that were not listed before.
    pub added: Vec<PathBuf>,
    /// Games listed before whose file or system changed.
    pub updated: Vec<PathBuf>,
    /// Entries whose file is gone (moved or deleted by the person).
    pub gone: usize,
    /// Changed a moment ago: to be looked at again shortly.
    pub fresh: Vec<PathBuf>,
    /// Not whole yet: a package shorter than it says it is, or a file whose
    /// inspection could not finish. Looked at again when it changes.
    pub unfinished: Vec<PathBuf>,
    /// Folders that need an ordinary search, and why.
    pub refused: Vec<(PathBuf, String)>,
}

/// Looks at the system folders holding `paths` and lists what is new or
/// changed in them. The rules, the systems and the grouping are the ordinary
/// scan's; unchanged files are not read again, nothing is hashed, and no
/// scan is recorded. `busy` are files known to be still written.
///
/// A game that is no longer at one of `paths` is marked missing, under the
/// ordinary rule for that, so a moved game is not listed twice.
pub fn list_arrivals_at(
    config_path: &Path,
    database_path: &Path,
    paths: &[PathBuf],
    busy: &[PathBuf],
) -> Result<Arrived> {
    list_arrivals_except(config_path, database_path, paths, busy, &[])
}

/// [`list_arrivals_at`] for what arrived while EmuWiz was closed, at the
/// lowest priority: `unchanged` are folders in the same systems that need no
/// look (see [`crate::folder_watch::FolderWatch::unchanged_at_start`]).
pub fn list_arrivals_at_start(
    config_path: &Path,
    database_path: &Path,
    paths: &[PathBuf],
    busy: &[PathBuf],
    unchanged: &[PathBuf],
) -> Result<Arrived> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                crate::dat::auto_identify::lower_this_thread_priority();
                list_arrivals_except(config_path, database_path, paths, busy, unchanged)
            })
            .join()
            .unwrap_or_else(|_| Err(refuse("the look for new games stopped unexpectedly")))
    })
}

fn list_arrivals_except(
    config_path: &Path,
    database_path: &Path,
    paths: &[PathBuf],
    busy: &[PathBuf],
    unchanged: &[PathBuf],
) -> Result<Arrived> {
    let mount_root = crate::configured_mount_root_at(config_path)?;
    let sources = crate::load_source_folder_configs_from(config_path)?;
    let mut database = Database::open_or_create(database_path)?;
    let registered = crate::register_configured_sources(&mut database, &sources)?;
    let mut by_source: BTreeMap<usize, Vec<&PathBuf>> = BTreeMap::new();
    for path in paths {
        let owner = registered
            .iter()
            .enumerate()
            .filter(|(_, source)| *path != source.path && path.starts_with(&source.path))
            .max_by_key(|(_, source)| source.path.components().count());
        if let Some((index, source)) = owner
            && source.role.may_enter_game_scan()
            && is_enabled(&sources, &source.path)
        {
            by_source.entry(index).or_default().push(path);
        }
    }
    let mut arrived = Arrived::default();
    for (index, paths) in by_source {
        let source = &registered[index];
        let mut found = Arrived::default();
        let mut left_out = crate::mount_root_scan_exclusions(&source.path, &mount_root);
        left_out.extend(
            unchanged
                .iter()
                .filter(|folder| folder.starts_with(&source.path))
                .cloned(),
        );
        match list_in(&mut database, source, &paths, busy, left_out, &mut found) {
            Ok(()) => {
                arrived.added.append(&mut found.added);
                arrived.updated.append(&mut found.updated);
                arrived.gone += found.gone;
                arrived.fresh.append(&mut found.fresh);
                arrived.unfinished.append(&mut found.unfinished);
            }
            Err(error) => arrived
                .refused
                .push((source.path.clone(), error.to_string())),
        }
    }
    if !arrived.added.is_empty() || !arrived.updated.is_empty() {
        // The person's own choices of system reach the new entries, as after
        // every scan.
        let store = crate::manual_platform_choices::store_path(database.path());
        if store.exists()
            && let Err(error) = crate::manual_platform_choices::restore(&mut database, &store)
        {
            log::warn!("remembered system choices not restored: {error}");
        }
        let store = crate::confirmed_folders::store_path(database.path());
        if store.exists()
            && let Err(error) = crate::confirmed_folders::apply(&mut database, &store)
        {
            log::warn!("confirmed system folders not applied: {error}");
        }
    }
    Ok(arrived)
}

fn list_in(
    database: &mut Database,
    source: &RegisteredSourceFolder,
    paths: &[&PathBuf],
    busy: &[PathBuf],
    left_out: Vec<PathBuf>,
    arrived: &mut Arrived,
) -> Result<()> {
    // The first folder below the game folder: one system.
    let systems: BTreeSet<OsString> = paths
        .iter()
        .filter_map(|path| path.strip_prefix(&source.path).ok())
        .filter_map(|inside| inside.components().next())
        .map(|first| first.as_os_str().to_owned())
        .collect();
    let in_scope = |relative: &Path| {
        relative
            .components()
            .next()
            .is_some_and(|first| systems.contains(first.as_os_str()))
    };
    let known: HashMap<PathBuf, ScanFingerprint> = database
        .load_scan_fingerprints(source.id)?
        .into_iter()
        .filter(|fingerprint| in_scope(&fingerprint.relative_path))
        .map(|fingerprint| (fingerprint.relative_path.clone(), fingerprint))
        .collect();
    let away = database.missing_in(source.id)?;
    let mut excluded = source.excluded_source_roots.clone();
    excluded.extend(left_out);
    let entries = std::fs::read_dir(&source.path)
        .map_err(|error| crate::ArchiveFsError::io(source.path.clone(), error))?;
    for entry in entries.flatten() {
        if !systems.contains(&entry.file_name()) {
            excluded.push(entry.path());
        }
    }
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![source.path.clone()],
        mount_root: PathBuf::new(),
        ratarmount_bin: String::new(),
        master_rom_root: None,
    };
    let fingerprints: Vec<_> = known
        .values()
        .map(|fingerprint| (source.id, fingerprint.clone()))
        .collect();
    let listed = database.listed_disc_paths(source)?;
    let found = ArchiveScanner::new(&config)
        .with_listed_discs(listed)
        .scan_archives_watched(&fingerprints, &excluded, &mut |_: u64| {})?;
    // A drive mounted inside the game folder has its own rules for what
    // belongs to it; only the ordinary search knows them.
    if !found.nested_areas.is_empty() {
        return Err(refuse(
            "another drive is mounted inside this folder, so new games there need Search for Games",
        ));
    }
    let now = SystemTime::now();
    let mut rows = Vec::new();
    for archive in found.archives {
        let relative = archive
            .path
            .strip_prefix(&source.path)
            .unwrap_or(&archive.path);
        let before = known.get(relative);
        if before.is_some_and(|before| unchanged(before, &archive)) && !away.contains(&archive.path)
        {
            continue;
        }
        // A game folder is busy while anything in it is.
        if busy.iter().any(|path| path.starts_with(&archive.path)) || is_fresh(&archive, now) {
            arrived.fresh.push(archive.path);
        } else if !archive.identity.inspection_problems.is_empty()
            || crate::package_kind::is_shorter_than_it_says(&archive.path)
        {
            arrived.unfinished.push(archive.path);
        } else {
            rows.push(archive);
        }
    }

    let identity = same_drive(database, source)?;
    database.begin_catalogue_refresh()?;
    let _unfinished = crate::exit_hold::unfinished_write(database.path());
    let mut save = || -> Result<()> {
        for archive in &rows {
            // One file that went away or grew meanwhile costs only itself.
            match save_row(database, source, identity, archive, true) {
                Ok(true) => arrived.added.push(archive.path.clone()),
                Ok(false) => arrived.updated.push(archive.path.clone()),
                Err(error) => {
                    log::info!("arrival not listed yet: {error}");
                    arrived.fresh.push(archive.path.clone());
                }
            }
        }
        Ok(())
    };
    let saved = save().and_then(|()| database.commit_catalogue_refresh());
    if let Err(error) = saved {
        database.rollback_catalogue_refresh();
        return Err(error);
    }

    let gone: Vec<&Path> = paths
        .iter()
        .map(|path| path.as_path())
        .filter(|path| {
            std::fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        })
        .collect();
    if !gone.is_empty()
        && let Some((run, ..)) = latest_actual_attempt(&database.connection, source.id)?
    {
        let (inside, others) = database.listed_in(source.id, &gone)?;
        if !inside.is_empty() {
            // Refused by the ordinary rule: the next search decides.
            match database.mark_unseen_archives_missing(run, source.id, &others, &[]) {
                Ok(marked) => arrived.gone = usize::try_from(marked).unwrap_or(0),
                Err(error) => log::info!("moved games are left to the next search: {error}"),
            }
        }
    }
    Ok(())
}

impl Database {
    /// When the last search of the game folder at `path` began (Unix
    /// seconds), if that search was complete.
    pub(crate) fn last_complete_search(&self, path: &Path) -> Result<Option<i64>> {
        use rusqlite::OptionalExtension;
        let failed = |error| db_error("read when a game folder was searched", error);
        let source: Option<i64> = self
            .connection
            .query_row(
                "SELECT id FROM source_folders \
                 WHERE CAST(path AS BLOB) = ?1 AND removed_from_config_at IS NULL",
                [path.as_os_str().as_bytes()],
                |row| row.get(0),
            )
            .optional()
            .map_err(failed)?;
        let Some(source) = source else {
            return Ok(None);
        };
        match latest_actual_attempt(&self.connection, source)? {
            Some((run, crate::catalogue_health::ScanCoverageState::Complete, _)) => self
                .connection
                .query_row(
                    "SELECT CAST(strftime('%s', started_at) AS INTEGER) FROM scan_runs WHERE id = ?1",
                    [run],
                    |row| row.get(0),
                )
                .map_err(failed),
            _ => Ok(None),
        }
    }

    /// The files of `source` that are marked missing: one that is back is
    /// listed again though it did not change.
    fn missing_in(&self, source: i64) -> Result<BTreeSet<PathBuf>> {
        let failed = |error| db_error("read the missing entries of a game folder", error);
        let mut statement = self
            .connection
            .prepare(
                "SELECT absolute_path_cached FROM archives \
                 WHERE source_folder_id = ?1 AND last_verified_missing_at IS NOT NULL",
            )
            .map_err(failed)?;
        let rows = statement
            .query_map([source], |row| row.get::<_, Vec<u8>>(0))
            .map_err(failed)?;
        rows.map(|path| Ok(PathBuf::from(OsStr::from_bytes(&path.map_err(failed)?))))
            .collect()
    }
}

/// Whether the entry is as the library has it: the same file, the same system.
fn unchanged(before: &ScanFingerprint, now: &Archive) -> bool {
    let modified = now
        .identity
        .modified_time
        .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|since| since.as_nanos() as i128);
    now.identity.size_bytes == Some(before.size_bytes)
        && modified == Some(before.modified_time_ns)
        && now.identity.platform == before.platform
        && now.kind == before.archive_kind
}

fn is_fresh(archive: &Archive, now: SystemTime) -> bool {
    archive
        .identity
        .modified_time
        .and_then(|time| now.duration_since(time).ok())
        .is_some_and(|age| age < STILL_FRESH)
}

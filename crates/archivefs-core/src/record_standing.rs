//! One answer to "is this library record a current game" (owner, r11):
//! current, missing, unavailable or obsolete, shared by the library,
//! identification, renaming, duplicates, artwork and cleanup. Obsolete
//! records (an old location a rename or move replaced, or a record of a
//! folder removed from the settings whose file is gone) stay readable as
//! history but are never listed or counted as games.
//!
//! Built only from what [`crate::catalogue_supersession`] already decides;
//! nothing here writes, and the only reads are bounded looks at the paths
//! of records whose folder was removed from the settings.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::PersistedArchive;
use crate::catalogue_supersession::{self as supersession, Retirement};

/// Where a library record stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordStanding {
    /// A game of a folder in the settings (or an installed game).
    Current,
    /// A game of a folder in the settings whose file was found gone.
    Missing,
    /// The record's storage did not answer or is not connected, so whether
    /// its file is there is not known. `removed_folder`: its folder is no
    /// longer in the settings, so it is not a current game either way.
    Unavailable { removed_folder: bool },
    /// History, never a current game.
    Obsolete(Obsolete),
}

/// Why a record is history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Obsolete {
    /// A rename or move replaced it with a current record.
    Superseded,
    /// Its folder was removed from the settings and its file is gone.
    Retired(Retirement),
}

impl RecordStanding {
    /// Whether pages list and count it as a game (a missing game is listed,
    /// as missing).
    pub fn is_current_game(self) -> bool {
        matches!(
            self,
            Self::Current
                | Self::Missing
                | Self::Unavailable {
                    removed_folder: false
                }
        )
    }
}

/// What a bounded look at a path of a removed folder found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathLook {
    There,
    /// The storage answered and the path is not there.
    Gone,
    /// No answer in time, or its folder's storage is not there at all.
    NoAnswer,
}

/// The standing of every record in `archives`. `configured` holds the ids of
/// the folders in the settings; `renames` are EmuWiz's own applied renames;
/// `look` is asked only for records of removed folders that no current
/// record replaces.
pub fn record_standings(
    archives: &[PersistedArchive],
    renames: &[(PathBuf, PathBuf)],
    configured: &HashSet<i64>,
    look: impl Fn(&PersistedArchive) -> PathLook,
) -> HashMap<i64, RecordStanding> {
    let installed =
        |a: &PersistedArchive| a.archive_kind == crate::database::INSTALLED_GAME_ARCHIVE_KIND;
    // An installed game's own folder counts as removed from the settings; it
    // is judged by its own presence, never retired with its folder.
    let effective: HashSet<i64> = configured
        .iter()
        .copied()
        .chain(
            archives
                .iter()
                .filter(|a| installed(a))
                .map(|a| a.source_folder_id),
        )
        .collect();
    let superseded = supersession::hiding_supersessions(archives, renames, Some(&effective));
    let mut looked: HashMap<i64, PathLook> = HashMap::new();
    for archive in archives {
        if !effective.contains(&archive.source_folder_id) && !superseded.contains_key(&archive.id) {
            looked.insert(archive.id, look(archive));
        }
    }
    let gone: HashSet<&Path> = archives
        .iter()
        .filter(|a| looked.get(&a.id) == Some(&PathLook::Gone))
        .map(|a| a.absolute_path.as_path())
        .collect();
    let retired =
        supersession::retire_absent_old_location_rows(archives, &superseded, &effective, |path| {
            gone.contains(path)
        });
    archives
        .iter()
        .map(|archive| {
            let standing = if superseded.contains_key(&archive.id) {
                RecordStanding::Obsolete(Obsolete::Superseded)
            } else if let Some(why) = retired.get(&archive.id) {
                RecordStanding::Obsolete(Obsolete::Retired(*why))
            } else if !effective.contains(&archive.source_folder_id) {
                match looked.get(&archive.id) {
                    Some(PathLook::There) => RecordStanding::Current,
                    _ => RecordStanding::Unavailable {
                        removed_folder: true,
                    },
                }
            } else if archive.last_verified_missing_at.is_some() {
                RecordStanding::Missing
            } else {
                RecordStanding::Current
            };
            (archive.id, standing)
        })
        .collect()
}

/// [`record_standings`] for the library at `database_path`, shared by every
/// page and kept between calls (owner, r11: moving between pages must not
/// look at the drives again).
///
/// What it looks at, and how often:
/// * nothing at all for records of folders in the settings (their missing
///   mark comes from the scans) or for records an applied rename replaced;
/// * for records of a removed folder: one listing per folder they are in
///   (never one look per record), each bounded and kept in ONE snapshot that
///   every page, count and preview reads; a call with nothing new to list
///   looks at nothing. EmuWiz's own moves (rename, organise, Undo: every
///   journal write) forget just the folders they touch
///   ([`forget_folders`]); changes made outside EmuWiz are found by a paced
///   background pass ([`refresh_external_changes`], every
///   [`BACKGROUND_EVERY`]), never by a page visit;
/// * never inside network storage or a collection mount (Ratarmount): told
///   from the mount table alone, such records are "unavailable" unread.
///
/// The answer is kept until the records, the folders in the settings, the
/// rename journals or the mounts change. A kept answer is for listing and
/// counting only: clean-up and any removal check the file again first
/// ([`crate::storage_state::StorageState::confirmed_gone`]). For a worker
/// thread, never the window's.
pub fn library_record_standings(
    db: &crate::Database,
    database_path: &Path,
    archives: &[PersistedArchive],
) -> crate::Result<Arc<HashMap<i64, RecordStanding>>> {
    let journals = database_path
        .parent()
        .map(|dir| dir.join(crate::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY));
    let configured: HashSet<i64> = db
        .list_source_folders()?
        .into_iter()
        .map(|source| source.id)
        .collect();
    let key = Key {
        database: database_path.to_path_buf(),
        records: fingerprint_records(archives),
        configured: {
            let mut ids: Vec<i64> = configured.iter().copied().collect();
            ids.sort_unstable();
            ids
        },
        journals: journals.as_deref().map(journals_stamp).unwrap_or_default(),
        generation: GENERATION.load(std::sync::atomic::Ordering::SeqCst),
        mounts: std::fs::read_to_string("/proc/self/mountinfo")
            .map(|table| fingerprint_text(&table))
            .unwrap_or_default(),
    };
    start_background_refresh();
    {
        let kept = KEPT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, standings)) = kept.iter().find(|(kept_key, _)| *kept_key == key) {
            return Ok(standings.clone());
        }
    }
    // The journals as recorded, with no drive looked at: the same reading
    // the Library list uses, so a slow drive never makes this rule list a
    // renamed game twice where the Library does not. Listing and counting
    // only, like everything here; writing paths read the checked answer.
    let renames = journals
        .as_deref()
        .map(|dir| {
            supersession::applied_renames_shown(dir)
                .for_display()
                .to_vec()
        })
        .unwrap_or_default();
    let resolver = crate::scan_links::LinkResolver::live(None);
    let gate = crate::bounded_paths::PathGate::new();
    let look = |archive: &PersistedArchive| {
        if resolver.is_remote(&archive.absolute_path) {
            return PathLook::NoAnswer;
        }
        let (Some(folder), Some(name)) = (
            archive.absolute_path.parent(),
            archive.absolute_path.file_name(),
        ) else {
            return PathLook::NoAnswer;
        };
        match folder_listing(&gate, folder, source_root(archive).as_deref()) {
            Listing::Names(names) if names.contains(name) => PathLook::There,
            Listing::Names(_) | Listing::Gone => PathLook::Gone,
            Listing::NoAnswer => PathLook::NoAnswer,
        }
    };
    let standings = Arc::new(record_standings(archives, &renames, &configured, look));
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // A few record sets are read side by side (pages, counts, the folder
    // list): each keeps its answer from the same snapshot.
    kept.retain(|(old, _)| old.generation == key.generation && old.mounts == key.mounts);
    if kept.len() >= KEPT_SETS {
        kept.remove(0);
    }
    kept.push((key, standings.clone()));
    Ok(standings)
}

use std::sync::{Arc, Mutex};

/// How often the background pass looks for changes made outside EmuWiz.
pub const BACKGROUND_EVERY: std::time::Duration = std::time::Duration::from_secs(600);

/// The background pass pauses this long after each [`PASS_STEP`] looks, so
/// it never crowds out the person's own use of a drive.
const PASS_PAUSE: std::time::Duration = std::time::Duration::from_millis(20);
const PASS_STEP: usize = 50;

/// How many record sets keep their answer side by side.
const KEPT_SETS: usize = 4;

/// Moves on whenever the snapshot changes (a folder forgotten or found
/// changed): a consumer that holds an answer can tell it is out of date.
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The snapshot's generation now ([`GENERATION`]).
pub fn snapshot_generation() -> u64 {
    GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}

/// Forgets the kept listings of `folders` (EmuWiz moved or renamed files in
/// them): the next call lists just those again. Cheap; no drive is looked at.
pub fn forget_folders<'a>(folders: impl IntoIterator<Item = &'a Path>) {
    let mut forgot = false;
    {
        let mut kept = FOLDERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(kept) = kept.as_mut() {
            for folder in folders {
                forgot |= kept.remove(folder).is_some();
            }
        }
    }
    if forgot {
        GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// What one background pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RefreshReport {
    /// Kept folders whose change time was looked at.
    pub looked: usize,
    /// Of those, folders that changed (listed again on the next call).
    pub changed: usize,
    /// Of those, folders whose drive did not answer: kept as recorded.
    pub silent: usize,
}

/// One pass over the kept folders for changes made outside EmuWiz: one
/// bounded change-time look per folder, paced, never a listing. A changed
/// folder is forgotten (and the generation moves); a folder whose drive does
/// not answer keeps its listing as recorded. Network and collection mounts
/// are never in the snapshot, so never looked at. For a worker thread.
pub fn refresh_external_changes() -> RefreshReport {
    let kept: Vec<(PathBuf, Option<std::time::SystemTime>)> = {
        let folders = FOLDERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        folders
            .iter()
            .flatten()
            .map(|(folder, listed)| (folder.clone(), listed.changed))
            .collect()
    };
    let gate = crate::bounded_paths::PathGate::new();
    let mut report = RefreshReport::default();
    let mut changed = Vec::new();
    for (step, (folder, was)) in kept.into_iter().enumerate() {
        if step > 0 && step % PASS_STEP == 0 {
            std::thread::sleep(PASS_PAUSE);
        }
        report.looked += 1;
        LOOKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let owned = folder.clone();
        let now = gate.ask(&folder, move || {
            std::fs::metadata(&owned)
                .ok()
                .and_then(|m| m.modified().ok())
        });
        match now {
            None => report.silent += 1,
            Some(now) if now == was => {}
            Some(_) => changed.push(folder),
        }
    }
    report.changed = changed.len();
    forget_folders(changed.iter().map(PathBuf::as_path));
    report
}

/// Starts the background pass once per program (never in unit tests, which
/// call [`refresh_external_changes`] themselves).
fn start_background_refresh() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if cfg!(test) {
        return;
    }
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("record-standing-refresh".into())
            .spawn(|| {
                loop {
                    std::thread::sleep(BACKGROUND_EVERY);
                    let report = refresh_external_changes();
                    log::debug!(
                        "record standings: background pass looked at {} folders, {} changed, {} did not answer",
                        report.looked,
                        report.changed,
                        report.silent
                    );
                }
            });
    });
}

/// What the kept answer was worked out from.
#[derive(Clone, PartialEq, Eq, Default)]
struct Key {
    database: PathBuf,
    records: u64,
    configured: Vec<i64>,
    journals: (u64, u64),
    generation: u64,
    mounts: u64,
}

type Standings = Arc<HashMap<i64, RecordStanding>>;
static KEPT: Mutex<Vec<(Key, Standings)>> = Mutex::new(Vec::new());

/// A folder's names as last listed, with its change time then.
struct Listed {
    changed: Option<std::time::SystemTime>,
    listing: Listing,
}

#[derive(Clone)]
enum Listing {
    Names(Arc<HashSet<std::ffi::OsString>>),
    /// The folder is not there although the drive it was on is.
    Gone,
    /// No answer in time, or its drive or collection is not there.
    NoAnswer,
}

static FOLDERS: Mutex<Option<HashMap<PathBuf, Listed>>> = Mutex::new(None);

/// Folder looks taken since the start (for measuring; tests and the CLI).
static LOOKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many bounded folder looks were taken so far.
pub fn folder_looks_taken() -> usize {
    LOOKS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The names in `folder`, listed once and kept. A folder that is not there
/// is "gone" only when `root` (the removed folder's own root) answers with
/// something in it; otherwise its drive or collection is away.
fn folder_listing(
    gate: &crate::bounded_paths::PathGate,
    folder: &Path,
    root: Option<&Path>,
) -> Listing {
    if let Some(listed) = FOLDERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|folders| folders.get(folder))
    {
        return listed.listing.clone();
    }
    LOOKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let owned = folder.to_path_buf();
    let answer = gate.ask(folder, move || {
        let changed = std::fs::metadata(&owned)
            .ok()
            .and_then(|m| m.modified().ok());
        match std::fs::read_dir(&owned) {
            Ok(entries) => Ok((
                changed,
                entries
                    .flatten()
                    .map(|entry| entry.file_name())
                    .collect::<HashSet<_>>(),
            )),
            Err(error) => Err(error.kind()),
        }
    });
    let (changed, listing) = match answer {
        Some(Ok((changed, names))) => (changed, Listing::Names(Arc::new(names))),
        Some(Err(std::io::ErrorKind::NotFound)) => {
            let root_answers = root.is_some_and(|root| {
                root != folder
                    && matches!(folder_listing(gate, root, None), Listing::Names(names) if !names.is_empty())
            });
            (
                None,
                if root_answers {
                    Listing::Gone
                } else {
                    Listing::NoAnswer
                },
            )
        }
        _ => (None, Listing::NoAnswer),
    };
    FOLDERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_or_insert_with(Default::default)
        .insert(
            folder.to_path_buf(),
            Listed {
                changed,
                listing: listing.clone(),
            },
        );
    listing
}

/// A cheap fingerprint of what the records say (no file is looked at).
fn fingerprint_records(archives: &[PersistedArchive]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    archives.len().hash(&mut hasher);
    for archive in archives {
        archive.id.hash(&mut hasher);
        archive.source_folder_id.hash(&mut hasher);
        archive.absolute_path.hash(&mut hasher);
        archive.archive_kind.hash(&mut hasher);
        archive.size_bytes.hash(&mut hasher);
        archive.last_verified_missing_at.hash(&mut hasher);
    }
    hasher.finish()
}

fn fingerprint_text(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// The rename journals' folder: its change time and how many entries.
fn journals_stamp(dir: &Path) -> (u64, u64) {
    let changed = std::fs::metadata(dir)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as u64);
    let entries = std::fs::read_dir(dir).map_or(0, |entries| entries.count() as u64);
    (changed, entries)
}

/// The library's records that are current games ([`RecordStanding::is_current_game`]),
/// for pages that list or count games: one call instead of
/// [`crate::Database::load_archives`]. For a worker thread.
pub fn load_current_archives(
    db: &crate::Database,
    database_path: &Path,
) -> crate::Result<Vec<PersistedArchive>> {
    let archives = db.load_archives()?;
    let standings = library_record_standings(db, database_path, &archives)?;
    Ok(archives
        .into_iter()
        .filter(|a| standings.get(&a.id).is_none_or(|s| s.is_current_game()))
        .collect())
}

/// The folder a record was found in: its path without its relative path.
fn source_root(archive: &PersistedArchive) -> Option<PathBuf> {
    let mut root = archive.absolute_path.clone();
    for _ in archive.relative_path.components() {
        if !root.pop() {
            return None;
        }
    }
    Some(root)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn names(listing: &Listing) -> Vec<String> {
        let Listing::Names(names) = listing else {
            panic!("not a listing");
        };
        let mut names: Vec<String> = names
            .iter()
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The snapshot is read, not looked at again: a file removed outside
    /// EmuWiz shows once the background pass found the change; EmuWiz's own
    /// moves forget just their folders at once (and move the generation).
    /// Sets `folder`'s change time to an hour ago (tests only).
    pub(crate) fn set_folder_time_in_the_past(folder: &Path) {
        let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::open(folder)
            .and_then(|dir| dir.set_modified(hour_ago))
            .expect("set the folder's time");
    }

    #[test]
    fn the_snapshot_changes_by_the_background_pass_or_by_emuwizs_own_moves() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("old");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("a.bin"), b"a").unwrap();
        std::fs::write(folder.join("b.bin"), b"b").unwrap();
        // A change time well in the past, so the removal below always moves
        // it (file times tick coarsely; a removal in the same tick as the
        // listing would otherwise leave the time as it was).
        set_folder_time_in_the_past(&folder);
        let gate = crate::bounded_paths::PathGate::new();
        let list = || folder_listing(&gate, &folder, Some(dir.path()));
        assert_eq!(names(&list()), ["a.bin", "b.bin"]);
        // Changed outside EmuWiz: the page still reads the snapshot...
        std::fs::remove_file(folder.join("a.bin")).unwrap();
        assert_eq!(names(&list()), ["a.bin", "b.bin"]);
        // ...until the background pass finds the change.
        let pass = refresh_external_changes();
        assert!(pass.changed >= 1, "{pass:?}");
        assert_eq!(names(&list()), ["b.bin"]);
        // EmuWiz's own move forgets the folder at once.
        std::fs::rename(folder.join("b.bin"), folder.join("c.bin")).unwrap();
        let before = snapshot_generation();
        forget_folders([folder.as_path()]);
        assert!(snapshot_generation() > before);
        assert_eq!(names(&list()), ["c.bin"]);
    }

    fn row(id: i64, folder: i64, root: &str, rel: &str, kind: &str) -> PersistedArchive {
        PersistedArchive {
            id,
            source_folder_id: folder,
            relative_path: rel.into(),
            absolute_path: Path::new(root).join(rel),
            archive_kind: kind.into(),
            display_name: rel.into(),
            normalized_name: rel.to_lowercase(),
            size_bytes: Some(10 + id as u64),
            modified_time_unix_seconds: Some(1),
            platform: Some("SNES".into()),
            platform_source: None,
            last_known_health: "Pending".into(),
            last_seen_at: "x".into(),
            last_verified_missing_at: None,
            identity_report: None,
        }
    }

    #[test]
    fn each_record_gets_one_standing_and_only_current_games_are_listed() {
        let mut missing = row(2, 1, "/games", "snes/Gone.sfc", "zip");
        missing.last_verified_missing_at = Some("2026-12-01T00:00:00Z".into());
        let rows = vec![
            row(1, 1, "/games", "snes/Here.sfc", "zip"),
            missing,
            // Folder 5 was removed from the settings.
            row(3, 5, "/old", "snes/Lost.sfc", "zip"),
            row(4, 5, "/old", "snes/Still.sfc", "zip"),
            // Folder 6 was removed and its drive is unplugged.
            row(5, 6, "/usb", "snes/Away.sfc", "zip"),
            // An installed game: its folder counts as removed.
            row(6, 7, "/installed", "Game/game.exe", "installed_game"),
        ];
        let configured = HashSet::from([1]);
        let standings = record_standings(&rows, &[], &configured, |archive| match archive.id {
            3 => PathLook::Gone,
            4 => PathLook::There,
            5 => PathLook::NoAnswer,
            other => panic!("record {other} must not be looked at"),
        });
        let of = |id| standings[&id];
        assert_eq!(of(1), RecordStanding::Current);
        assert_eq!(of(2), RecordStanding::Missing);
        assert_eq!(
            of(3),
            RecordStanding::Obsolete(Obsolete::Retired(Retirement::NotFoundAnywhere))
        );
        assert_eq!(of(4), RecordStanding::Current);
        // An unplugged drive is never "gone", and never a current game.
        assert_eq!(
            of(5),
            RecordStanding::Unavailable {
                removed_folder: true
            }
        );
        assert_eq!(of(6), RecordStanding::Current);
        let listed: Vec<i64> = rows
            .iter()
            .map(|r| r.id)
            .filter(|id| standings[id].is_current_game())
            .collect();
        assert_eq!(listed, vec![1, 2, 4, 6]);
    }

    #[test]
    fn a_record_a_rename_replaced_is_history() {
        let rows = vec![
            row(1, 5, "/old", "snes/Game.sfc", "zip"),
            row(2, 1, "/games", "snes/Game.sfc", "zip"),
        ];
        let mut rows = rows;
        rows[1].size_bytes = rows[0].size_bytes;
        let standings = record_standings(&rows, &[], &HashSet::from([1]), |_| PathLook::NoAnswer);
        assert_eq!(
            standings[&1],
            RecordStanding::Obsolete(Obsolete::Superseded)
        );
        assert_eq!(standings[&2], RecordStanding::Current);
    }
}

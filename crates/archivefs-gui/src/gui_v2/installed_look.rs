//! What RPCS3 has installed, looked at for a Library load without ever
//! holding the load up.
//!
//! The look lists RPCS3's game folders and reads up to a few thousand small
//! `PARAM.SFO` files. A game folder can live on storage that stops answering
//! (a NAS or USB disk named in RPCS3's own `vfs.yml`), and a read that hangs
//! there cannot be interrupted. So the look runs on its own worker thread
//! and the Library load waits for it a few seconds at most. A look that has
//! not answered by then counts as "could not be read": every entry the
//! Library already knows stays, marked "could not be checked". While a look
//! is still running (stuck), no second one is started, so repeated loads
//! never pile up stuck readers. Each game folder is read under a permit of
//! the shared storage watch (`crate::storage_gate`): a folder on storage it
//! knows is not answering is not read at all.

use archivefs_core::launch::installed_game::{InstalledFolderReport, InstallerKind};
use archivefs_core::{Database, MarkedZip};
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, mpsc};
use std::time::Duration;

/// How long a Library load waits for the look.
pub(super) const PATIENCE: Duration = Duration::from_secs(5);

/// Set while a look is running, cleared when its thread ends.
static LOOKING: AtomicBool = AtomicBool::new(false);

/// Runs `look` on a worker thread and waits for it at most `patience`.
/// `None` when it did not answer in time, when an earlier look (counted by
/// `running`) has not ended yet, or when no thread could be started.
pub(super) fn bounded_look<T: Send + 'static>(
    running: &'static AtomicBool,
    patience: Duration,
    look: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    if running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return None;
    }
    struct Ended(&'static AtomicBool);
    impl Drop for Ended {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    let started = std::thread::Builder::new()
        .name("installed-games-look".into())
        .spawn(move || {
            let _ended = Ended(running);
            let _ = sender.send(look());
        });
    if started.is_err() {
        running.store(false, Ordering::Release);
        return None;
    }
    receiver.recv_timeout(patience).ok()
}

/// Brings the Library's installed-game entries into line with what RPCS3
/// has installed now (its native profile, its Flatpak profile and any game
/// folder its own settings name). RPCS3's folders are only read, off this
/// thread and within [`PATIENCE`]; the one thing written is EmuWiz's own
/// library database, and only when something changed. A problem here never
/// stops the Library from loading: entries already known simply stay.
/// True when the look changed what the library lists as installed.
pub(super) fn sync_installed_games(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    let Ok(roots) = archivefs_core::patch_manager::Rpcs3ProfileDiscoveryRoots::from_environment()
    else {
        return false;
    };
    let reports = bounded_look(&LOOKING, PATIENCE, move || {
        // Each game folder is read under a permit of the one shared reader
        // budget; one on storage that is not answering is not read at all
        // (could not be listed, so its known entries stay).
        let admit = |folder: &Path| {
            crate::storage_gate::permit_waiting(folder, 0)
                .ok()
                .map(|permit| Box::new(permit) as Box<dyn std::any::Any>)
        };
        archivefs_core::launch::rpcs3_installed::scan_rpcs3_installed_gated(&roots, &admit)
            .profiles
            .iter()
            .filter_map(|profile| {
                let dev_hdd0 = profile.dev_hdd0.as_deref()?;
                Some(profile.inventory.library_report(dev_hdd0))
            })
            .collect()
    });
    record_look(path, reports)
}

/// Files CD32 games on hard-disk images that an earlier version listed as
/// Amiga under the CD32, before the library is read. Only EmuWiz's own records
/// are used, and nothing is written when there is none to file. A problem
/// never stops the Library from loading: they stay where they are.
pub(super) fn file_cd32_installs(path: &Path) {
    if !path.exists()
        || super::installed_retry::needs_repair(path)
        || super::library_repair::holds_automatic_changes_to(path)
    {
        return;
    }
    let started = std::time::Instant::now();
    let none = Database::open_read_only(path)
        .and_then(|database| database.cd32_installs_filed_as_amiga())
        .is_ok_and(|found| found.is_empty());
    if none {
        return;
    }
    match Database::open_existing(path).and_then(|mut database| database.file_cd32_installs()) {
        Ok(filed) => log::info!(
            "gui_v2 library: {filed} CD32 hard-disk game(s) listed under Amiga CD32 from their \
             records in {} ms",
            started.elapsed().as_millis()
        ),
        Err(error) => log::warn!("gui_v2 library: CD32 hard-disk games not filed: {error}"),
    }
}

/// How long a Library load waits for the disc images of zipped Xbox games.
const DISC_PATIENCE: Duration = Duration::from_secs(3);
static LOOKING_AT_DISCS: AtomicBool = AtomicBool::new(false);

/// Files Xbox 360 discs that lie in an Xbox folder under the Xbox 360, from the
/// index of their ZIP, before the library is read. The files are read on a
/// worker for [`DISC_PATIENCE`] at most: a drive that does not answer changes
/// nothing, and the next load looks again. What answered in time counts.
pub(super) fn file_xbox_360_discs(path: &Path) {
    use archivefs_core::zipped_disc::{XboxDisc, xbox_disc_in_zip};
    if !path.exists()
        || super::installed_retry::needs_repair(path)
        || super::library_repair::holds_automatic_changes_to(path)
    {
        return;
    }
    let games = Database::open_read_only(path)
        .and_then(|database| database.zips_filed_as_xbox_by_folder())
        .unwrap_or_default();
    if games.is_empty() {
        return;
    }
    let started = std::time::Instant::now();
    let found = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&found);
    let all = bounded_look(&LOOKING_AT_DISCS, DISC_PATIENCE, move || {
        for (id, zip) in games {
            if started.elapsed() >= DISC_PATIENCE {
                return false;
            }
            let Ok(_permit) = crate::storage_gate::permit_waiting(&zip, 0) else {
                continue;
            };
            if xbox_disc_in_zip(&zip) == Some(Some(XboxDisc::Xbox360)) {
                seen.lock()
                    .unwrap_or_else(|held| held.into_inner())
                    .push(id);
            }
        }
        true
    });
    if all != Some(true) {
        log::info!("gui_v2 library: not every zipped Xbox disc answered in time; looked at again");
    }
    let found = found
        .lock()
        .unwrap_or_else(|held| held.into_inner())
        .clone();
    if found.is_empty() {
        return;
    }
    match Database::open_existing(path)
        .and_then(|mut database| database.file_xbox_360_discs(&found))
    {
        Ok(filed) => log::info!(
            "gui_v2 library: {filed} disc(s) in an Xbox folder listed under Xbox 360 from their \
             disc image in {} ms",
            started.elapsed().as_millis()
        ),
        Err(error) => log::warn!("gui_v2 library: Xbox 360 discs not filed: {error}"),
    }
}

static LOOKING_AT_MARKS: AtomicBool = AtomicBool::new(false);
/// The ZIPs that were looked at since EmuWiz was started and keep their mark.
/// They are not read again, so the next load goes on where this one stopped.
static KEPT: LazyLock<Mutex<HashSet<MarkedZip>>> = LazyLock::new(Default::default);

/// Looks again at the ZIPs marked as not read to the end, and takes the mark
/// off those that read well, so no scan is needed for it. Within
/// [`DISC_PATIENCE`], largest first; what did not answer in time keeps its
/// mark and is looked at by the next load. True when a mark went.
pub(super) fn clear_marks_without_a_fault(path: &Path) -> bool {
    if !path.exists()
        || super::installed_retry::needs_repair(path)
        || super::library_repair::holds_automatic_changes_to(path)
    {
        return false;
    }
    let mut marked = Database::open_read_only(path)
        .and_then(|database| database.marked_zips())
        .unwrap_or_default();
    leave_out_kept(&mut marked, &KEPT);
    if marked.is_empty() {
        return false;
    }
    let (sender, receiver) = mpsc::channel();
    let started = std::time::Instant::now();
    bounded_look(&LOOKING_AT_MARKS, DISC_PATIENCE, move || {
        look_through(marked, &KEPT, DISC_PATIENCE, reads_well, |zip| {
            let _ = sender.send(zip);
        });
    });
    let well: Vec<_> = receiver.try_iter().collect();
    if well.is_empty() {
        return false;
    }
    match Database::open_existing(path).and_then(|mut database| database.clear_marks_of(&well)) {
        Ok(cleared) => {
            log::info!(
                "gui_v2 library: {cleared} ZIP(s) marked as not read to the end read well, {} ms",
                started.elapsed().as_millis()
            );
            cleared > 0
        }
        Err(error) => {
            log::warn!("gui_v2 library: ZIPs that read well not recorded: {error}");
            false
        }
    }
}

fn leave_out_kept(marked: &mut Vec<MarkedZip>, kept: &Mutex<HashSet<MarkedZip>>) {
    let kept = kept.lock().unwrap_or_else(|held| held.into_inner());
    marked.retain(|zip| !kept.contains(zip));
}

/// Hands over each ZIP `look` says yes to and remembers each it says no to;
/// one whose storage gave no answer (`None`) is neither.
fn look_through(
    marked: Vec<MarkedZip>,
    kept: &Mutex<HashSet<MarkedZip>>,
    patience: Duration,
    mut look: impl FnMut(&MarkedZip) -> Option<bool>,
    mut well: impl FnMut(MarkedZip),
) {
    let started = std::time::Instant::now();
    for zip in marked {
        if started.elapsed() >= patience {
            return;
        }
        match look(&zip) {
            Some(true) => well(zip),
            Some(false) => {
                kept.lock()
                    .unwrap_or_else(|held| held.into_inner())
                    .insert(zip);
            }
            None => {}
        }
    }
}

/// `None`: its storage did not answer. A link keeps its mark and costs no
/// look: reading it is refused anyway, and most lead to remote storage.
fn reads_well(zip: &MarkedZip) -> Option<bool> {
    if std::fs::symlink_metadata(&zip.path).is_ok_and(|file| file.is_symlink()) {
        return Some(false);
    }
    let _permit = crate::storage_gate::permit_waiting(&zip.path, 0).ok()?;
    Some(zip.reads_well_now())
}

/// Records what a look found. `None` (no answer in time) leaves every
/// known entry, marked "could not be checked".
/// True when something was written that changes what the library lists.
pub(super) fn record_look(path: &Path, reports: Option<Vec<InstalledFolderReport>>) -> bool {
    if reports.is_none() {
        log::warn!(
            "gui_v2 installed games: RPCS3's game folders did not answer within {}s; \
             known entries stay, as could not be checked",
            PATIENCE.as_secs()
        );
    }
    // A look that got no answer in time says nothing about what is installed:
    // it must neither replace nor discard a waiting good result.
    let answered = reports.is_some();
    let reports = reports.unwrap_or_default();
    // An answered look is the newest even when it finds nothing to write: it
    // makes a waiting older result stale, and keeps the others out of the way
    // while it writes.
    let newest = answered.then(|| super::installed_retry::RETRIER.begin_look());
    if super::installed_retry::needs_repair(path) {
        log::info!("gui_v2 installed games: not recorded, the library needs its repair first");
        return false;
    }
    if super::library_repair::holds_automatic_changes_to(path) {
        log::info!("gui_v2 installed games: not recorded, the repair can still be undone");
        return false;
    }
    // Nothing installed and nothing known: the database is not opened for
    // writing at all.
    let nothing_found = reports.iter().all(|report| report.records.is_empty());
    let nothing_known = Database::open_read_only(path)
        .and_then(|database| database.installed_game_roots())
        .is_ok_and(|known| known.is_empty());
    if nothing_found && nothing_known {
        return false;
    }
    let result = Database::open_existing(path).and_then(|mut database| {
        database.sync_installed_game_folders(InstallerKind::Rpcs3, &reports)
    });
    let changed = result.as_ref().is_ok_and(|outcome| {
        outcome.added
            + outcome.refreshed
            + outcome.no_longer_installed
            + outcome.could_not_be_checked
            > 0
    });
    match result {
        Ok(outcome) => log::debug!("gui_v2 installed games: {outcome:?}"),
        Err(error) if newest.is_some() => {
            log::warn!("gui_v2 installed games were not refreshed: {error}; will try again");
            // The database was busy or unavailable: try again by itself, in
            // the background, instead of waiting for the next load.
            super::installed_retry::RETRIER.start(path, reports, &super::installed_retry::PAUSES);
        }
        // No answer in time: nothing is retried for it.
        Err(error) => log::warn!("gui_v2 installed games were not refreshed: {error}"),
    }
    drop(newest);
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::launch::installed_game::{InstalledGameIdentity, InstalledGameRecord};
    use archivefs_core::{InstalledCheck, InstalledInventory};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    const ROOT: &str = "/stalled-nas/rpcs3/dev_hdd0/game";

    fn record(title_id: &str) -> InstalledGameRecord {
        InstalledGameRecord {
            identity: InstalledGameIdentity {
                installer: InstallerKind::Rpcs3,
                platform: "PS3".into(),
                stable_id: title_id.into(),
            },
            title: Some("A Game".into()),
            version: Some("01.00".into()),
            install_folder: PathBuf::from(ROOT).join(title_id),
            startable: Ok(()),
        }
    }

    /// A look that hangs until the test lets it go, like a read from a
    /// disk that stopped answering.
    fn hanging_look(
        release: &Arc<Mutex<()>>,
        calls: &'static AtomicUsize,
    ) -> impl FnOnce() -> Vec<InstalledFolderReport> + Send + 'static {
        let release = Arc::clone(release);
        move || {
            calls.fetch_add(1, Ordering::SeqCst);
            drop(release.lock().unwrap());
            Vec::new()
        }
    }

    #[test]
    fn a_stalled_look_never_holds_the_load_and_is_never_started_twice() {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        let release = Arc::new(Mutex::new(()));
        let held = release.lock().unwrap();
        let patience = Duration::from_millis(300);

        let started = Instant::now();
        assert!(bounded_look(&RUNNING, patience, hanging_look(&release, &CALLS)).is_none());
        let waited = started.elapsed();
        assert!(waited >= patience, "{waited:?}");
        assert!(waited < patience + Duration::from_secs(2), "{waited:?}");
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);

        // The first look is still stuck: a second load starts no reader of
        // its own and does not wait at all.
        let started = Instant::now();
        assert!(bounded_look(&RUNNING, patience, hanging_look(&release, &CALLS)).is_none());
        assert!(started.elapsed() < patience, "{:?}", started.elapsed());
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);

        // Once the storage answers and the stuck look ends, looks run again.
        drop(held);
        let until = Instant::now() + Duration::from_secs(10);
        while RUNNING.load(Ordering::Acquire) {
            assert!(Instant::now() < until, "the stuck look never ended");
            std::thread::sleep(Duration::from_millis(10));
        }
        let found = bounded_look(&RUNNING, patience, move || {
            vec![InstalledFolderReport {
                install_root: PathBuf::from(ROOT),
                listed: true,
                complete: true,
                records: vec![record("NPEB00747")],
                not_judged: Vec::new(),
            }]
        });
        assert_eq!(found.map(|reports| reports.len()), Some(1));
    }

    /// The load after the repair looks again, so nothing waits and nothing is
    /// said about installed games meanwhile.
    #[test]
    fn a_library_that_needs_repair_leaves_no_retry_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite3");
        drop(Database::open_or_create(&path).unwrap());
        crate::gui_v2::installed_retry::leave_cut_off_journal(&path);
        record_look(&path, Some(Vec::new()));
        assert!(!crate::gui_v2::installed_retry::RETRIER.waits_for(&path));
    }

    #[test]
    fn a_look_that_did_not_answer_keeps_known_games_as_could_not_be_checked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite3");
        {
            let mut database = Database::open_or_create(&path).unwrap();
            database
                .sync_installed_games(
                    Path::new(ROOT),
                    InstallerKind::Rpcs3,
                    InstalledInventory::Read(&[record("NPEB00747")]),
                )
                .unwrap();
        }
        record_look(&path, None);
        let database = Database::open_read_only(&path).unwrap();
        let rows = database.installed_game_rows().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].identity.stable_id, "NPEB00747");
        assert_eq!(rows[0].last_check, InstalledCheck::CouldNotBeChecked);
        // Still a Library entry.
        assert_eq!(database.load_library_archives().unwrap().len(), 1);
    }

    /// Opening the library files an Xbox 360 disc listed as Xbox before; one
    /// that cannot be read changes nothing.
    #[test]
    fn opening_the_library_files_an_xbox_360_disc_by_its_disc_image() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let folder = root.join("games/xbox");
        std::fs::create_dir_all(&folder).unwrap();
        let zip = folder.join("Made Up 360 Game.zip");
        std::fs::write(&zip, b"PK not readable").unwrap();
        let path = root.join("library.sqlite3");
        let mut database = Database::open_or_create(&path).unwrap();
        let config = archivefs_core::Config {
            configured_source_roots: None,
            source_folders: vec![root.join("games")],
            mount_root: root.join("mounts"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        };
        archivefs_core::scan_and_persist(&mut database, &config, "test").unwrap();
        drop(database);
        let system = || {
            let database = Database::open_read_only(&path).unwrap();
            let row = database.load_library_archives().unwrap().remove(0);
            (row.platform.unwrap(), row.platform_source.unwrap())
        };
        file_xbox_360_discs(&path);
        assert_eq!(system().0, "Xbox");
        crate::gui_v2::launch_readiness_summary::known_unplayable::tests::zip64_with_one_disc(
            &zip,
            7_835_492_352,
        );
        file_xbox_360_discs(&path);
        let expected = archivefs_core::DISC_LAYOUT_PLATFORM_SOURCE;
        assert_eq!(system(), ("Xbox360".into(), expected.into()));
    }

    /// As r14 left a game in a ZIP over 1 GiB: a start takes the mark off,
    /// with no scan. Storage that does not answer changes nothing.
    #[test]
    fn a_start_takes_the_mark_off_a_large_zip_that_reads_well() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let folder = root.join("games/xbox");
        std::fs::create_dir_all(&folder).unwrap();
        // 1.5 GiB with a hole before its directory: no disk is used for it.
        let zip = folder.join("Made Up Game.zip");
        let file = std::fs::File::create(&zip).unwrap();
        let mut writer = zip::ZipWriter::new(&file);
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer.start_file("Made Up Game.bin", stored).unwrap();
        std::io::Write::write_all(&mut writer, b"game").unwrap();
        writer.finish().unwrap();
        let bytes = std::fs::read(&zip).unwrap();
        let end = bytes.len() - 22;
        let from = u32::from_le_bytes(bytes[end + 16..end + 20].try_into().unwrap()) as usize;
        let (game, directory) = bytes.split_at(from);
        let mut directory = directory.to_vec();
        let at = 1_610_612_736_u32;
        directory[end - from + 16..end - from + 20].copy_from_slice(&at.to_le_bytes());
        std::fs::write(&zip, game).unwrap();
        let file = std::fs::File::options().write(true).open(&zip).unwrap();
        std::os::unix::fs::FileExt::write_all_at(&file, &directory, at.into()).unwrap();
        drop(file);
        let path = root.join("library.sqlite3");
        let mut database = Database::open_or_create(&path).unwrap();
        let config = archivefs_core::Config {
            configured_source_roots: None,
            source_folders: vec![root.join("games")],
            mount_root: root.join("mounts"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        };
        archivefs_core::scan_and_persist(&mut database, &config, "test").unwrap();
        drop(database);
        let health = || {
            let database = Database::open_read_only(&path).unwrap();
            database
                .load_archives()
                .unwrap()
                .remove(0)
                .last_known_health
        };
        let marked = archivefs_core::ArchiveHealth::RetryAvailable.to_string();
        assert_ne!(health(), marked, "the scan does not mark it");
        assert!(!clear_marks_without_a_fault(&path), "nothing to do");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute("UPDATE archives SET last_known_health = ?1", [&marked])
            .unwrap();
        let waiting = Database::open_read_only(&path)
            .unwrap()
            .marked_zips()
            .unwrap();
        assert_eq!(waiting.len(), 1);
        let silent = crate::storage_gate::on_unanswered_remote_storage(|| reads_well(&waiting[0]));
        assert_eq!(silent, None);
        // A link is settled before its storage is asked.
        let mut link = waiting[0].clone();
        link.path = root.join("link.zip");
        std::os::unix::fs::symlink(&zip, &link.path).unwrap();
        let linked = crate::storage_gate::on_unanswered_remote_storage(|| reads_well(&link));
        assert_eq!(linked, Some(false));
        assert!(clear_marks_without_a_fault(&path));
        assert_ne!(health(), marked);

        // A look that runs out of time at one that fails is not stuck there:
        // the next one goes on, and nothing is read twice.
        let other = std::fs::File::create(folder.join("Other.zip")).unwrap();
        std::os::unix::fs::FileExt::write_all_at(&other, game, 0).unwrap();
        std::os::unix::fs::FileExt::write_all_at(&other, &directory, at.into()).unwrap();
        drop(other);
        let mut database = Database::open_or_create(&path).unwrap();
        archivefs_core::scan_and_persist(&mut database, &config, "test").unwrap();
        drop(database);
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute("UPDATE archives SET last_known_health = ?1", [&marked])
            .unwrap();
        let kept = Mutex::new(HashSet::new());
        let mut read = Vec::new();
        let mut well = 0;
        for answers in [None, Some(false), Some(true)] {
            let mut waiting = Database::open_read_only(&path)
                .unwrap()
                .marked_zips()
                .unwrap();
            assert_eq!(waiting.len(), 2);
            leave_out_kept(&mut waiting, &kept);
            let patience = Duration::from_millis(40);
            let look = |zip: &MarkedZip| {
                read.push(zip.path.clone());
                std::thread::sleep(patience * 2);
                answers
            };
            look_through(waiting, &kept, patience, look, |_| well += 1);
        }
        assert_eq!(
            read.len(),
            3,
            "silent, then failing, then the other: {read:?}"
        );
        assert_eq!(read[0], read[1]);
        assert_ne!(read[1], read[2]);
        assert_eq!(well, 1);
    }
}

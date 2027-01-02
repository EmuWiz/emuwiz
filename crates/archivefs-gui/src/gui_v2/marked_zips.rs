//! One ZIP marked as not read to the end, looked at again when the person
//! opens that game, plays it or has it checked: every place that does hands the
//! game to the launch planner, and that is what is followed here. Loading the
//! library looks at none.

use super::{App, backend, library::Library};
use archivefs_core::{ClearedMark, Database};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How soon storage that gave no answer is asked again for the game shown.
const ASK_AGAIN: Duration = Duration::from_secs(10);

pub(super) enum Look {
    /// It does not read well, or is not one of these: nothing changes.
    Kept,
    NoAnswer,
    Cleared(ClearedMark),
}

#[derive(Default)]
pub(super) struct MarkedGame {
    /// The game looked at, in the library with this number: once is enough
    /// until the library is read again (after "Check games folder").
    looked: Option<(PathBuf, u64)>,
    looking: Option<mpsc::Receiver<Look>>,
    no_answer: Option<Instant>,
    /// Lost its mark; the window does not show it so yet.
    cleared: Option<ClearedMark>,
}

impl App {
    /// Each frame. One small read, off this thread.
    pub(super) fn recover_marked_game(&mut self) {
        self.take_look();
        self.renew_cleared();
        let Some((path, health)) = (self.native_workflows.as_ref())
            .and_then(|workflows| workflows.app.catalogued_row_health.as_ref())
        else {
            return;
        };
        if archivefs_core::launch::EvidenceFreshness::from_stored_health(health).is_incomplete()
            && let Ok(database) = archivefs_core::default_database_path()
        {
            let path = path.clone();
            self.look_at_marked(&path, database);
        }
    }

    pub(super) fn look_at_marked(&mut self, path: &Path, database: PathBuf) {
        let marked = &self.marked_game;
        let asked = (marked.looked.as_ref())
            .is_some_and(|(at, number)| at == path && *number == self.library_number);
        let wait = marked.no_answer.is_none_or(|at| at.elapsed() < ASK_AGAIN);
        if marked.looking.is_some()
            || marked.cleared.is_some()
            || asked && wait
            || self.load_job.is_some()
            || !self.library.settled()
            || self.catalogue_being_changed()
            || self.library_upgrade.running()
        {
            return;
        }
        let game = (self.library.games.iter()).find(|game| game.archive.absolute_path == path);
        let id = game
            .filter(|game| game.inspection_incomplete && game.archive.archive_kind == "zip")
            .map(|game| game.archive.id);
        self.marked_game.looked = Some((path.to_path_buf(), self.library_number));
        self.marked_game.no_answer = None;
        let Some(id) = id else {
            return;
        };
        let (sender, looking) = mpsc::channel();
        self.marked_game.looking = Some(looking);
        backend::spawn_worker(move || {
            let _ = sender.send(look(&database, id));
            backend::wake_window();
        });
    }

    fn take_look(&mut self) {
        let Some(looking) = &self.marked_game.looking else {
            return;
        };
        let found = match looking.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Look::Kept,
            Ok(found) => found,
        };
        self.marked_game.looking = None;
        match found {
            Look::Kept => {}
            Look::NoAnswer => self.marked_game.no_answer = Some(Instant::now()),
            Look::Cleared(cleared) => self.marked_game.cleared = Some(cleared),
        }
    }

    fn renew_cleared(&mut self) {
        if self.renewing.is_some()
            || self.load_job.is_some()
            || !self.library.settled()
            || self.catalogue_being_changed()
        {
            return;
        }
        let Some(cleared) = self.marked_game.cleared.take() else {
            return;
        };
        // A whole read since has shown it already.
        if !(self.library.game(cleared.game)).is_some_and(|game| game.inspection_incomplete) {
            return;
        }
        self.renewing = Some((self.library.clone(), self.library_number));
        let library = self.library.clone();
        if !self.send(0, backend::Command::RenewMark { library, cleared }) {
            self.games_renewed(None);
        }
    }
}

/// Takes the mark off this game when its unchanged ZIP reads well now.
fn look(path: &Path, game: i64) -> Look {
    if !path.exists()
        || super::installed_retry::needs_repair(path)
        || super::library_repair::holds_automatic_changes_to(path)
    {
        return Look::Kept;
    }
    let zip = Database::open_read_only(path).and_then(|database| database.marked_zip(game));
    let Ok(Some(zip)) = zip else {
        return Look::Kept;
    };
    let Ok(permit) = crate::storage_gate::permit_waiting(&zip.path, 0) else {
        return Look::NoAnswer;
    };
    let reads_well = zip.reads_well_now();
    drop(permit);
    if !reads_well {
        return Look::Kept;
    }
    match Database::open_existing(path).and_then(|mut database| database.clear_mark_of(&zip)) {
        Ok(Some(cleared)) => {
            log::info!("gui_v2 library: a ZIP marked as not read to the end reads well");
            Look::Cleared(cleared)
        }
        Ok(None) => Look::Kept,
        Err(error) => {
            log::warn!("gui_v2 library: a ZIP that reads well was not recorded: {error}");
            Look::NoAnswer
        }
    }
}

/// `held` with this game's mark as the library has it now.
pub(super) fn renewed_now(held: &Library, cleared: &ClearedMark) -> Option<Library> {
    renewed(
        held,
        cleared,
        &archivefs_core::default_database_path().ok()?,
    )
}

fn renewed(held: &Library, cleared: &ClearedMark, path: &Path) -> Option<Library> {
    let database = Database::open_read_only(path).ok()?;
    let rows = database
        .load_library_archives_by_ids(&[cleared.game])
        .ok()?;
    let mut library = held.clone();
    // The mark moved the library's change counter. Known to be the only
    // change, it must not have a later check read the library as a whole.
    let taken = (held.start_stamp.as_ref().zip(cleared.counter))
        .and_then(|(stamp, counter)| stamp.after(counter));
    if taken.is_some() {
        library.start_stamp = taken;
    }
    let index = *library.by_id.get(&cleared.game)?;
    library.games[index].take_mark_from(rows.first()?);
    library.verification = super::library::VerificationCounts::of(&library.games);
    Some(library)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::FileExt;
    use std::sync::Arc;

    /// A 1.5 GiB ZIP with a hole before its directory: no disk is used for
    /// it. `whole` false: cut off before its directory.
    fn large_zip(path: &Path, whole: bool) {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer.start_file("Made Up Game.bin", stored).unwrap();
        std::io::Write::write_all(&mut writer, b"game").unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let end = bytes.len() - 22;
        let from = u32::from_le_bytes(bytes[end + 16..end + 20].try_into().unwrap()) as usize;
        let (game, directory) = bytes.split_at(from);
        let mut directory = directory.to_vec();
        let at = 1_610_612_736_u32;
        directory[end - from + 16..end - from + 20].copy_from_slice(&at.to_le_bytes());
        let file = std::fs::File::create(path).unwrap();
        file.write_all_at(game, 0).unwrap();
        file.set_len(at.into()).unwrap();
        if whole {
            file.write_all_at(&directory, at.into()).unwrap();
        }
    }

    /// As r14 left a game in a ZIP over 1 GiB.
    #[test]
    fn opening_a_marked_large_zip_offers_it_without_a_scan_and_a_damaged_one_stays() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let folder = root.join("games/xbox");
        std::fs::create_dir_all(&folder).unwrap();
        let (well, cut) = (folder.join("Made Up Game.zip"), folder.join("Cut Off.zip"));
        large_zip(&well, true);
        large_zip(&cut, false);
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
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute(
                "UPDATE archives SET last_known_health = ?1",
                [archivefs_core::ArchiveHealth::RetryAvailable.to_string()],
            )
            .unwrap();
        let marked = |zip: &Path| {
            let rows = Database::open_read_only(&path).unwrap().load_archives();
            let row = (rows.unwrap().into_iter()).find(|row| row.absolute_path == zip);
            archivefs_core::launch::EvidenceFreshness::from_stored_health(
                &row.unwrap().last_known_health,
            )
            .is_incomplete()
        };
        let stamp = || {
            let database = Database::open_read_only(&path).unwrap();
            super::super::start_page::stamp(&path, &database)
        };

        // Loading the library looks at none of them.
        let mut library =
            backend::load_library_with_catalogues(&path, &Default::default()).unwrap();
        assert!(library.settled() && marked(&well) && marked(&cut));
        library.start_stamp = stamp();
        assert!(library.start_stamp.is_some());
        let id_of = |library: &Library, zip: &Path| {
            let mut games = library.games.iter();
            let game = games.find(|game| game.archive.absolute_path == zip);
            game.unwrap().archive.id
        };
        let (well_id, cut_id) = (id_of(&library, &well), id_of(&library, &cut));
        let silent = crate::storage_gate::on_unanswered_remote_storage(|| look(&path, well_id));
        assert!(matches!(silent, Look::NoAnswer) && marked(&well));

        let context = eframe::egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        app.load_job = None;
        app.library = Arc::new(library);
        let number = app.library_number;
        let answer = |app: &mut App| {
            let looking = app.marked_game.looking.take().expect("it is looked at");
            looking.recv_timeout(Duration::from_secs(20)).unwrap()
        };

        // The damaged one is opened: it is looked at once and keeps its mark.
        app.look_at_marked(&cut, path.clone());
        assert!(matches!(answer(&mut app), Look::Kept) && marked(&cut));
        app.look_at_marked(&cut, path.clone());
        assert!(app.marked_game.looking.is_none(), "not read over and over");

        // The healthy one is opened: its row alone changes, where it is.
        app.look_at_marked(&well, path.clone());
        let Look::Cleared(cleared) = answer(&mut app) else {
            panic!("it reads well");
        };
        assert!(!marked(&well) && marked(&cut));
        let shown = app.library.clone();
        let after = renewed(&shown, &cleared, &path).unwrap();
        assert_eq!(after.start_stamp, stamp(), "no whole read follows later");
        app.renewing = Some((shown.clone(), number));
        drop(shown);
        app.games_renewed(Some(Arc::new(after)));
        assert_eq!(app.library_number, number);
        assert!(!app.library_reload_wanted);
        let game = app.library.game(well_id).unwrap();
        assert!(!game.inspection_incomplete, "Play is no longer held back");
        assert!(
            game.dat_exact.is_none() && !game.identified,
            "nothing is verified by it"
        );
        assert!(app.library.game(cut_id).unwrap().inspection_incomplete);

        // Written by something else after the mark went: seen by the next check,
        // which then reads the library as a whole.
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute("UPDATE archives SET size_bytes = size_bytes + 1", [])
            .unwrap();
        assert_ne!(app.library.start_stamp, stamp());
        // And before it went: the counter is not carried on at all.
        let mut older = (*app.library).clone();
        older.start_stamp = (cleared.counter).and_then(|(before, after)| {
            (app.library.start_stamp.as_ref())?.after((after, before - 1))
        });
        assert!(older.start_stamp.is_some());
        let other = renewed(&older, &cleared, &path).unwrap();
        assert_ne!(other.start_stamp, stamp());
    }

    /// As every scan before left a game that is a link to another drive.
    #[test]
    fn opening_a_marked_game_that_is_a_link_offers_it_and_a_cut_off_one_stays() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (folder, real) = (root.join("games/gba"), root.join("elsewhere"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&real).unwrap();
        for (name, whole) in [("Well.zip", true), ("Cut.zip", false)] {
            large_zip(&real.join(name), whole);
            std::os::unix::fs::symlink(real.join(name), folder.join(name)).unwrap();
        }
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
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute(
                "UPDATE archives SET last_known_health = ?1",
                [archivefs_core::ArchiveHealth::RetryAvailable.to_string()],
            )
            .unwrap();
        let rows = database.load_archives().unwrap();
        let id = |name: &str| {
            let mut rows = rows.iter();
            let row = rows.find(|row| row.absolute_path == folder.join(name));
            row.expect("it is listed").id
        };
        let silent =
            crate::storage_gate::on_unanswered_remote_storage(|| look(&path, id("Well.zip")));
        assert!(matches!(silent, Look::NoAnswer));
        assert!(matches!(look(&path, id("Cut.zip")), Look::Kept));
        assert!(matches!(look(&path, id("Well.zip")), Look::Cleared(_)));
    }
}

use super::*;

const C64: &str = "Commodore 64";
const C128: &str = "Commodore 128";

struct Lib {
    _temp: tempfile::TempDir,
    root: PathBuf,
    db: Database,
    store: PathBuf,
}

impl Lib {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        std::fs::create_dir_all(&root).unwrap();
        let db_path = temp.path().join("lib.sqlite3");
        let mut db = Database::open_or_create(&db_path).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let store = store_path(&db_path);
        Lib {
            _temp: temp,
            root,
            db,
            store,
        }
    }

    /// A game at `relative`, with `system` from `source` (as a scan would).
    fn game(&mut self, relative: &str, system: Option<(&str, &str)>) -> i64 {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, relative.as_bytes()).unwrap();
        let folder = self.db.list_source_folders().unwrap()[0].id;
        let archive = crate::Archive::from_path_in_root(&path, &self.root).unwrap();
        let id = self
            .db
            .upsert_archive(folder, &self.root, &archive)
            .unwrap()
            .archive_id;
        if let Some((platform, source)) = system {
            self.db.assign_platform(id, Some(platform), source).unwrap();
        }
        id
    }

    /// The library's record of the file as it is now.
    fn rescan(&mut self, relative: &str) {
        let folder = self.db.list_source_folders().unwrap()[0].id;
        let archive =
            crate::Archive::from_path_in_root(self.root.join(relative), &self.root).unwrap();
        self.db
            .upsert_archive(folder, &self.root, &archive)
            .unwrap();
    }

    fn current(&self, id: i64) -> Option<(String, String)> {
        rusqlite::Connection::open(self.db.path())
            .unwrap()
            .query_row(
                "SELECT platform, source FROM platform_assignments WHERE archive_id=?1 AND is_current=1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()
    }

    fn reopen(&mut self) {
        let path = self.db.path().to_path_buf();
        self.db = Database::open_or_create(&path).unwrap();
    }
}

fn pair(platform: &str, source: &str) -> Option<(String, String)> {
    Some((platform.to_string(), source.to_string()))
}

#[test]
fn a_confirmed_folder_gives_its_games_the_system_and_reaches_games_found_later() {
    let mut lib = Lib::new();
    let a = lib.game("C64/Archon.tap", Some((C64, "folder_alias")));
    let b = lib.game("C64/Elite/Elite.tap", None);
    let text = lib.game("C64/Stray Amiga.adf", None);
    let folder = lib.root.join("C64");

    let done = confirm(&mut lib.db, &lib.store, &[(folder.clone(), C64.into())]).unwrap();
    assert_eq!(done.confirmed, 2);
    assert_eq!(done.left_out, vec![lib.root.join("C64/Stray Amiga.adf")]);
    assert_eq!(lib.current(a), pair(C64, CONFIRMED_FOLDER_SOURCE));
    assert_eq!(lib.current(b), pair(C64, CONFIRMED_FOLDER_SOURCE));
    assert_eq!(lib.current(text), None);

    // A later scan's folder guess never replaces it ...
    lib.db
        .assign_platform(a, Some(C64), "folder_alias")
        .unwrap();
    lib.db
        .assign_platform(a, Some("Other"), "heuristic-path-detector")
        .unwrap();
    assert_eq!(lib.current(a), pair(C64, CONFIRMED_FOLDER_SOURCE));
    // ... and a game found after a restart gets it from the stored rule.
    lib.reopen();
    let later = lib.game("C64/New/Later.tap", Some((C64, "folder_alias")));
    let again = apply(&mut lib.db, &lib.store).unwrap();
    assert_eq!((again.confirmed, again.already), (1, 2));
    assert_eq!(lib.current(later), pair(C64, CONFIRMED_FOLDER_SOURCE));
}

#[test]
fn stronger_evidence_and_the_persons_own_choice_win_and_are_reported() {
    let mut lib = Lib::new();
    let header = lib.game("C64/Odd.tap", Some(("ZX Spectrum", "header_identity")));
    let mine = lib.game("C64/Mine.tap", None);
    lib.db.set_manual_platform(mine, C128).unwrap();
    let folder = lib.root.join("C64");

    let done = confirm(&mut lib.db, &lib.store, &[(folder.clone(), C64.into())]).unwrap();
    assert_eq!(done.confirmed, 0);
    assert_eq!(done.own_choice, 1);
    assert_eq!(done.conflicts.len(), 1);
    assert_eq!(done.conflicts[0].path, lib.root.join("C64/Odd.tap"));
    assert_eq!(done.conflicts[0].platform, "ZX Spectrum");
    assert_eq!(lib.current(header), pair("ZX Spectrum", "header_identity"));
    assert_eq!(lib.current(mine), pair(C128, "manual"));

    // Undo keeps the person's choice for one game inside the folder.
    undo(&mut lib.db, &lib.store, &[folder]).unwrap();
    assert_eq!(lib.current(mine), pair(C128, "manual"));
}

/// A game corrected by hand inside a folder confirmed before (an Xbox 360
/// disc in the confirmed Xbox folder) keeps its correction: re-applying the
/// stored rule at the next scan and the scan's own folder guess never put the
/// folder's system back.
#[test]
fn a_correction_made_inside_a_confirmed_folder_holds_at_the_next_scan() {
    let mut lib = Lib::new();
    let disc = lib.game("Xbox/Fable II.zip", Some(("Xbox", "folder_alias")));
    let other = lib.game("Xbox/Halo.iso", Some(("Xbox", "folder_alias")));
    let folder = lib.root.join("Xbox");
    confirm(&mut lib.db, &lib.store, &[(folder, "Xbox".into())]).unwrap();
    assert_eq!(lib.current(disc), pair("Xbox", CONFIRMED_FOLDER_SOURCE));

    lib.db.set_manual_platform(disc, "Xbox360").unwrap();
    // The next scan: its folder guess, then the stored rule after a restart.
    lib.db
        .assign_platform(disc, Some("Xbox"), "folder_alias")
        .unwrap();
    lib.reopen();
    apply(&mut lib.db, &lib.store).unwrap();
    assert_eq!(lib.current(disc), pair("Xbox360", "manual"));
    assert_eq!(lib.current(other), pair("Xbox", CONFIRMED_FOLDER_SOURCE));
}

#[test]
fn undo_gives_each_game_its_earlier_system_and_survives_a_restart() {
    let mut lib = Lib::new();
    let guessed = lib.game("C64/Archon.tap", Some((C64, "folder_alias")));
    let unknown = lib.game("C64/Unknown.tap", None);
    let folder = lib.root.join("C64");
    confirm(&mut lib.db, &lib.store, &[(folder.clone(), C64.into())]).unwrap();
    // Confirmed after the guessed game: a manual choice later is its own.
    let changed = lib.game("C64/Later.tap", Some((C64, "folder_alias")));
    apply(&mut lib.db, &lib.store).unwrap();
    lib.db.set_manual_platform(changed, C128).unwrap();

    lib.reopen();
    assert_eq!(
        undo(&mut lib.db, &lib.store, std::slice::from_ref(&folder)).unwrap(),
        2
    );
    assert_eq!(lib.current(guessed), pair(C64, "folder_alias"));
    assert_eq!(lib.current(unknown), None);
    assert_eq!(lib.current(changed), pair(C128, "manual"));
    assert!(load(&lib.store).unwrap().rules.is_empty());

    // Nothing comes back after a restart and the next scan's hook.
    lib.reopen();
    apply(&mut lib.db, &lib.store).unwrap();
    assert_eq!(lib.current(guessed), pair(C64, "folder_alias"));
    // Clearing the manual choice never brings the confirmation back.
    lib.db.clear_manual_platform(changed).unwrap();
    assert_ne!(
        lib.current(changed).map(|c| c.1).as_deref(),
        Some(CONFIRMED_FOLDER_SOURCE)
    );
}

#[test]
fn the_store_is_written_with_the_previous_version_kept() {
    let mut lib = Lib::new();
    lib.game("C64/A.tap", None);
    lib.game("C128/B.d71", None);
    let c64 = lib.root.join("C64");
    let c128 = lib.root.join("C128");
    confirm(&mut lib.db, &lib.store, &[(c64.clone(), C64.into())]).unwrap();
    let first = std::fs::read_to_string(&lib.store).unwrap();
    confirm(&mut lib.db, &lib.store, &[(c128.clone(), C128.into())]).unwrap();
    let backup = lib
        .store
        .with_file_name(format!("{FILE_NAME}{BACKUP_SUFFIX}"));
    assert_eq!(std::fs::read_to_string(backup).unwrap(), first);
    let rules = load(&lib.store).unwrap().rules;
    assert_eq!(rules.len(), 2);
    assert!(rules.iter().all(|rule| rule.binding.is_some()));

    // A damaged store is reported, never taken as "nothing confirmed".
    std::fs::write(&lib.store, "{not json").unwrap();
    assert!(load(&lib.store).is_err());
    assert!(apply(&mut lib.db, &lib.store).is_err());
}

#[test]
fn other_storage_at_the_same_path_does_not_inherit_the_confirmation() {
    let mut lib = Lib::new();
    let a = lib.game("C64/A.tap", Some((C64, "folder_alias")));
    let folder = lib.root.join("C64");
    confirm(&mut lib.db, &lib.store, &[(folder.clone(), C64.into())]).unwrap();
    assert_eq!(lib.current(a), pair(C64, CONFIRMED_FOLDER_SOURCE));

    // Another folder now at the same path (as another drive would be).
    let moved = lib.root.join("C64-was");
    std::fs::rename(&folder, &moved).unwrap();
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("A.tap"), b"other drive").unwrap();
    let rule = load(&lib.store).unwrap().rules.remove(0);
    assert_eq!(state(&rule), RuleState::Replaced);

    let done = apply(&mut lib.db, &lib.store).unwrap();
    assert_eq!(done.inactive, vec![(folder.clone(), RuleState::Replaced)]);
    assert_eq!(lib.current(a), pair(C64, "folder_alias"));

    // Unreachable: not applied, nothing taken back.
    std::fs::remove_file(folder.join("A.tap")).unwrap();
    std::fs::remove_dir(&folder).unwrap();
    assert_eq!(state(&rule), RuleState::Away);

    // The original back where it was is the same storage again.
    std::fs::rename(&moved, &folder).unwrap();
    assert_eq!(state(&rule), RuleState::Active);

    // Other storage there instead: confirming it again binds the rule to it.
    std::fs::rename(&folder, &moved).unwrap();
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("A.tap"), b"other drive").unwrap();
    assert_eq!(state(&rule), RuleState::Replaced);
    confirm(&mut lib.db, &lib.store, &[(folder.clone(), C64.into())]).unwrap();
    let rebound = load(&lib.store).unwrap().rules.remove(0);
    assert_eq!(state(&rebound), RuleState::Active);
    assert_eq!(lib.current(a), pair(C64, CONFIRMED_FOLDER_SOURCE));
}

#[test]
fn the_nearest_confirmed_folder_wins() {
    let mut lib = Lib::new();
    let c64 = lib.game("Commodore/Game.tap", None);
    let c128 = lib.game("Commodore/C128/Disk.d71", None);
    let outer = lib.root.join("Commodore");
    let inner = lib.root.join("Commodore/C128");
    confirm(
        &mut lib.db,
        &lib.store,
        &[(outer.clone(), C64.into()), (inner.clone(), C128.into())],
    )
    .unwrap();
    assert_eq!(lib.current(c64), pair(C64, CONFIRMED_FOLDER_SOURCE));
    assert_eq!(lib.current(c128), pair(C128, CONFIRMED_FOLDER_SOURCE));

    // Undoing the inner folder hands its games to the outer rule.
    undo(&mut lib.db, &lib.store, &[inner]).unwrap();
    let now = lib.current(c128);
    if crate::platform::platform_by_id(C64)
        .unwrap()
        .accepts_extension("d71")
    {
        assert_eq!(now, pair(C64, CONFIRMED_FOLDER_SOURCE));
    } else {
        assert_eq!(
            now, None,
            "a format the outer system does not use is left out"
        );
    }
    assert_eq!(lib.current(c64), pair(C64, CONFIRMED_FOLDER_SOURCE));
}

#[test]
fn bulk_preview_lists_folder_systems_with_exclusions_and_conflicts() {
    let mut lib = Lib::new();
    for name in ["A", "B", "C"] {
        lib.game(&format!("C64/{name}.tap"), Some((C64, "folder_alias")));
    }
    lib.game("C64/Other Amiga.adf", Some((C64, "folder_alias")));
    lib.game("C64/Spec.tap", Some(("ZX Spectrum", "header_identity")));
    lib.game("C64/Stray.tap", Some(("ZX Spectrum", "folder_alias")));
    lib.game("Amiga/X.adf", Some(("Amiga", "folder_alias")));
    lib.game("C64/C128/D.d71", Some((C128, "folder_alias")));

    let preview = preview(&lib.db, &lib.store).unwrap();
    let c64 = preview
        .iter()
        .find(|c| c.folder == lib.root.join("C64") && c.platform == C64)
        .unwrap();
    // Stray.tap would change to this system if the folder were confirmed, so it
    // counts in games and, because its folder names another system, in mixed
    // (which keeps the folder from being offered in bulk).
    assert_eq!((c64.games, c64.left_out, c64.conflicts), (4, 1, 1));
    // Stray.tap's folder guess is another system; the nested C128 folder
    // is its own candidate and does not count.
    assert_eq!(c64.mixed, 1, "{preview:#?}");
    assert!(!c64.already_confirmed);
    assert!(
        preview
            .iter()
            .any(|c| c.folder == lib.root.join("C64/C128") && c.platform == C128)
    );
    assert!(preview.iter().any(|c| c.folder == lib.root.join("Amiga")));
    // Preview changes nothing.
    assert!(!lib.store.exists());
}

/// A game folder taken out of the settings whose files are gone left records
/// behind: its folders were offered, and then said to be unreachable.
#[test]
fn records_of_a_removed_game_folder_are_not_folders_to_confirm() {
    let mut lib = Lib::new();
    lib.game("C64/A.tap", Some((C64, "folder_alias")));
    lib.game("Amiga/X.adf", Some(("Amiga", "folder_alias")));
    let kept = lib.root.parent().unwrap().join("kept");
    std::fs::create_dir_all(&kept).unwrap();
    lib.db
        .register_source_folders(std::slice::from_ref(&kept))
        .unwrap();
    std::fs::remove_dir_all(lib.root.join("C64")).unwrap();

    let folders: Vec<PathBuf> = preview(&lib.db, &lib.store)
        .unwrap()
        .into_iter()
        .map(|candidate| candidate.folder)
        .collect();
    // The one whose file is still there stays listed.
    assert_eq!(folders, [lib.root.join("Amiga")]);
}

#[test]
fn a_bulk_confirmation_reports_progress_and_a_cancel_takes_everything_back() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut lib = Lib::new();
    // More than two write batches, so progress and a cancel are both visible.
    let games = WRITE_BATCH * 2 + 10;
    let ids: Vec<i64> = (0..games)
        .map(|n| lib.game(&format!("C64/G{n}.tap"), Some((C64, "folder_alias"))))
        .collect();
    let folder = lib.root.join("C64");
    let cancel = AtomicBool::new(false);

    // A full run reports after every written batch and ends at the total.
    let mut seen = Vec::new();
    let done = confirm_with_progress(
        &mut lib.db,
        &lib.store,
        &[(folder.clone(), C64.into())],
        &cancel,
        &mut |p| seen.push(p),
    )
    .unwrap();
    assert_eq!((done.confirmed, done.cancelled), (games, false));
    assert_eq!(seen.len(), 3);
    let last = seen.last().unwrap();
    assert_eq!((last.done, last.total), (games, games));
    undo(&mut lib.db, &lib.store, std::slice::from_ref(&folder)).unwrap();

    // Cancelled part-way (after the first batch was written): nothing stays
    // confirmed, no rule is kept.
    let mut count = 0;
    let stopped = confirm_with_progress(
        &mut lib.db,
        &lib.store,
        &[(folder.clone(), C64.into())],
        &cancel,
        &mut |_| {
            count += 1;
            if count == 1 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
    )
    .unwrap();
    assert!(stopped.cancelled);
    assert_eq!(stopped.confirmed, 0);
    for id in ids {
        assert_eq!(lib.current(id), pair(C64, "folder_alias"));
    }
    assert!(load(&lib.store).unwrap().rules.is_empty());
}

#[test]
fn review_names_the_games_in_the_way_with_plain_evidence_and_is_bounded() {
    let mut lib = Lib::new();
    lib.game("C64/A.tap", Some((C64, "folder_alias")));
    lib.game("C64/Other Amiga.adf", Some((C64, "folder_alias")));
    lib.game("C64/Spec.tap", Some(("ZX Spectrum", "header_identity")));
    lib.game("C64/Mine.tap", Some(("ZX Spectrum", "manual")));
    lib.game("C64/Stray.tap", Some(("ZX Spectrum", "folder_alias")));
    for n in 0..(SAMPLE_LIMIT + 5) {
        lib.game(
            &format!("C64/Dat{n}.tap"),
            Some(("ZX Spectrum", "verified_dat")),
        );
    }

    let samples = review_samples(&lib.db, &lib.root.join("C64"), C64).unwrap();
    assert_eq!(samples.left_out.len(), 1);
    assert_eq!(samples.left_out[0].evidence, Evidence::FileFormat);
    assert_eq!(samples.mixed.len(), 1);
    assert_eq!(samples.mixed[0].evidence, Evidence::FolderName);
    // Bounded: 2 named by evidence plus the catalogue ones, capped.
    assert_eq!(samples.conflicts.len(), SAMPLE_LIMIT);
    let has = |e| samples.conflicts.iter().any(|g| g.evidence == e);
    assert!(has(Evidence::OwnChoice));
    assert!(has(Evidence::VerifiedCatalogue));
    assert!(
        samples
            .conflicts
            .iter()
            .all(|g| g.other_platform.as_deref() == Some("ZX Spectrum"))
    );
    // Read-only.
    assert!(!lib.store.exists());
    assert_eq!(Evidence::of("gba_cartridge_header"), Evidence::FileHeader);
    assert_eq!(
        Evidence::of("verified_dat+romm"),
        Evidence::VerifiedCatalogue
    );
    assert_eq!(Evidence::of("romm"), Evidence::OtherSource);
}

#[test]
fn an_unreachable_folder_is_told_apart_by_its_reason() {
    use crate::source_availability::Bounded;
    let mounts = "/dev/sda1 / ext4 rw 0 0\n/dev/sdb1 /mnt/other ext4 rw 0 0\n";
    let why = |folder: &str, answer, sandboxed| {
        unreachable_reason(Path::new(folder), &answer, mounts, sandboxed)
    };
    assert_eq!(
        why("/mnt/usbdrive/games", Bounded::Absent, false),
        Some(UnreachableReason::DriveNotConnected(PathBuf::from(
            "/mnt/usbdrive"
        )))
    );
    // The mount is there, the folder is not.
    assert_eq!(
        why("/mnt/other/games", Bounded::Absent, false),
        Some(UnreachableReason::FolderMissing)
    );
    assert_eq!(
        why("/no-such-top-folder/a/b", Bounded::Absent, true),
        Some(UnreachableReason::NotVisibleToSandbox)
    );
    assert_eq!(
        why("/no-such-top-folder/a/b", Bounded::Absent, false),
        Some(UnreachableReason::FolderMissing)
    );
    assert_eq!(
        why(
            "/x",
            Bounded::Unreadable("Permission denied (os error 13)".into()),
            false
        ),
        Some(UnreachableReason::PermissionDenied)
    );
    assert_eq!(
        why("/x", Bounded::Stalled, false),
        Some(UnreachableReason::StorageNotAnswering)
    );
    assert!(matches!(
        why("/x", Bounded::Unreadable("odd".into()), false),
        Some(UnreachableReason::Other(_))
    ));
    assert!(!UnreachableReason::FolderMissing.plain().is_empty());
}

#[test]
fn the_launch_page_offers_the_nearest_folder_named_for_the_system() {
    let game = Path::new("/games/Commodore/C64/Disks/Archon (1984).d64");
    assert_eq!(
        suggested_folder(game, C64),
        Some(PathBuf::from("/games/Commodore/C64"))
    );
    assert_eq!(suggested_folder(game, C128), None);
}

#[test]
fn a_folder_further_in_named_for_another_system_is_left_as_the_preview_shows() {
    let mut lib = Lib::new();
    let outer = lib.game("C64/A.tap", Some((C64, "folder_alias")));
    let inner = lib.game("C64/C128/D.d71", Some((C128, "folder_alias")));
    let folder = lib.root.join("C64");
    // The preview leaves the C128 game to its own folder.
    let shown = preview(&lib.db, &lib.store).unwrap();
    let c64 = shown.iter().find(|c| c.folder == folder).unwrap();
    assert_eq!((c64.games, c64.mixed, c64.conflicts), (1, 0, 0));
    // Confirming the outer folder does what the preview showed, no more.
    let done = confirm(&mut lib.db, &lib.store, &[(folder.clone(), C64.into())]).unwrap();
    assert_eq!(done.confirmed, 1);
    assert_eq!(done.own_folder, vec![lib.root.join("C64/C128/D.d71")]);
    assert_eq!(lib.current(outer), pair(C64, CONFIRMED_FOLDER_SOURCE));
    assert_eq!(lib.current(inner), pair(C128, "folder_alias"));
    // And again at the next scan.
    apply(&mut lib.db, &lib.store).unwrap();
    assert_eq!(lib.current(inner), pair(C128, "folder_alias"));
}

#[test]
fn undo_also_takes_back_games_marked_missing() {
    let mut lib = Lib::new();
    let a = lib.game("C64/A.tap", Some((C64, "folder_alias")));
    let folder = lib.root.join("C64");
    confirm(&mut lib.db, &lib.store, &[(folder.clone(), C64.into())]).unwrap();
    assert_eq!(lib.current(a), pair(C64, CONFIRMED_FOLDER_SOURCE));
    let db_path = lib.db.path().to_path_buf();
    let missing = |when: Option<&str>| {
        rusqlite::Connection::open(&db_path)
            .unwrap()
            .execute(
                "UPDATE archives SET last_verified_missing_at = ?2 WHERE id = ?1",
                rusqlite::params![a, when],
            )
            .unwrap();
    };
    missing(Some("2026-12-03"));
    assert_eq!(
        undo(&mut lib.db, &lib.store, std::slice::from_ref(&folder)).unwrap(),
        1
    );
    // Back again: no confirmation is left from the undone rule.
    missing(None);
    assert_eq!(lib.current(a), pair(C64, "folder_alias"));
}

#[test]
fn a_nearer_confirmed_folder_replaces_an_outer_one_and_undo_gives_it_back() {
    let mut lib = Lib::new();
    let tape = lib.game("Commodore/Game.tap", Some((C64, "folder_alias")));
    let disk = lib.game("Commodore/C128/Disk.d71", Some((C64, "folder_alias")));
    let outer = lib.root.join("Commodore");
    let inner = lib.root.join("Commodore/C128");
    confirm(&mut lib.db, &lib.store, &[(outer.clone(), C64.into())]).unwrap();
    assert_eq!(lib.current(disk), pair(C64, CONFIRMED_FOLDER_SOURCE));
    // The nearer folder, confirmed later, wins for its games.
    confirm(&mut lib.db, &lib.store, &[(inner.clone(), C128.into())]).unwrap();
    assert_eq!(lib.current(disk), pair(C128, CONFIRMED_FOLDER_SOURCE));
    assert_eq!(lib.current(tape), pair(C64, CONFIRMED_FOLDER_SOURCE));
    // Undoing it gives the outer folder's confirmation back.
    undo(&mut lib.db, &lib.store, std::slice::from_ref(&inner)).unwrap();
    assert_eq!(lib.current(disk), pair(C64, CONFIRMED_FOLDER_SOURCE));
}

#[test]
fn a_confirmation_counts_at_launch_only_while_its_folder_is_on_the_same_storage() {
    let mut lib = Lib::new();
    lib.game("C64/A.tap", Some((C64, "folder_alias")));
    let folder = lib.root.join("C64");
    let game = folder.join("A.tap");
    assert!(
        !still_applies(&lib.store, &game, C64),
        "nothing confirmed yet"
    );
    confirm(&mut lib.db, &lib.store, &[(folder.clone(), C64.into())]).unwrap();
    assert!(still_applies(&lib.store, &game, C64));
    assert!(!still_applies(&lib.store, &game, C128), "another system");
    assert!(
        !still_applies(&lib.store, &lib.root.join("A.tap"), C64),
        "outside"
    );
    // The folder replaced since (another drive at the path looks the same):
    // the row still says confirmed until the next scan; launch must not.
    let away = lib.root.join("C64-away");
    std::fs::rename(&folder, &away).unwrap();
    std::fs::create_dir(&folder).unwrap();
    std::fs::copy(away.join("A.tap"), &game).unwrap();
    assert!(!still_applies(&lib.store, &game, C64));
    // The original back: it counts again.
    std::fs::remove_file(&game).unwrap();
    std::fs::remove_dir(&folder).unwrap();
    std::fs::rename(&away, &folder).unwrap();
    assert!(still_applies(&lib.store, &game, C64));
    // An unreadable rules file says no.
    std::fs::write(&lib.store, "not json").unwrap();
    assert!(!still_applies(&lib.store, &game, C64));
}

/// How many write transactions have committed to the database file: SQLite
/// raises the file change counter (header bytes 24..28) once per commit in
/// the rollback-journal mode EmuWiz uses.
fn commits(db_path: &Path) -> u32 {
    let header = std::fs::read(db_path).unwrap();
    u32::from_be_bytes(header[24..28].try_into().unwrap())
}

#[test]
fn a_big_folder_is_confirmed_and_undone_in_batches_not_one_commit_per_game() {
    let mut lib = Lib::new();
    let games = WRITE_BATCH * 2 + 50;
    let ids: Vec<i64> = (0..games)
        .map(|n| lib.game(&format!("C64/Game{n:04}.tap"), Some((C64, "folder_alias"))))
        .collect();
    let folder = lib.root.join("C64");
    let path = lib.db.path().to_path_buf();

    let before = commits(&path);
    let done = confirm(&mut lib.db, &lib.store, &[(folder.clone(), C64.into())]).unwrap();
    let confirm_commits = commits(&path) - before;
    assert_eq!(done.confirmed, games);
    assert!(
        confirm_commits <= 4,
        "{games} games took {confirm_commits} commits; one per game keeps every other screen locked out"
    );
    assert!(
        ids.iter()
            .all(|id| lib.current(*id) == pair(C64, CONFIRMED_FOLDER_SOURCE))
    );

    let before = commits(&path);
    let changed = undo(&mut lib.db, &lib.store, &[folder]).unwrap();
    let undo_commits = commits(&path) - before;
    assert_eq!(changed, games);
    assert!(
        undo_commits <= 4,
        "{games} games took {undo_commits} commits to take back"
    );
    assert!(
        ids.iter()
            .all(|id| lib.current(*id) == pair(C64, "folder_alias"))
    );
}

#[test]
fn a_failing_batch_is_rolled_back_whole() {
    let mut lib = Lib::new();
    let id = lib.game("C64/One.tap", Some((C64, "folder_alias")));
    let result: crate::Result<()> = lib.db.write_batch(|db| {
        db.confirm_folder_platform(id, C64, false)?;
        Err(crate::ArchiveFsError::Database("stop".into()))
    });
    assert!(result.is_err());
    assert_eq!(
        lib.current(id),
        pair(C64, "folder_alias"),
        "nothing half-done"
    );
    // And the database is usable afterwards.
    assert_eq!(
        lib.db.confirm_folder_platform(id, C64, false).unwrap(),
        ConfirmOutcome::Confirmed
    );
}

#[test]
fn the_preview_and_the_confirmation_use_one_rule_for_games_that_already_have_a_system() {
    use crate::database::{ARCHIVE_MEMBER_PLATFORM_SOURCE, CONFIRMED_FOLDER_SOURCE};
    let mut lib = Lib::new();
    // The folder is offered because its name suggests the system.
    lib.game("C64/Plain.tap", Some((C64, "folder_alias")));
    // Read from the file's own content, inside an archive: stays.
    let inside = lib.game(
        "C64/Inside.tap",
        Some(("ZX Spectrum", ARCHIVE_MEMBER_PLATFORM_SOURCE)),
    );
    // Only a guess from the path: changes to the confirmed system.
    let guess = lib.game(
        "C64/Guess.tap",
        Some(("ZX Spectrum", "heuristic-path-detector")),
    );
    // Another folder's confirmation: replaced by the nearer folder.
    let other = lib.game("C64/Other.tap", Some((C128, CONFIRMED_FOLDER_SOURCE)));
    let folder = lib.root.join("C64");

    let shown = preview(&lib.db, &lib.store).unwrap();
    let c64 = shown
        .iter()
        .find(|c| c.folder == folder && c.platform == C64)
        .unwrap();
    assert_eq!((c64.conflicts, c64.replaced), (1, 2), "{shown:#?}");

    let done = confirm(&mut lib.db, &lib.store, &[(folder, C64.into())]).unwrap();
    // The confirmation did exactly what the preview said.
    assert_eq!(done.conflicts.len(), 1);
    assert_eq!(done.conflicts[0].path, lib.root.join("C64/Inside.tap"));
    assert_eq!(done.confirmed, 3);
    assert_eq!(
        lib.current(inside),
        pair("ZX Spectrum", ARCHIVE_MEMBER_PLATFORM_SOURCE)
    );
    assert_eq!(lib.current(guess), pair(C64, CONFIRMED_FOLDER_SOURCE));
    assert_eq!(lib.current(other), pair(C64, CONFIRMED_FOLDER_SOURCE));
}

#[test]
fn confirming_a_parent_never_overwrites_a_subfolder_confirmed_separately_either_way_round() {
    use crate::database::CONFIRMED_FOLDER_SOURCE;
    let outer_name = "Commodore";
    for subfolder_first in [true, false] {
        let mut lib = Lib::new();
        let parent_game = lib.game(&format!("{outer_name}/Game.tap"), None);
        let sub_game = lib.game(&format!("{outer_name}/C128/Disk.prg"), None);
        let outer = lib.root.join(outer_name);
        let inner = outer.join("C128");
        let steps = [(inner.clone(), C128), (outer.clone(), C64)];
        let order: Vec<_> = if subfolder_first {
            steps.to_vec()
        } else {
            steps.iter().rev().cloned().collect()
        };
        for (folder, system) in &order {
            confirm(
                &mut lib.db,
                &lib.store,
                &[(folder.clone(), (*system).into())],
            )
            .unwrap();
        }
        // The nearest confirmed folder wins, whichever was confirmed last.
        assert_eq!(
            lib.current(sub_game),
            pair(C128, CONFIRMED_FOLDER_SOURCE),
            "subfolder_first={subfolder_first}"
        );
        assert_eq!(lib.current(parent_game), pair(C64, CONFIRMED_FOLDER_SOURCE));
        // Undoing the parent leaves the subfolder's own choice alone.
        undo(&mut lib.db, &lib.store, std::slice::from_ref(&outer)).unwrap();
        assert_eq!(lib.current(sub_game), pair(C128, CONFIRMED_FOLDER_SOURCE));
        assert_eq!(lib.current(parent_game), None);
        // Undoing the subfolder then takes its game back.
        undo(&mut lib.db, &lib.store, &[inner]).unwrap();
        assert_eq!(lib.current(sub_game), None);
    }
}

#[test]
fn the_preview_totals_equal_what_the_confirmation_does_nested_folders_included() {
    use crate::database::CONFIRMED_FOLDER_SOURCE;
    let mut lib = Lib::new();
    // A folder with games of every kind: its own system from the folder name,
    // no system, the same system from a path guess, another system from a
    // path guess, another folder's confirmation, a file of another format.
    lib.game("C64/Named.tap", Some((C64, "folder_alias")));
    lib.game("C64/None.tap", None);
    lib.game("C64/SameGuess.tap", Some((C64, "heuristic-path-detector")));
    lib.game(
        "C64/OtherGuess.tap",
        Some(("ZX Spectrum", "heuristic-path-detector")),
    );
    lib.game("C64/Elsewhere.tap", Some((C128, CONFIRMED_FOLDER_SOURCE)));
    lib.game("C64/Wrong.adf", None);
    // A subfolder already confirmed as another system: its games are not
    // this folder's, so the preview must not count them.
    lib.game("C64/C128/Inner.d71", Some((C128, CONFIRMED_FOLDER_SOURCE)));
    lib.game(
        "C64/C128/InnerGuess.d71",
        Some((C128, "heuristic-path-detector")),
    );
    let outer = lib.root.join("C64");
    let inner = outer.join("C128");
    confirm(&mut lib.db, &lib.store, &[(inner, C128.into())]).unwrap();

    let shown = preview(&lib.db, &lib.store).unwrap();
    let c64 = shown
        .iter()
        .find(|c| c.folder == outer && c.platform == C64)
        .unwrap_or_else(|| panic!("{shown:#?}"))
        .clone();

    let done = confirm(&mut lib.db, &lib.store, &[(outer, C64.into())]).unwrap();
    assert_eq!(c64.games, done.confirmed, "{c64:#?}\n{done:#?}");
    assert!(c64.replaced <= c64.games);
    assert_eq!(c64.left_out, done.left_out.len());
    assert_eq!(c64.conflicts, done.conflicts.len() + done.own_choice);
}

/// A confirmed folder inside an archive that is mounted again, with what is
/// kept to know it by. `archive` is the file behind the mount.
fn mounted_again(files: usize) -> (Lib, i64, PathBuf) {
    let mut lib = Lib::new();
    let ids: Vec<i64> = (0..files)
        .map(|n| lib.game(&format!("mount/C64/G{n}.tap"), Some((C64, "folder_alias"))))
        .collect();
    let folder = lib.root.join("mount/C64");
    let archive = lib.root.with_file_name("collection.zip");
    std::fs::write(&archive, b"the archive").unwrap();
    confirm(&mut lib.db, &lib.store, &[(folder.clone(), C64.into())]).unwrap();
    let mut rules = load(&lib.store).unwrap();
    let rule = &mut rules.rules[0];
    rule.contents = lib.db.files_known_in_folder(&folder, 24).unwrap();
    assert_eq!(rule.contents.len(), files);
    rule.archives = vec![MountedArchive::look(&archive).unwrap()];
    // The next mount: other numbers, and no identity of its own.
    let then = rule.binding.as_mut().unwrap();
    then.device += 1;
    then.inode += 1;
    then.filesystem_id = vec![0; then.filesystem_id.len()];
    save(&lib.store, &rules).unwrap();
    assert_eq!(state(&rules.rules[0]), RuleState::Renumbered);
    assert!(!still_applies(&lib.store, &folder.join("G0.tap"), C64));
    (lib, ids[0], archive)
}

fn renewed(lib: &Lib, archive: &Path) -> usize {
    renew_where(&lib.store, |_| Some(vec![archive.to_path_buf()]))
        .unwrap()
        .len()
}

#[test]
fn an_archive_mounted_again_with_the_same_files_needs_no_new_confirmation() {
    let (mut lib, id, archive) = mounted_again(5);
    assert_eq!(renewed(&lib, &archive), 1);
    let game = lib.root.join("mount/C64/G0.tap");
    assert!(still_applies(&lib.store, &game, C64));
    assert!(apply(&mut lib.db, &lib.store).unwrap().inactive.is_empty());
    assert_eq!(lib.current(id), pair(C64, CONFIRMED_FOLDER_SOURCE));
    // Nothing is left to do the next time.
    assert_eq!(renewed(&lib, &archive), 0);
}

#[test]
fn another_archive_mounted_at_the_same_place_is_refused_though_its_files_agree() {
    let (lib, _, archive) = mounted_again(5);
    // The program does not say which archive it is, or it is no such mount.
    let none = |from: Option<Vec<PathBuf>>| renew_where(&lib.store, |_| from.clone()).unwrap();
    assert!(none(Some(Vec::new())).is_empty());
    assert!(none(None).is_empty());
    // Another archive under the same name, then one that cannot be read.
    std::fs::write(&archive, b"quite another archive").unwrap();
    assert_eq!(renewed(&lib, &archive), 0);
    std::fs::remove_file(&archive).unwrap();
    assert_eq!(renewed(&lib, &archive), 0);
}

#[test]
fn a_file_that_differs_or_too_few_files_prove_nothing() {
    let (lib, _, archive) = mounted_again(5);
    std::fs::write(lib.root.join("mount/C64/G3.tap"), b"another game").unwrap();
    assert_eq!(renewed(&lib, &archive), 0);
    let (lib, _, archive) = mounted_again(5);
    std::fs::remove_file(lib.root.join("mount/C64/G0.tap")).unwrap();
    assert_eq!(renewed(&lib, &archive), 0);
    let (mut lib, id, archive) = mounted_again(2);
    assert_eq!(renewed(&lib, &archive), 0);
    // Not proven: what was confirmed is not used, as before.
    apply(&mut lib.db, &lib.store).unwrap();
    assert_eq!(lib.current(id), pair(C64, "folder_alias"));
}

/// The library's sizes and dates follow every scan, so after a scan of another
/// archive they agree with it: an old confirmation must be asked for again.
#[test]
fn a_confirmation_that_kept_no_archive_is_never_renewed_by_itself() {
    let (mut lib, _, archive) = mounted_again(5);
    let mut rules = load(&lib.store).unwrap();
    rules.rules[0].archives.clear();
    save(&lib.store, &rules).unwrap();
    assert_eq!(renewed(&lib, &archive), 0);
    rules.rules[0].contents.clear();
    save(&lib.store, &rules).unwrap();
    std::fs::write(lib.root.join("mount/C64/G0.tap"), b"another archive's game").unwrap();
    lib.rescan("mount/C64/G0.tap");
    assert_eq!(renewed(&lib, &archive), 0);
    assert_eq!(state(&rules.rules[0]), RuleState::Renumbered);
}

/// Two folders of one system, one of them a link to another drive: each is
/// its own question, the link can be answered, and the answer stays until the
/// link leads somewhere else.
#[cfg(unix)]
#[test]
fn a_folder_that_is_a_link_is_confirmed_once_and_only_for_where_it_leads() {
    let mut lib = Lib::new();
    let away = lib.root.parent().unwrap().join("fast");
    std::fs::create_dir_all(away.join("one")).unwrap();
    std::fs::create_dir_all(away.join("two")).unwrap();
    let link = lib.root.join("c64");
    std::os::unix::fs::symlink(away.join("one"), &link).unwrap();
    let plain = lib.root.join("C64");
    let first = lib.game("C64/Ant.d64", Some((C64, "folder_alias")));
    let second = lib.game("c64/Bee.d64", Some((C64, "folder_alias")));
    confirm(&mut lib.db, &lib.store, &[(plain.clone(), C64.into())]).unwrap();

    let waiting = |lib: &Lib| -> Vec<PathBuf> {
        preview(&lib.db, &lib.store)
            .unwrap()
            .into_iter()
            .filter(|c| !c.already_confirmed && c.games > 0)
            .map(|c| c.folder)
            .collect()
    };
    assert_eq!(waiting(&lib), vec![link.clone()], "only the other folder");
    let done = confirm(&mut lib.db, &lib.store, &[(link.clone(), C64.into())]).unwrap();
    assert_eq!(done.confirmed, 1);
    assert!(waiting(&lib).is_empty(), "both are settled");
    assert_eq!(link_target(&plain), None);
    assert!(link_target(&link).is_some_and(|to| to.ends_with("fast/one")));

    // As after a restart: the saved file alone decides.
    let bee = link.join("Bee.d64");
    assert!(still_applies(&lib.store, &bee, C64));
    apply(&mut lib.db, &lib.store).unwrap();
    assert!(waiting(&lib).is_empty());
    for id in [first, second] {
        assert_eq!(
            lib.current(id),
            Some((C64.into(), CONFIRMED_FOLDER_SOURCE.into()))
        );
    }

    // The link leads to another folder now: that one was never confirmed.
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(away.join("two"), &link).unwrap();
    assert!(!still_applies(&lib.store, &bee, C64));
    // And while the drive behind it is away, nothing is taken for granted.
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(away.join("gone"), &link).unwrap();
    assert!(!still_applies(&lib.store, &bee, C64));
    assert!(still_applies(&lib.store, &plain.join("Ant.d64"), C64));
}

fn listed_in_a_catalogue(lib: &Lib, id: i64, system: Option<&str>) {
    let facts = match system {
        Some(system) => format!(r#"{{"source":{{"configured_platform":"{system}"}}}}"#),
        None => "{}".to_string(),
    };
    rusqlite::Connection::open(lib.db.path())
        .unwrap()
        .execute(
            "INSERT INTO library_dat_identities (archive_id, dat_source_id, \
             verification_state, completeness, audited_at, facts_json, created_at, \
             updated_at) VALUES (?1, 'a-list', 'verified_single_match', 'exhaustive', \
             'now', ?2, 'now', 'now')",
            rusqlite::params![id, facts.as_bytes()],
        )
        .unwrap();
}

/// A folder moved the game off the system its catalogue match is of: the old
/// match does not hold it there, and confirming the right system works.
#[test]
fn a_match_of_another_system_never_holds_a_game_on_the_wrong_one() {
    let mut lib = Lib::new();
    let id = lib.game("C64/Moved.tap", Some((C128, "confirmed_folder")));
    listed_in_a_catalogue(&lib, id, Some(C64));
    assert!(!lib.db.games_in_folder(&lib.root).unwrap()[0].in_catalogue);
    assert_eq!(
        lib.db.confirm_folder_platform(id, C64, false).unwrap(),
        ConfirmOutcome::Confirmed
    );
    // Now the match is of its system: no folder takes it away.
    assert!(lib.db.games_in_folder(&lib.root).unwrap()[0].in_catalogue);
    assert!(matches!(
        lib.db.confirm_folder_platform(id, C128, false).unwrap(),
        ConfirmOutcome::Conflict { .. }
    ));
}

/// The same for a changed table of folder names, which acts by itself.
#[test]
fn a_folder_name_never_takes_a_game_from_its_catalogue_match() {
    let mut lib = Lib::new();
    let listed = lib.game("C64/Listed.tap", Some((C64, "folder_alias")));
    let unlisted = lib.game("C64/Unlisted.tap", Some((C64, "folder_alias")));
    listed_in_a_catalogue(&lib, listed, Some(C64));
    let names = [(listed, C128.to_string()), (unlisted, C128.to_string())];
    assert_eq!(lib.db.plan_from_folder_names(&names).unwrap().len(), 1);
    lib.db.set_from_folder_names(&names).unwrap();
    assert_eq!(lib.current(listed), pair(C64, "folder_alias"));
    assert_eq!(lib.current(unlisted), pair(C128, "folder_alias"));
}

/// A game whose system was saved from a folder's name, and which a catalogue
/// of that system lists exactly: confirming the folder as another system
/// leaves it, by the person or by name, and the page says why.
#[test]
fn a_folder_never_takes_a_game_from_the_system_its_catalogue_match_is_of() {
    for source in ["folder_alias", "folder_name_auto", "confirmed_folder"] {
        let mut lib = Lib::new();
        lib.game("C64/Plain.tap", Some((C64, "folder_alias")));
        let listed = lib.game("C64/Listed.tap", Some(("ZX Spectrum", source)));
        let unlisted = lib.game("C64/Unlisted.tap", Some(("ZX Spectrum", source)));
        listed_in_a_catalogue(&lib, listed, None);
        let folder = lib.root.join("C64");

        assert!(
            matches!(
                lib.db.confirm_folder_platform(listed, C64, true).unwrap(),
                ConfirmOutcome::Conflict { .. }
            ),
            "{source}"
        );
        let samples = review_samples(&lib.db, &folder, C64).unwrap();
        let named = samples
            .conflicts
            .iter()
            .find(|game| game.path.ends_with("Listed.tap"))
            .expect("named");
        assert_eq!(named.evidence, Evidence::VerifiedCatalogue, "{source}");

        let done = confirm(&mut lib.db, &lib.store, &[(folder, C64.into())]).unwrap();
        assert_eq!(done.conflicts.len(), 1, "{source}: {done:?}");
        assert_eq!(lib.current(listed), pair("ZX Spectrum", source));
        assert_eq!(lib.current(unlisted), pair(C64, "confirmed_folder"));
    }
}

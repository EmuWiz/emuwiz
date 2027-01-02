//! Owner, 2027-01-02: "Completed results should be committed in small, safe
//! batches throughout identification, not only when an entire system or
//! operation finishes." What a check has read is saved when it is stopped,
//! when EmuWiz closes, and for the most part also when it is killed.
use super::*;
use crate::dat::unfinished_check::cut_off;

const CLOSE_DIR: &str = "EMUWIZ_TEST_REAUDIT_CLOSE_DIR";

fn run(
    f: &Fixture,
    plan: &ReauditPlan,
    cancel: &AtomicBool,
    progress: &dyn Fn(ReauditProgress),
) -> ReauditReport {
    run_reaudit(
        &f.db,
        plan,
        &|_| Ok(f.resolved()),
        &TrustedRoots::none(),
        cancel,
        ReauditLimits::default(),
        progress,
    )
    .unwrap()
}

fn current(f: &Fixture) -> usize {
    f.statuses()
        .values()
        .filter(|s| **s == Status::Current)
        .count()
}

/// A system of fewer than 250 games was one block, saved when its last game
/// was read: closing or killing EmuWiz before that lost every game of it.
#[test]
fn a_small_system_is_saved_while_it_is_checked_and_not_only_at_its_end() {
    let f = Fixture::legacy_library(60);
    let cancel = AtomicBool::new(false);
    let in_library = Cell::new(None);
    let report = run(&f, &f.plan(), &cancel, &|p| {
        if matches!(p, ReauditProgress::SetSaved { .. }) && in_library.get().is_none() {
            // What a kill at this moment would leave.
            in_library.set(Some(current(&f)));
            cancel.store(true, Ordering::Relaxed);
        }
    });
    let saved = in_library.get().unwrap();
    assert!((1..60).contains(&saved), "{saved} of 60 saved");
    assert_eq!((report.verified, report.not_reached), (saved, 60 - saved));
    // What is left is what a later check reads, and nothing else.
    let rest = f.plan();
    assert_eq!((rest.games(), rest.current), (60 - saved, saved));
    let report = run(&f, &rest, &AtomicBool::new(false), &|_| {});
    assert_eq!(report.verified, 60 - saved);
    assert_eq!(current(&f), 60);
}

#[test]
fn stop_pressed_while_games_are_read_saves_them_before_the_check_ends() {
    let f = Fixture::legacy_library(4);
    let cancel = AtomicBool::new(false);
    let report = f
        .reaudit_with(&f.plan(), 4, &cancel, &|p| {
            if matches!(p, ReauditProgress::Audit(DatAuditProgress::Hashing { .. })) {
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .unwrap();
    assert_eq!(report.stopped, Some(ReauditStop::Cancelled));
    assert_eq!((report.verified, report.not_reached), (4, 0));
    assert_eq!(report.finished.len(), 4);
    assert_eq!(current(&f), 4);
}

/// The child half: closing is for the whole process, so it has one of its own.
#[test]
#[ignore = "child process of the closing test; does nothing on its own"]
fn closing_child_runs_the_recheck() {
    let Some(dir) = std::env::var_os(CLOSE_DIR).map(PathBuf::from) else {
        return;
    };
    let f = Fixture {
        dir: tempfile::tempdir().unwrap(),
        db: dir.join("library.sqlite3"),
        dat: dir.join("spectrum.dat"),
        root: dir.join("roms"),
    };
    let sets = Cell::new(0);
    let report = run(&f, &f.plan(), &AtomicBool::new(false), &|p| match p {
        ReauditProgress::SetStarted { .. } => sets.set(sets.get() + 1),
        // The window closes while the second block is read.
        ReauditProgress::Audit(DatAuditProgress::Hashing { .. }) if sets.get() == 2 => {
            assert!(crate::dat::reaudit::set_open(), "the exit waits for it");
            crate::dat::reaudit::finish_for_closing();
        }
        _ => {}
    });
    assert!(!crate::dat::reaudit::set_open());
    assert_eq!(sets.get(), 2, "no other block is started");
    assert_eq!(report.stopped, Some(ReauditStop::Cancelled));
    assert!(report.not_reached > 0);
    std::fs::write(dir.join("closed"), report.verified.to_string()).unwrap();
}

#[test]
fn closing_while_games_are_read_saves_them_and_starts_no_others() {
    let f = Fixture::legacy_library(120);
    let dir = f.db.parent().unwrap();
    let done = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "dat::library_verification::tests::reaudit::kept::closing_child_runs_the_recheck",
            "--ignored",
            "--test-threads=1",
        ])
        .env(CLOSE_DIR, dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(done.success());
    let saved: usize = std::fs::read_to_string(dir.join("closed"))
        .unwrap()
        .parse()
        .unwrap();
    assert!((2..120).contains(&saved), "{saved}");
    assert_eq!(current(&f), saved);
    assert_eq!(f.plan().games(), 120 - saved);
    assert_eq!(
        cut_off(&f.db),
        Some("ZX Spectrum"),
        "the next start goes on"
    );
}

/// Closing and a crash leave the note of the system that was being checked
/// (see the test above for closing); the end of it and a person's Stop do not.
#[test]
fn the_system_being_checked_is_noted_until_it_is_done_or_stopped() {
    let f = Fixture::legacy_library(60);
    let cancel = AtomicBool::new(false);
    let noted = Cell::new(None);
    let note = |p: ReauditProgress| {
        if matches!(p, ReauditProgress::SetSaved { .. }) && noted.get().is_none() {
            // What a crash at this moment would leave.
            noted.set(Some(cut_off(&f.db)));
            cancel.store(true, Ordering::Relaxed);
        }
    };
    let report = run(&f, &f.plan(), &cancel, &note);
    assert!(report.not_reached > 0);
    assert_eq!(noted.take(), Some(Some("ZX Spectrum")));
    assert_eq!(cut_off(&f.db), None, "stopped");

    cancel.store(false, Ordering::Relaxed);
    let seen = Cell::new(false);
    run(&f, &f.plan(), &cancel, &|_| {
        seen.set(seen.get() || cut_off(&f.db).is_some());
    });
    assert_eq!(current(&f), 60);
    assert!(seen.get());
    assert_eq!(cut_off(&f.db), None, "done");
}

/// A check that fits in one block has nothing to go on with.
#[test]
fn a_check_of_a_few_games_leaves_no_note() {
    let f = Fixture::legacy_library(3);
    run(&f, &f.plan(), &AtomicBool::new(false), &|_| {
        assert_eq!(cut_off(&f.db), None);
    });
    assert_eq!(current(&f), 3);
}

#[test]
fn a_catalogue_is_read_once_for_all_the_blocks_of_a_check() {
    let f = Fixture::legacy_library(6);
    let read = Cell::new(0);
    let report = f
        .reaudit_with(&f.plan(), 1, &AtomicBool::new(false), &|p| {
            if matches!(
                p,
                ReauditProgress::Audit(DatAuditProgress::ReadingCatalogue { .. })
            ) {
                read.set(read.get() + 1);
            }
        })
        .unwrap();
    assert_eq!((report.sets_saved, report.verified), (6, 6));
    assert_eq!(read.get(), 1);
    // Kept for that run only: another one reads the list as it is then.
    // Games verified by the earlier contents are asked of all the lists of
    // their system together.
    f.write_games_dat(6, "v2");
    f.sized();
    let registry = f.registry();
    let inputs = super::first_matching::inputs_for(&registry, &f);
    let plan = super::first_matching::plan_with(&f.db, inputs).plan;
    assert_eq!(plan.games(), 6);
    let none = AtomicBool::new(false);
    super::first_matching::run_with(&f.db, inputs, &plan, 3, &none, &|_| {});
    assert_eq!(current(&f), 6);
}

/// Lists too large to keep are read again for each block, so the blocks must
/// not become small because of them.
#[test]
fn lists_that_cannot_be_kept_are_read_for_few_blocks() {
    crate::dat::sources::audit_run::KEPT_ROMS_FOR_TEST.set(0);
    let f = Fixture::legacy_library(120);
    let read = Cell::new(0);
    let report = run(&f, &f.plan(), &AtomicBool::new(false), &|p| {
        if matches!(
            p,
            ReauditProgress::Audit(DatAuditProgress::ReadingCatalogue { .. })
        ) {
            read.set(read.get() + 1);
        }
    });
    assert_eq!(report.verified, 120);
    assert!((1..=3).contains(&read.get()), "read {} times", read.get());
}

/// The library is read once for a check. Two games that exchange their names
/// while it runs, each now lying where the plan has the other, never get each
/// other's result: they keep what they had and are checked again.
#[test]
fn games_renamed_between_two_blocks_never_get_each_others_result() {
    let f = Fixture::legacy_library(60);
    let (one, two, third) = (f.root.join("g0050.tap"), f.root.join("g0051.tap"), "x.tap");
    let place = |id: i64, name: &str| {
        rusqlite::Connection::open(&f.db)
            .unwrap()
            .execute(
                "UPDATE archives SET relative_path=?1, file_name_cached=?1, absolute_path_cached=?2 WHERE id=?3",
                rusqlite::params![name.as_bytes(), f.root.join(name).as_os_str().as_bytes(), id],
            )
            .unwrap();
    };
    let before = [f.facts(51), f.facts(52)];
    let renamed = Cell::new(false);
    run(&f, &f.plan(), &AtomicBool::new(false), &|p| {
        if matches!(p, ReauditProgress::SetSaved { .. }) && !renamed.replace(true) {
            std::fs::rename(&one, f.root.join(third)).unwrap();
            std::fs::rename(&two, &one).unwrap();
            std::fs::rename(f.root.join(third), &two).unwrap();
            place(51, third);
            place(52, "g0050.tap");
            place(51, "g0051.tap");
        }
    });
    assert!(renamed.get());
    assert_eq!(
        [f.facts(51), f.facts(52)],
        before,
        "nothing was saved for them"
    );
    for id in [51, 52] {
        assert_ne!(f.statuses()[&id], Status::Current);
    }
    run(&f, &f.plan(), &AtomicBool::new(false), &|_| {});
    assert_eq!(current(&f), 60);
    for (id, game) in [(51, "Game 0050"), (52, "Game 0051")] {
        assert!(f.facts(id).to_string().contains(game), "{id}");
    }
}

/// Games kept as folders have no file to read, and a game can be gone from
/// its folder. When a whole block is made of such games the run notes each of
/// them and goes on: ending there ended every automatic run at the same games,
/// so nothing after them was ever checked.
#[test]
fn a_block_of_games_without_a_file_does_not_end_the_run() {
    let f = Fixture::legacy_library(60);
    let plan = f.plan();
    for n in 0..20 {
        let path = f.root.join(format!("g{n:04}.tap"));
        std::fs::remove_file(&path).unwrap();
        if n < 10 {
            std::fs::create_dir(&path).unwrap();
        }
    }
    let report = f
        .reaudit_with(&plan, 10, &AtomicBool::new(false), &|_| {})
        .unwrap();
    assert!(report.stopped.is_none(), "{:?}", report.stopped);
    assert_eq!((report.verified, report.not_checked.len()), (40, 20));

    // The folder itself is gone, as with a drive that was disconnected: that
    // says nothing about the games. No note keeps them waiting, and games on
    // other drives get their turn.
    let f = Fixture::legacy_library(20);
    let plan = f.plan();
    std::fs::rename(&f.root, f.dir.path().join("away")).unwrap();
    let report = f
        .reaudit_with(&plan, 10, &AtomicBool::new(false), &|_| {})
        .unwrap();
    assert!(report.stopped.is_none(), "{:?}", report.stopped);
    assert_eq!((report.verified, report.not_checked.len()), (0, 20));
    let notes: i64 = rusqlite::Connection::open(&f.db)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM dat_recheck_attempts", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(notes, 0);
}

/// One game the audit cannot get through does not take its block with it.
#[test]
fn a_game_that_makes_the_audit_fail_is_noted_and_the_others_are_checked() {
    let f = Fixture::legacy_library(60);
    FAILS.lock().unwrap().push(f.root.join("g0007.tap"));
    let report = run(&f, &f.plan(), &AtomicBool::new(false), &|_| {});
    assert!(report.stopped.is_none(), "{:?}", report.stopped);
    assert_eq!(report.verified, 59);
    let noted: Vec<(i64, &str)> = report
        .not_checked
        .iter()
        .map(|note| (note.archive_id, note.reason.as_str()))
        .collect();
    assert_eq!(noted, vec![(8, "the audit failed")]);
}

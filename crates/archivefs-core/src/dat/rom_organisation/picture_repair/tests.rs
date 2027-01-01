use super::super::picture_listing::Approved;
use super::super::picture_listing::Line;
use super::*;

fn write(folder: &Path, name: &str, bytes: &str) -> PathBuf {
    let path = folder.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn files(folder: &Path) -> Vec<(String, String)> {
    let mut found: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            (
                path.file_name().unwrap().to_string_lossy().into_owned(),
                std::fs::read_to_string(&path).unwrap(),
            )
        })
        .collect();
    found.sort();
    found
}

fn line(action: Action, from: &Path, to: Option<PathBuf>) -> Line {
    Line {
        action,
        from: from.to_path_buf(),
        to,
        evidence: super::super::picture_listing::Evidence::Proven,
    }
}

/// r10's stuck shape: a picture parked under a temporary name waits for a
/// name that a shared picture still holds. The shared one is copied to both
/// formats' new names and kept aside; the parked one gets its name. Running
/// again changes nothing, and Undo gives back exactly what was there.
#[test]
fn a_parked_picture_takes_the_name_a_shared_one_gives_up_and_undo_returns_it_all() {
    let dir = tempfile::tempdir().unwrap();
    let covers = dir.path().join("covers");
    std::fs::create_dir(&covers).unwrap();
    let parked = write(&covers, "X (swapping).png", "x picture");
    let shared = write(&covers, "Y.png", "shared picture");
    let before = files(&covers);
    let listing = PictureListing {
        lines: vec![
            line(Action::Copy, &shared, Some(covers.join("A.png"))),
            line(Action::Copy, &shared, Some(covers.join("B.png"))),
            line(Action::GiveWay, &shared, None),
        ],
        moves: vec![(parked.clone(), shared.clone())],
        ..PictureListing::default()
    };
    let journal = dir.path().join("journal");
    let plan = steps_of("one", &listing);
    save(&journal, &plan).unwrap();
    let first = repair(&journal, "one", &Approved::none()).unwrap();
    assert_eq!((first.made, first.failed.len()), (4, 0), "{first:?}");
    let expected = [
        ("A.png", "shared picture"),
        ("B.png", "shared picture"),
        ("Y.png", "x picture"),
    ]
    .map(|(name, bytes)| (name.to_string(), bytes.to_string()));
    assert_eq!(files(&covers), expected);
    let again = repair(&journal, "one", &Approved::none()).unwrap();
    assert_eq!((again.made, again.already), (0, 0), "{again:?}");
    assert_eq!(files(&covers), expected);
    let back = undo(&journal, "one").unwrap();
    assert_eq!((back.made, back.failed.len()), (4, 0), "{back:?}");
    assert_eq!(files(&covers), before);
}

/// What a repair stopped after `cut` steps leaves: they are made, and the
/// record lacks only the word that the last one finished.
fn cut_after(journal: &Path, plan: &RepairPlan, cut: usize) {
    let record = record_of(journal, &plan.operation).unwrap();
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    for (number, step) in plan.steps[..cut].iter().enumerate() {
        note(&record, 'b', number).unwrap();
        rename_noreplace(&step.from, &step.to).unwrap();
        if number + 1 < cut {
            note(&record, 'd', number).unwrap();
        }
    }
}

/// Cut short after any step, the next run finishes the same plan.
#[test]
fn a_repair_cut_short_anywhere_finishes_and_a_ring_of_names_is_followed() {
    for cut in 0..3 {
        let dir = tempfile::tempdir().unwrap();
        let one = write(dir.path(), "one.png", "1");
        let two = write(dir.path(), "two.png", "2");
        let listing = PictureListing {
            moves: vec![(one.clone(), two.clone()), (two, one)],
            ..PictureListing::default()
        };
        let journal = dir.path().join("journal");
        let plan = steps_of("ring", &listing);
        assert_eq!(plan.steps.len(), 3);
        save(&journal, &plan).unwrap();
        cut_after(&journal, &plan, cut);
        let report = repair(&journal, "ring", &Approved::none()).unwrap();
        assert_eq!((report.made, report.failed.len()), (3 - cut, 0), "{cut}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("one.png")).unwrap(),
            "2"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("two.png")).unwrap(),
            "1"
        );
    }
}

#[test]
fn a_different_file_in_the_way_keeps_both() {
    let dir = tempfile::tempdir().unwrap();
    let parked = write(dir.path(), "X (swapping).png", "x");
    let other = write(dir.path(), "Y.png", "someone else's");
    let listing = PictureListing {
        moves: vec![(parked, other.clone())],
        ..PictureListing::default()
    };
    let plan = steps_of("held", &listing);
    assert!(plan.steps.is_empty());
    assert_eq!(plan.conflicts.len(), 1);
    assert_eq!(std::fs::read_to_string(other).unwrap(), "someone else's");
}

#[test]
fn a_duplicate_goes_to_quarantine_only_once_its_twin_has_the_name_and_undo_returns_it() {
    let dir = tempfile::tempdir().unwrap();
    let covers = dir.path().join("covers");
    std::fs::create_dir(&covers).unwrap();
    let first = write(&covers, "a (swapping).png", "same");
    let second = write(&covers, "b (swapping).png", "same");
    let before = files(&covers);
    let name = covers.join("x.png");
    let listing = PictureListing {
        lines: vec![line(Action::Duplicate, &second, Some(name.clone()))],
        moves: vec![(first, name)],
        ..PictureListing::default()
    };
    let journal = tempfile::tempdir().unwrap();
    let plan = steps_of("twin", &listing);
    let kept = plan.steps[1].quarantine.clone().unwrap();
    assert!(kept.starts_with(dir.path().join(".emuwiz-quarantine")));
    save(journal.path(), &plan).unwrap();
    let done = repair(journal.path(), "twin", &Approved::none()).unwrap();
    assert_eq!((done.made, done.failed.len()), (2, 0), "{done:?}");
    assert_eq!(files(&covers), [("x.png".to_string(), "same".to_string())]);
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), "same");
    let again = repair(journal.path(), "twin", &Approved::none()).unwrap();
    assert_eq!((again.made, again.failed.len()), (0, 0), "{again:?}");
    let back = undo(journal.path(), "twin").unwrap();
    assert_eq!(back.failed.len(), 0, "{back:?}");
    assert_eq!(files(&covers), before);
}

/// A destination that already holds the same bytes does not show that a step
/// ran: Undo of a repair cut short after any step gives back what was there.
#[test]
fn undo_of_a_repair_cut_short_takes_no_unrun_step_for_a_run_one() {
    for cut in 0..=2 {
        let dir = tempfile::tempdir().unwrap();
        let one = write(dir.path(), "one.png", "same");
        let two = write(dir.path(), "two.png", "same");
        let listing = PictureListing {
            moves: vec![(one, two.clone()), (two, dir.path().join("three.png"))],
            ..PictureListing::default()
        };
        let before = files(dir.path());
        let journal = tempfile::tempdir().unwrap();
        let plan = steps_of("chain", &listing);
        assert_eq!(plan.steps.len(), 2);
        save(journal.path(), &plan).unwrap();
        cut_after(journal.path(), &plan, cut);
        let back = undo(journal.path(), "chain").unwrap();
        assert_eq!(back.failed, [], "{cut}");
        assert_eq!(files(dir.path()), before, "{cut}");
        assert!(saved_plan(journal.path(), "chain").unwrap().is_none());
    }
}

/// Two identical shared pictures each count the other as their copy, and one
/// of the names is filled again by a later move: one run does it all.
#[test]
fn a_file_gives_way_only_after_the_move_that_puts_its_copy_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let covers = dir.path().join("covers");
    std::fs::create_dir(&covers).unwrap();
    let a = write(&covers, "a.png", "same");
    let b = write(&covers, "b.png", "same");
    let parked = write(&covers, "c (swapping).png", "same");
    let before = files(&covers);
    let listing = PictureListing {
        lines: vec![
            line(Action::GiveWay, &a, None),
            line(Action::Reuse, &a, Some(b.clone())),
            line(Action::GiveWay, &b, None),
            line(Action::Reuse, &b, Some(a.clone())),
        ],
        moves: vec![(parked, a.clone())],
        ..PictureListing::default()
    };
    let journal = tempfile::tempdir().unwrap();
    save(journal.path(), &steps_of("shared", &listing)).unwrap();
    let report = repair(journal.path(), "shared", &Approved::none()).unwrap();
    assert_eq!(report.failed, []);
    assert_eq!(report.made, 3);
    assert_eq!(files(&covers), [("a.png".to_string(), "same".to_string())]);
    assert!(!b.exists());
    let back = undo(journal.path(), "shared").unwrap();
    assert_eq!(back.failed, []);
    assert_eq!(files(&covers), before);
}

/// A destination that holds the same bytes from the start is not a step of
/// this repair: no earlier step may be taken as made because of it.
#[test]
fn an_identical_picture_at_a_later_destination_is_not_taken_for_progress() {
    let dir = tempfile::tempdir().unwrap();
    let covers = dir.path().join("covers");
    std::fs::create_dir(&covers).unwrap();
    let one = write(&covers, "one.png", "1");
    let two = write(&covers, "two.png", "2");
    let old = write(&covers, "old.png", "same");
    let parked = write(&covers, "new (swapping).png", "same");
    let listing = PictureListing {
        lines: vec![
            line(Action::GiveWay, &old, None),
            line(Action::Reuse, &old, Some(parked.clone())),
        ],
        moves: vec![
            (parked.clone(), old.clone()),
            (one.clone(), two.clone()),
            (two.clone(), one.clone()),
        ],
        ..PictureListing::default()
    };
    let journal = tempfile::tempdir().unwrap();
    let mut plan = steps_of("later", &listing);
    // The live order: the move onto the identical name comes after the ring.
    let at = plan
        .steps
        .iter()
        .position(|step| step.from == parked)
        .unwrap();
    let last = plan.steps.remove(at);
    plan.steps.push(last);
    save(journal.path(), &plan).unwrap();
    let report = repair(journal.path(), "later", &Approved::none()).unwrap();
    assert_eq!((report.already, report.failed.len()), (0, 0), "{report:?}");
    assert_eq!(std::fs::read_to_string(one).unwrap(), "2");
    assert_eq!(std::fs::read_to_string(two).unwrap(), "1");
}

#[test]
fn a_finished_repair_has_one_summary_and_a_notice_that_stays_put_away() {
    let dir = tempfile::tempdir().unwrap();
    let covers = dir.path().join("zxs").join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    let from = write(&covers, "a (swapping).png", "a");
    let listing = PictureListing {
        moves: vec![(from, covers.join("x.png"))],
        ..PictureListing::default()
    };
    let journal = tempfile::tempdir().unwrap();
    save(journal.path(), &steps_of("one", &listing)).unwrap();
    assert!(!summaries(journal.path())[0].finished);
    repair(journal.path(), "one", &Approved::none()).unwrap();
    let all = summaries(journal.path());
    assert_eq!(all.len(), 1);
    assert!(all[0].finished && !all[0].seen);
    assert_eq!((all[0].moved, all[0].copied, all[0].recovered), (1, 0, 0));
    assert_eq!(all[0].system.as_deref(), Some("ZX Spectrum"));
    mark_seen(journal.path(), &all[0]).unwrap();
    assert!(summaries(journal.path())[0].seen);
    undo(journal.path(), "one").unwrap();
    assert!(summaries(journal.path()).is_empty());
}

#[test]
fn undo_says_when_a_moved_picture_did_not_come_back() {
    let dir = tempfile::tempdir().unwrap();
    let from = write(dir.path(), "a (swapping).png", "a");
    let listing = PictureListing {
        moves: vec![(from, dir.path().join("x.png"))],
        ..PictureListing::default()
    };
    let journal = tempfile::tempdir().unwrap();
    save(journal.path(), &steps_of("changed", &listing)).unwrap();
    repair(journal.path(), "changed", &Approved::none()).unwrap();
    write(dir.path(), "x.png", "edited since");
    let back = undo(journal.path(), "changed").unwrap();
    assert_eq!((back.made, back.failed.len()), (0, 1), "{back:?}");
    assert!(saved_plan(journal.path(), "changed").unwrap().is_some());
}

#[test]
fn a_second_repair_has_its_own_undo_and_an_unchanged_one_does_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let covers = dir.path().join("covers");
    std::fs::create_dir(&covers).unwrap();
    let journal = dir.path().join("journal");
    let moving = |from: &str, to: &str| PictureListing {
        moves: vec![(covers.join(from), covers.join(to))],
        ..PictureListing::default()
    };
    let names = || {
        files(&covers)
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
    };
    write(&covers, "a.png", "a");
    write(&covers, "b.png", "b");
    for (from, to) in [("a.png", "x.png"), ("b.png", "y.png")] {
        save(&journal, &steps_of("two", &moving(from, to))).unwrap();
        let done = repair(&journal, "two", &Approved::none()).unwrap();
        assert_eq!((done.made, done.failed.len()), (1, 0), "{done:?}");
    }
    assert_eq!(rounds(&journal, "two").unwrap().len(), 2);
    let again = repair(&journal, "two", &Approved::All).unwrap();
    assert_eq!((again.made, again.already), (0, 0), "{again:?}");
    assert_eq!(rounds(&journal, "two").unwrap().len(), 2);
    assert_eq!(undo(&journal, "two").unwrap().made, 1);
    assert_eq!(names(), ["b.png", "x.png"]);
    assert_eq!(placed(&journal, "two"), [covers.join("x.png")].into());
}

#[test]
fn a_copy_never_writes_through_a_link_planted_at_its_partial_name() {
    let dir = tempfile::tempdir().unwrap();
    let from = write(dir.path(), "a.png", "picture");
    let victim = write(dir.path(), "victim", "keep me");
    let to = dir.path().join("b.png");
    std::os::unix::fs::symlink(&victim, with_suffix(&to, PASSING)).unwrap();
    assert!(copy_new(&from, &to).is_err());
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");
    std::fs::remove_file(with_suffix(&to, PASSING)).unwrap();
    write(dir.path(), "b.png.repairing", "pic");
    copy_new(&from, &to).unwrap();
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "picture");
}

/// Two pictures of the same size that turn out to be different: the steps
/// that cannot be made as planned are left as they are and named, the repair
/// ends all the same, and its Undo takes back exactly what it made.
#[test]
fn a_repair_with_steps_it_can_never_make_still_ends_and_its_undo_works() {
    let dir = tempfile::tempdir().unwrap();
    let covers = dir.path().join("covers");
    std::fs::create_dir(&covers).unwrap();
    let parked = write(&covers, "X (swapping).png", "x picture");
    let shared = write(&covers, "Y.png", "shared picture");
    let free = write(&covers, "P (swapping).png", "p picture");
    let listing = PictureListing {
        lines: vec![
            line(Action::Copy, &shared, Some(covers.join("A.png"))),
            line(Action::GiveWay, &shared, None),
        ],
        moves: vec![
            (parked.clone(), shared.clone()),
            (free, covers.join("Q.png")),
        ],
        ..PictureListing::default()
    };
    let journal = dir.path().join("journal");
    let plan = steps_of("stuck", &listing);
    assert_eq!(plan.steps.len(), 4, "{plan:?}");
    save(&journal, &plan).unwrap();
    // Since the preview, a different picture has appeared where the copy goes.
    write(&covers, "A.png", "someone else's");
    let before = files(&covers);
    let report = repair(&journal, "stuck", &Approved::none()).unwrap();
    assert_eq!(report.failed, [], "{report:?}");
    assert_eq!((report.made, report.left.len()), (1, 3), "{report:?}");
    let saved = saved_plan(&journal, "stuck").unwrap().unwrap();
    assert!(saved.finished);
    assert_eq!(saved.steps.len(), 1);
    assert!(saved.left.iter().any(|(file, _)| file == &parked));
    // Nothing was overwritten and the three stayed where they were.
    for (name, text) in [
        ("A.png", "someone else's"),
        ("Y.png", "shared picture"),
        ("X (swapping).png", "x picture"),
        ("Q.png", "p picture"),
    ] {
        assert_eq!(std::fs::read_to_string(covers.join(name)).unwrap(), text);
    }
    let again = repair(&journal, "stuck", &Approved::none()).unwrap();
    assert_eq!((again.made, again.failed.len()), (0, 0), "{again:?}");
    let back = undo(&journal, "stuck").unwrap();
    assert_eq!((back.made, back.failed.len()), (1, 0), "{back:?}");
    assert_eq!(files(&covers), before);
    assert!(saved_plan(&journal, "stuck").unwrap().is_none());
}

/// A folder that cannot be read (its drive went away) says nothing about the
/// files in it: the repair stays unfinished and goes on when it is back.
#[test]
fn a_folder_that_went_away_is_not_taken_for_a_changed_file() {
    let dir = tempfile::tempdir().unwrap();
    let covers = dir.path().join("covers");
    std::fs::create_dir(&covers).unwrap();
    let parked = write(&covers, "X (swapping).png", "x picture");
    let listing = PictureListing {
        moves: vec![(parked, covers.join("X.png"))],
        ..PictureListing::default()
    };
    let journal = dir.path().join("journal");
    save(&journal, &steps_of("away", &listing)).unwrap();
    let elsewhere = dir.path().join("unplugged");
    std::fs::rename(&covers, &elsewhere).unwrap();
    let report = repair(&journal, "away", &Approved::none()).unwrap();
    assert_eq!((report.made, report.failed.len()), (0, 1), "{report:?}");
    assert_eq!(report.left, []);
    assert!(!saved_plan(&journal, "away").unwrap().unwrap().finished);
    std::fs::rename(&elsewhere, &covers).unwrap();
    let report = repair(&journal, "away", &Approved::none()).unwrap();
    assert_eq!((report.made, report.failed.len()), (1, 0), "{report:?}");
    assert!(saved_plan(&journal, "away").unwrap().unwrap().finished);
}

/// A repair cut short whose remaining step can no longer be made: Undo puts
/// back what the record shows it made and is not refused.
#[test]
fn undo_of_a_repair_cut_short_is_never_refused_for_a_step_that_did_not_run() {
    let dir = tempfile::tempdir().unwrap();
    let one = write(dir.path(), "one (swapping).png", "1");
    let two = write(dir.path(), "two (swapping).png", "2");
    let listing = PictureListing {
        moves: vec![
            (one, dir.path().join("one.png")),
            (two, dir.path().join("two.png")),
        ],
        ..PictureListing::default()
    };
    let before = files(dir.path());
    let journal = tempfile::tempdir().unwrap();
    let plan = steps_of("cut", &listing);
    assert_eq!(plan.steps.len(), 2);
    save(journal.path(), &plan).unwrap();
    cut_after(journal.path(), &plan, 1);
    // The step that did not run can never be made now.
    let blocked = plan.steps[1].to.clone();
    std::fs::write(&blocked, "in the way").unwrap();
    let back = undo(journal.path(), "cut").unwrap();
    assert_eq!((back.made, back.failed.len()), (1, 0), "{back:?}");
    std::fs::remove_file(&blocked).unwrap();
    assert_eq!(files(dir.path()), before);
    assert!(saved_plan(journal.path(), "cut").unwrap().is_none());
}

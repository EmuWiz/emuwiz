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
    let first = repair(
        &journal,
        "one",
        &super::super::picture_listing::Approved::none(),
    )
    .unwrap();
    assert_eq!((first.made, first.failed.len()), (4, 0), "{first:?}");
    let expected = [
        ("A.png", "shared picture"),
        ("B.png", "shared picture"),
        ("Y.png", "x picture"),
    ]
    .map(|(name, bytes)| (name.to_string(), bytes.to_string()));
    assert_eq!(files(&covers), expected);
    let again = repair(
        &journal,
        "one",
        &super::super::picture_listing::Approved::none(),
    )
    .unwrap();
    assert_eq!((again.made, again.already), (0, 4), "{again:?}");
    assert_eq!(files(&covers), expected);
    let back = undo(&journal, "one").unwrap();
    assert_eq!((back.made, back.failed.len()), (4, 0), "{back:?}");
    assert_eq!(files(&covers), before);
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
        for step in &plan.steps[..cut] {
            rename_noreplace(&step.from, &step.to).unwrap();
        }
        let report = repair(
            &journal,
            "ring",
            &super::super::picture_listing::Approved::none(),
        )
        .unwrap();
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
    let done = repair(
        journal.path(),
        "twin",
        &super::super::picture_listing::Approved::none(),
    )
    .unwrap();
    assert_eq!((done.made, done.failed.len()), (2, 0), "{done:?}");
    assert_eq!(files(&covers), [("x.png".to_string(), "same".to_string())]);
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), "same");
    let again = repair(
        journal.path(),
        "twin",
        &super::super::picture_listing::Approved::none(),
    )
    .unwrap();
    assert_eq!((again.made, again.failed.len()), (0, 0), "{again:?}");
    let back = undo(journal.path(), "twin").unwrap();
    assert_eq!(back.failed.len(), 0, "{back:?}");
    assert_eq!(files(&covers), before);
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
    repair(
        journal.path(),
        "changed",
        &super::super::picture_listing::Approved::none(),
    )
    .unwrap();
    write(dir.path(), "x.png", "edited since");
    let back = undo(journal.path(), "changed").unwrap();
    assert_eq!((back.made, back.failed.len()), (0, 1), "{back:?}");
    assert!(saved_plan(journal.path(), "changed").unwrap().is_some());
}

use super::super::ContinuityError;
use super::super::model::InUse;
use super::super::store::*;
use super::*;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[test]
fn a_snapshot_is_verified_and_recovered_into_a_new_folder_without_touching_the_original() {
    let bench = Bench::new();
    let card = bench.file("Mcd001.ps2", &vec![7u8; 70_000]);
    let before = tree(&bench.dir.path().join("saves"));

    let outcome = bench
        .store
        .capture(&request("dev", &[&card], 100), &CLOSED)
        .unwrap();
    let CaptureOutcome::Created {
        manifest,
        new_bytes,
        ..
    } = outcome
    else {
        panic!("first snapshot must be new");
    };
    assert_eq!(new_bytes, 70_000);
    assert_eq!(
        manifest.body.boundary,
        CaptureBoundary::EmulatorClosedObserved
    );
    assert!(bench.store.verify(&manifest.snapshot_id).unwrap().intact());

    let destination = bench.dir.path().join("recovered");
    let plan = bench
        .store
        .plan_recovery(&manifest.snapshot_id, &destination)
        .unwrap();
    assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
    assert!(!destination.exists(), "a plan writes nothing");
    let receipt = bench
        .store
        .recover_to_new(&manifest.snapshot_id, &destination)
        .unwrap();
    assert_eq!(
        fs::read(destination.join("Mcd001.ps2")).unwrap(),
        vec![7u8; 70_000]
    );
    assert!(destination.join("EMUWIZ-RECOVERY.json").is_file());
    assert_eq!(receipt.files.len(), 1);
    assert_eq!(
        tree(&bench.dir.path().join("saves")),
        before,
        "the original is untouched"
    );
}

#[test]
fn identical_content_is_stored_once_and_an_unchanged_save_makes_no_new_snapshot() {
    let bench = Bench::new();
    let a = bench.file("a.srm", &[1u8; 4096]);
    let first = bench
        .store
        .capture(&request("dev", &[&a], 100), &CLOSED)
        .unwrap();
    let again = bench
        .store
        .capture(&request("dev", &[&a], 200), &CLOSED)
        .unwrap();
    assert!(
        matches!(again, CaptureOutcome::Unchanged { ref existing } if existing.snapshot_id == first.manifest().snapshot_id)
    );

    // The same bytes under another name and location: a new snapshot, no new content.
    fs::create_dir(bench.dir.path().join("other")).unwrap();
    let b = bench.dir.path().join("other/b.srm");
    fs::write(&b, [1u8; 4096]).unwrap();
    let CaptureOutcome::Created {
        new_bytes,
        reused_bytes,
        ..
    } = bench
        .store
        .capture(&request("dev", &[&b], 300), &CLOSED)
        .unwrap()
    else {
        panic!("a different location is a different history");
    };
    assert_eq!((new_bytes, reused_bytes), (0, 4096));
    let usage = bench.store.usage();
    assert_eq!(
        (
            usage.snapshots,
            usage.objects,
            usage.stored_bytes,
            usage.logical_bytes
        ),
        (2, 1, 4096, 8192)
    );
}

#[test]
fn history_links_each_snapshot_to_the_one_before() {
    let bench = Bench::new();
    let a = bench.file("a.srm", b"one");
    let first = bench
        .store
        .capture(&request("dev", &[&a], 100), &CLOSED)
        .unwrap();
    fs::write(&a, b"two").unwrap();
    let second = bench
        .store
        .capture(&request("dev", &[&a], 50), &CLOSED)
        .unwrap();
    assert_eq!(
        second.manifest().body.parent.as_deref(),
        Some(first.manifest().snapshot_id.as_str())
    );
    assert_eq!(
        second.manifest().body.lineage,
        first.manifest().body.lineage
    );
}

#[test]
fn a_damaged_stored_copy_is_reported_never_recovered_from_and_never_silently_replaced() {
    let bench = Bench::new();
    let a = bench.file("a.srm", &[9u8; 1000]);
    let manifest = bench
        .store
        .capture(&request("dev", &[&a], 100), &CLOSED)
        .unwrap()
        .manifest()
        .clone();
    let object = bench
        .store
        .root()
        .join("objects")
        .join(&manifest.body.files[0].sha256[..2])
        .join(&manifest.body.files[0].sha256);
    fs::set_permissions(&object, fs::Permissions::from_mode(0o600)).unwrap();
    let mut bytes = fs::read(&object).unwrap();
    bytes[500] ^= 0x01; // one flipped bit
    fs::write(&object, bytes).unwrap();

    let report = bench.store.verify(&manifest.snapshot_id).unwrap();
    assert!(!report.intact());
    assert!(matches!(report.files[0].1, FileCheck::Corrupt { .. }));
    let refused = bench
        .store
        .recover_to_new(&manifest.snapshot_id, &bench.dir.path().join("out"))
        .unwrap_err();
    assert!(matches!(refused, ContinuityError::Refused(_)), "{refused}");
    assert!(!bench.dir.path().join("out").exists());

    // Taking the snapshot again must not quietly paper over the damage.
    let again = bench
        .store
        .capture(&request("dev", &[&a], 200), &CLOSED)
        .unwrap_err();
    assert!(matches!(again, ContinuityError::Corrupt(_)), "{again}");
}

#[test]
fn a_missing_stored_copy_is_reported_as_missing() {
    let bench = Bench::new();
    let a = bench.file("a.srm", &[9u8; 10]);
    let manifest = bench
        .store
        .capture(&request("dev", &[&a], 100), &CLOSED)
        .unwrap()
        .manifest()
        .clone();
    let sha = &manifest.body.files[0].sha256;
    fs::remove_file(bench.store.root().join("objects").join(&sha[..2]).join(sha)).unwrap();
    assert_eq!(
        bench.store.verify(&manifest.snapshot_id).unwrap().files[0].1,
        FileCheck::Missing
    );
}

#[test]
fn a_crash_before_the_record_is_written_leaves_no_snapshot() {
    for step in ["before-link", "after-object", "before-manifest"] {
        let bench = Bench::new();
        let a = bench.file("a.srm", &[3u8; 2048]);
        CRASH_AT.with(|at| *at.borrow_mut() = Some(step));
        let crashed = bench.store.capture(&request("dev", &[&a], 100), &CLOSED);
        CRASH_AT.with(|at| *at.borrow_mut() = None);
        assert!(crashed.is_err(), "{step}");
        assert!(
            bench.store.list().is_empty(),
            "{step}: nothing half-made is visible"
        );
        // The next attempt starts clean and succeeds; leftovers are only reported.
        let ok = bench
            .store
            .capture(&request("dev", &[&a], 200), &CLOSED)
            .unwrap();
        assert!(
            bench
                .store
                .verify(&ok.manifest().snapshot_id)
                .unwrap()
                .intact(),
            "{step}"
        );
        assert!(bench.store.health().damaged_manifests.is_empty(), "{step}");
    }
}

#[test]
fn links_and_escaping_names_are_refused() {
    let bench = Bench::new();
    let real = bench.file("real.srm", b"data");
    let link = bench.dir.path().join("saves/link.srm");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let refused = bench
        .store
        .capture(&request("dev", &[&link], 1), &CLOSED)
        .unwrap_err();
    assert!(
        matches!(refused, ContinuityError::Refused(ref text) if text.contains("link")),
        "{refused}"
    );

    for name in ["../escape", "/etc/passwd", "a/../../b", "", "a\0b"] {
        let mut bad = request("dev", &[&real], 1);
        bad.files[0].name = name.to_string();
        assert!(
            matches!(
                bench.store.capture(&bad, &CLOSED),
                Err(ContinuityError::Refused(_))
            ),
            "{name:?}"
        );
    }
    assert!(bench.store.list().is_empty());

    // A directory or a FIFO is not a save file either.
    let fifo = bench.dir.path().join("saves/pipe");
    let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    assert!(matches!(
        bench.store.capture(&request("dev", &[&fifo], 1), &CLOSED),
        Err(ContinuityError::Refused(_))
    ));
}

#[test]
fn a_shared_hard_link_is_copied_and_pointed_out() {
    let bench = Bench::new();
    let a = bench.file("a.srm", b"shared");
    fs::hard_link(&a, bench.dir.path().join("saves/second-name.srm")).unwrap();
    let manifest = bench
        .store
        .capture(&request("dev", &[&a], 1), &CLOSED)
        .unwrap()
        .manifest()
        .clone();
    assert_eq!(manifest.body.files[0].source_hard_links, 2);
    assert!(
        manifest
            .body
            .checks
            .iter()
            .any(|check| check.contains("hard link"))
    );
}

#[test]
fn a_running_emulator_or_open_save_is_always_refused() {
    let bench = Bench::new();
    let a = bench.file("a.srm", b"data");
    for state in [InUse::EmulatorRunning, InUse::OpenByAProgram] {
        let mut ask = request("dev", &[&a], 1);
        ask.allow_unproven_closure = true; // even when a best-effort copy was asked for
        let refused = bench.store.capture(&ask, &Fixed(state)).unwrap_err();
        assert!(matches!(refused, ContinuityError::InUse(_)), "{refused}");
    }
    assert!(bench.store.list().is_empty());
}

#[test]
fn unknown_is_refused_unless_asked_for_and_is_then_labelled_unverified_for_good() {
    let bench = Bench::new();
    let a = bench.file("a.srm", b"data");
    let unknown = Fixed(InUse::Unknown);
    let refused = bench
        .store
        .capture(&request("dev", &[&a], 1), &unknown)
        .unwrap_err();
    assert!(
        matches!(refused, ContinuityError::ClosureUnproven(_)),
        "{refused}"
    );

    let mut ask = request("dev", &[&a], 2);
    ask.allow_unproven_closure = true;
    let best_effort = bench
        .store
        .capture(&ask, &unknown)
        .unwrap()
        .manifest()
        .clone();
    assert_eq!(best_effort.body.boundary, CaptureBoundary::StableReadOnly);
    assert!(
        best_effort
            .body
            .checks
            .iter()
            .any(|check| check.starts_with("UNVERIFIED"))
    );

    // The same bytes taken later at a verified safe point are a separate
    // snapshot: the unverified copy never stands in for a verified one.
    let verified = bench
        .store
        .capture(&request("dev", &[&a], 3), &CLOSED)
        .unwrap();
    assert!(matches!(verified, CaptureOutcome::Created { .. }));
    assert_eq!(
        verified.manifest().body.boundary,
        CaptureBoundary::EmulatorClosedObserved
    );
    // ...and the reverse: a later unverified look does not get the verified label.
    let mut ask = request("dev", &[&a], 4);
    ask.allow_unproven_closure = true;
    let later = bench.store.capture(&ask, &unknown).unwrap();
    assert_eq!(
        later.manifest().body.boundary,
        CaptureBoundary::StableReadOnly
    );
}

/// Closed when the copy starts, a writer by the time it ends.
struct WriterArrives(AtomicUsize);
impl InUseObserver for WriterArrives {
    fn observe(&self, _: &str, _: &Path) -> InUse {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            InUse::NotDetected
        } else {
            InUse::OpenByAProgram
        }
    }
}

#[test]
fn a_writer_that_appears_during_the_copy_means_nothing_is_kept() {
    let bench = Bench::new();
    let a = bench.file("a.srm", b"data");
    let refused = bench
        .store
        .capture(
            &request("dev", &[&a], 1),
            &WriterArrives(AtomicUsize::new(0)),
        )
        .unwrap_err();
    assert!(
        matches!(refused, ContinuityError::InUse(ref text) if text.contains("during the copy")),
        "{refused}"
    );
    assert!(bench.store.list().is_empty());
    assert_eq!(bench.store.usage().objects, 0);
}

/// A writer rewrites the file in place, in pieces, over and over. Reading
/// the file twice is not enough on its own: a writer that pauses half-way
/// leaves a file that reads the same twice and is still torn (this test
/// caught exactly that when it trusted the double read alone). What makes a
/// snapshot "verified" is the kernel lease: it is only granted while no
/// program has the file open, and it is broken the moment one opens it to
/// write. So a verified snapshot here is always one whole version.
#[test]
fn a_file_being_rewritten_is_never_kept_torn_at_a_verified_safe_point() {
    use super::super::discover::ProcessObserver;
    // The kernel lease is what this test is about: never without one.
    let bench = Bench::leasable();
    let size = 2 * 1024 * 1024;
    let (all_a, all_b) = (vec![0xAAu8; size], vec![0xBBu8; size]);
    let path = bench.file("card.ps2", &all_a);
    let empty_proc = tempfile::tempdir().unwrap();
    let observer = ProcessObserver::with_proc_root(empty_proc.path().to_path_buf());
    // Before the writer starts: the lease is granted and the copy is kept
    // as verified, so this test cannot pass by refusing everything.
    let quiet = bench
        .store
        .capture(&request("dev", &[&path], 1000), &observer)
        .unwrap();
    assert_eq!(
        quiet.manifest().body.copy_safety(),
        super::super::store::CopySafety::Verified
    );
    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let (path, stop, a, b) = (path.clone(), stop.clone(), all_a.clone(), all_b.clone());
        std::thread::spawn(move || {
            use std::io::Write;
            let mut flip = false;
            while !stop.load(Ordering::Relaxed) {
                let Ok(mut file) = fs::OpenOptions::new().write(true).open(&path) else {
                    continue;
                };
                let source = if flip { &a } else { &b };
                for chunk in source.chunks(64 * 1024) {
                    file.write_all(chunk).unwrap();
                    std::thread::yield_now(); // pause mid-rewrite, as a busy emulator does
                }
                flip = !flip;
            }
        })
    };
    let (mut kept, mut refused) = (0, 0);
    for round in 0..60 {
        let mut ask = request("dev", &[&path], round);
        ask.provenance.emulator = "PCSX2".into();
        match bench.store.capture(&ask, &observer) {
            Ok(outcome) => {
                kept += 1;
                let manifest = outcome.manifest();
                assert_eq!(
                    manifest.body.copy_safety(),
                    super::super::store::CopySafety::Verified,
                    "kept under a kernel lease"
                );
                let bytes = bench
                    .store
                    .read_object(&manifest.body.files[0].sha256)
                    .unwrap();
                assert!(
                    bytes == all_a || bytes == all_b,
                    "a torn copy was kept as verified"
                );
            }
            Err(ContinuityError::InUse(_) | ContinuityError::Unstable(_)) => refused += 1,
            Err(other) => panic!("{other}"),
        }
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
    assert!(refused > 0, "the writer was never noticed ({kept} kept)");
}

#[test]
fn the_size_limit_stops_a_snapshot_and_nothing_is_removed_to_make_room() {
    let dir = tempfile::tempdir().unwrap();
    let store = SnapshotStore::open_with_budget(&dir.path().join("store"), 3000).unwrap();
    let a = dir.path().join("a.srm");
    fs::write(&a, [1u8; 2000]).unwrap();
    store.capture(&request("dev", &[&a], 1), &CLOSED).unwrap();
    fs::write(&a, [2u8; 2000]).unwrap();
    let refused = store
        .capture(&request("dev", &[&a], 2), &CLOSED)
        .unwrap_err();
    assert!(
        matches!(refused, ContinuityError::NoSpace(ref text) if text.contains("Nothing is removed automatically")),
        "{refused}"
    );
    assert_eq!(store.list().len(), 1, "the earlier snapshot is still there");
    assert!(store.verify(&store.list()[0].snapshot_id).unwrap().intact());
}

#[test]
fn recovery_never_overwrites_and_an_interrupted_recovery_leaves_no_destination() {
    let bench = Bench::new();
    let a = bench.file("a.srm", b"progress");
    let id = bench
        .store
        .capture(&request("dev", &[&a], 1), &CLOSED)
        .unwrap()
        .manifest()
        .snapshot_id
        .clone();

    let existing = bench.dir.path().join("existing");
    fs::create_dir(&existing).unwrap();
    fs::write(existing.join("a.srm"), b"do not lose me").unwrap();
    for destination in [
        existing.clone(),
        bench.dir.path().join("saves"),
        bench.dir.path().join("saves/inside"),
        bench.store.root().join("x"),
        PathBuf::from("relative"),
    ] {
        let refused = bench.store.recover_to_new(&id, &destination).unwrap_err();
        assert!(
            matches!(refused, ContinuityError::Refused(_)),
            "{}: {refused}",
            destination.display()
        );
    }
    assert_eq!(fs::read(existing.join("a.srm")).unwrap(), b"do not lose me");
    assert_eq!(fs::read(&a).unwrap(), b"progress");

    let destination = bench.dir.path().join("out");
    CRASH_AT.with(|at| *at.borrow_mut() = Some("recover-after-file"));
    let crashed = bench.store.recover_to_new(&id, &destination);
    CRASH_AT.with(|at| *at.borrow_mut() = None);
    assert!(crashed.is_err());
    assert!(
        !destination.exists(),
        "a half-recovered folder must not look finished"
    );
    // The same destination can be used once the recovery is run again.
    bench.store.recover_to_new(&id, &destination).unwrap();
    assert_eq!(fs::read(destination.join("a.srm")).unwrap(), b"progress");
}

#[test]
fn an_edited_snapshot_record_is_not_believed() {
    let bench = Bench::new();
    let a = bench.file("a.srm", b"data");
    let manifest = bench
        .store
        .capture(&request("dev", &[&a], 1), &CLOSED)
        .unwrap()
        .manifest()
        .clone();
    let record = bench
        .store
        .root()
        .join("manifests")
        .join(&manifest.body.lineage);
    let path = fs::read_dir(&record)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("emulator_closed_observed", "imported");
    fs::write(&path, text).unwrap();
    assert!(
        bench.store.list().is_empty(),
        "the altered record is not listed"
    );
    assert_eq!(bench.store.health().damaged_manifests, vec![path]);
    assert!(matches!(
        bench.store.get(&manifest.snapshot_id),
        Err(ContinuityError::NotFound(_))
    ));
}

#[test]
fn a_record_cannot_name_content_outside_the_store() {
    let bench = Bench::new();
    let a = bench.file("a.srm", b"data");
    let good = bench
        .store
        .capture(&request("dev", &[&a], 1), &CLOSED)
        .unwrap()
        .manifest()
        .clone();
    for (name, sha) in [
        ("../../outside", good.body.files[0].sha256.clone()),
        ("ok", "../../../etc/passwd".to_string()),
    ] {
        let mut body = good.body.clone();
        body.captured_unix = 99;
        body.files[0].name = name.to_string();
        body.files[0].sha256 = sha;
        let forged = SnapshotManifest {
            format_version: 1,
            snapshot_id: body_id(&body),
            body,
        };
        assert!(bench.store.put_manifest(&forged).is_err(), "{name}");
    }
    assert_eq!(bench.store.list().len(), 1);
}

#[test]
fn pruning_is_a_proposal_that_counts_shared_content_once_and_deletes_nothing() {
    let bench = Bench::new();
    let a = bench.file("a.srm", &[0u8; 1000]);
    for (time, fill) in [(1, 1u8), (2, 2), (3, 1), (4, 4)] {
        fs::write(&a, [fill; 1000]).unwrap();
        bench
            .store
            .capture(&request("dev", &[&a], time), &CLOSED)
            .unwrap();
    }
    let before = tree(bench.store.root());
    let proposal = bench.store.pruning_proposal(2);
    // Snapshots 1 and 2 are candidates. Snapshot 1's content is still used
    // by snapshot 3 (kept), so only snapshot 2's bytes would be freed.
    assert_eq!(proposal.candidates.len(), 2);
    assert_eq!(proposal.would_free_bytes, 1000);
    assert!(proposal.nothing_was_deleted);
    assert_eq!(tree(bench.store.root()), before);
    assert_eq!(
        bench.store.pruning_proposal(0).candidates.len(),
        3,
        "at least one is always kept"
    );
}

#[test]
fn snapshot_ids_are_repeatable() {
    let ids: Vec<String> = (0..2)
        .map(|_| {
            let dir = tempfile::tempdir().unwrap();
            // Same path both times, so the same provenance.
            let root = PathBuf::from("/nonexistent-save-root");
            let store = SnapshotStore::open(&dir.path().join("store")).unwrap();
            let file = dir.path().join("a.srm");
            fs::write(&file, b"same").unwrap();
            fs::File::open(&file)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000))
                .unwrap();
            let mut ask = request("dev", &[&file], 5);
            ask.provenance.source_root = root;
            store
                .capture(&ask, &CLOSED)
                .unwrap()
                .manifest()
                .snapshot_id
                .clone()
        })
        .collect();
    assert_eq!(ids[0], ids[1]);
}

// ---- Regression tests for the independent review of 2026-11-21 ----

#[test]
fn a_record_cannot_be_filed_into_another_history() {
    // A record whose history key is not the one its own device, emulator
    // and source location give (for example one of this device's keys).
    let bench = Bench::new();
    let a = bench.file("a.srm", b"mine");
    let mine = bench
        .store
        .capture(&request("this-device", &[&a], 1), &CLOSED)
        .unwrap()
        .manifest()
        .clone();
    let mut body = mine.body.clone();
    body.provenance.device_id = "other-device".to_string(); // lineage left as ours
    body.captured_unix = 4_000_000_000;
    let foreign = SnapshotManifest {
        format_version: 1,
        snapshot_id: body_id(&body),
        body,
    };
    let refused = bench.store.put_manifest(&foreign).unwrap_err();
    assert!(
        matches!(refused, ContinuityError::Refused(ref text) if text.contains("not its own")),
        "{refused}"
    );
    assert_eq!(bench.store.list_lineage(&mine.body.lineage).len(), 1);
}

#[test]
fn a_record_is_never_published_with_a_size_its_content_does_not_have() {
    let bench = Bench::new();
    let a = bench.file("a.srm", b"twelve bytes");
    let good = bench
        .store
        .capture(&request("dev", &[&a], 1), &CLOSED)
        .unwrap()
        .manifest()
        .clone();
    for claimed in [0u64, 127 * 1024 * 1024] {
        let mut body = good.body.clone();
        body.captured_unix = 50;
        body.files[0].size_bytes = claimed;
        let lying = SnapshotManifest {
            format_version: 1,
            snapshot_id: body_id(&body),
            body,
        };
        assert!(
            bench.store.put_manifest(&lying).is_err(),
            "claimed {claimed}"
        );
    }
    assert_eq!(bench.store.list().len(), 1);
    assert_eq!(bench.store.usage().stored_bytes, 12);
}

#[test]
fn the_recovery_record_can_never_replace_a_file_of_the_snapshot() {
    let bench = Bench::new();
    let named_like_the_record = bench.file(
        RECOVERY_RECEIPT_NAME,
        b"a save file that happens to have this name",
    );
    let refused = bench
        .store
        .capture(&request("dev", &[&named_like_the_record], 1), &CLOSED)
        .unwrap_err();
    assert!(matches!(refused, ContinuityError::Refused(_)), "{refused}");
    assert!(bench.store.list().is_empty());
    // A recovery writes its record as a new file and files in sub-folders survive.
    let a = bench.file("a.srm", b"data");
    let mut ask = request("dev", &[&a], 2);
    ask.files[0].name = "sub/folder/a.srm".to_string();
    let id = bench
        .store
        .capture(&ask, &CLOSED)
        .unwrap()
        .manifest()
        .snapshot_id
        .clone();
    let out = bench.dir.path().join("out");
    bench.store.recover_to_new(&id, &out).unwrap();
    assert_eq!(fs::read(out.join("sub/folder/a.srm")).unwrap(), b"data");
    assert!(fs::read(out.join(RECOVERY_RECEIPT_NAME)).unwrap().len() > 10);
}

#[test]
fn a_destination_spelled_with_dots_is_still_recognised_as_inside_the_store() {
    let bench = Bench::new();
    let a = bench.file("a.srm", b"data");
    let id = bench
        .store
        .capture(&request("dev", &[&a], 1), &CLOSED)
        .unwrap()
        .manifest()
        .snapshot_id
        .clone();
    let sneaky = bench.dir.path().join("saves/../store/manifests/new");
    let plan = bench.store.plan_recovery(&id, &sneaky).unwrap();
    assert!(
        plan.blockers
            .iter()
            .any(|blocker| blocker.contains("inside the snapshot store")),
        "{:?}",
        plan.blockers
    );
    let into_saves = bench.dir.path().join("store/../saves/inner");
    let plan = bench.store.plan_recovery(&id, &into_saves).unwrap();
    assert!(
        plan.blockers
            .iter()
            .any(|blocker| blocker.contains("own save location")),
        "{:?}",
        plan.blockers
    );
}

#[test]
fn a_save_that_changed_since_it_was_listed_is_not_snapshotted_under_the_old_listing() {
    let bench = Bench::new();
    let card = bench.file("card.ps2", b"as it was when listed");
    let mut ask = request("dev", &[&card], 1);
    ask.expected_sha256.insert(
        "card.ps2".into(),
        crate::save_continuity::sha256_hex(b"as it was when listed"),
    );
    fs::write(&card, b"written again since").unwrap();
    let refused = bench.store.capture(&ask, &CLOSED).unwrap_err();
    assert!(
        matches!(refused, ContinuityError::Unstable(ref text) if text.contains("list the saves again")),
        "{refused}"
    );
    assert!(bench.store.list().is_empty());
}

/// Closed before the copy, impossible to tell by the end of it.
struct UnknownByTheEnd(AtomicUsize);
impl InUseObserver for UnknownByTheEnd {
    fn observe(&self, _: &str, _: &Path) -> InUse {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            InUse::NotDetected
        } else {
            InUse::Unknown
        }
    }
}

#[test]
fn not_being_able_to_tell_at_the_end_of_the_copy_keeps_nothing_unless_asked() {
    let bench = Bench::new();
    let a = bench.file("a.srm", b"data");
    let refused = bench
        .store
        .capture(
            &request("dev", &[&a], 1),
            &UnknownByTheEnd(AtomicUsize::new(0)),
        )
        .unwrap_err();
    assert!(
        matches!(refused, ContinuityError::ClosureUnproven(_)),
        "{refused}"
    );
    assert!(bench.store.list().is_empty());
    let mut ask = request("dev", &[&a], 2);
    ask.allow_unproven_closure = true;
    let kept = bench
        .store
        .capture(&ask, &UnknownByTheEnd(AtomicUsize::new(0)))
        .unwrap();
    assert_eq!(
        kept.manifest().body.boundary,
        CaptureBoundary::StableReadOnly
    );
}

#[test]
fn opening_a_store_to_look_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("typo");
    assert!(matches!(
        SnapshotStore::open_existing(&missing),
        Err(ContinuityError::NotFound(_))
    ));
    assert!(!missing.exists());
    SnapshotStore::open(&missing).unwrap();
    assert!(SnapshotStore::open_existing(&missing).is_ok());
}

#[test]
fn a_planted_link_at_a_state_file_work_name_is_not_followed() {
    // The guarded writer creates its own work file or fails; it never writes
    // through something that is already there.
    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("victim.txt");
    fs::write(&victim, b"do not touch").unwrap();
    let state = dir.path().join("state.json");
    for attempt in 0..3 {
        crate::save_continuity::write_state_file(&state, format!("{{\"n\":{attempt}}}").as_bytes())
            .unwrap();
    }
    assert_eq!(fs::read(&state).unwrap(), b"{\"n\":2}");
    assert_eq!(fs::read(&victim).unwrap(), b"do not touch");
    let leftovers: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(leftovers.len(), 2, "{leftovers:?}");
}

/// Without a kernel watch (network, FUSE, overlay, ZFS storage) a copy
/// taken with the emulator closed is still taken and restorable, but it is
/// never called verified, never preferred, and never the reason another is
/// dropped. Runs on any filesystem; fails on the code before this rule.
#[test]
fn without_a_kernel_watch_a_closed_copy_is_kept_but_never_called_verified() {
    use super::super::store::CopySafety;
    use super::Unwatched;
    let bench = Bench::new();
    let path = bench.file("card.ps2", b"progress");
    let kept = bench
        .store
        .capture(&request("dev", &[&path], 1), &Unwatched(InUse::NotDetected))
        .unwrap();
    let body = &kept.manifest().body;
    assert_eq!(body.boundary, CaptureBoundary::EmulatorClosedObserved);
    assert_eq!(body.copy_safety(), CopySafety::ClosedNotWatched);
    assert!(
        !body.safe_copy(),
        "an unwatched copy is not a verified safe point"
    );
    assert!(!body.kernel_watched());
    assert!(
        CopySafety::ClosedNotWatched
            .label()
            .contains("not guaranteed")
    );
    assert!(
        body.checks
            .iter()
            .any(|c| c.contains("read again after a short pause")),
        "{:?}",
        body.checks
    );
    // The same storage with the kernel watch: verified.
    fs::write(&path, b"more progress").unwrap();
    let watched = bench
        .store
        .capture(&request("dev", &[&path], 2), &CLOSED)
        .unwrap();
    assert_eq!(watched.manifest().body.copy_safety(), CopySafety::Verified);
}

/// Records written before this rule keep their bytes and their id; one whose
/// checks show no kernel watch reads as the weaker kind, one that shows the
/// watch stays verified.
#[test]
fn older_records_are_read_by_what_they_recorded_and_never_rewritten() {
    use super::super::store::{CopySafety, KERNEL_WATCH_CHECK};
    let bench = Bench::new();
    let path = bench.file("a.srm", b"x");
    let kept = bench
        .store
        .capture(&request("dev", &[&path], 1), &CLOSED)
        .unwrap();
    let mut body = kept.manifest().body.clone();
    body.checks.retain(|check| check != KERNEL_WATCH_CHECK);
    body.checks
        .push("every running process could be inspected and none had a save file open".into());
    assert_eq!(body.copy_safety(), CopySafety::ClosedNotWatched);
    body.checks.push(KERNEL_WATCH_CHECK.into());
    assert_eq!(body.copy_safety(), CopySafety::Verified);
}

/// A file that changes during the pause after an unwatched copy is kept,
/// but as not confirmed, never as taken with the emulator closed.
#[test]
fn an_unwatched_file_that_changes_during_the_pause_is_kept_as_unconfirmed() {
    use super::super::store::{CopyGuard, CopySafety};
    struct ChangesLater<'a> {
        path: &'a Path,
        asked: std::cell::Cell<u32>,
    }
    impl CopyGuard for ChangesLater<'_> {
        fn state(&self) -> InUse {
            self.asked.set(self.asked.get() + 1);
            if self.asked.get() == 2 {
                // Asked at the end of the copy: the file changes during the
                // pause that follows.
                let path = self.path.to_path_buf();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    fs::write(path, b"changed later").unwrap();
                });
            }
            InUse::NotDetected
        }
    }
    struct Observer;
    impl InUseObserver for Observer {
        fn observe(&self, _: &str, _: &Path) -> InUse {
            InUse::NotDetected
        }
        fn guard<'a>(&'a self, _: &'a str, path: &'a Path) -> Box<dyn CopyGuard + 'a> {
            Box::new(ChangesLater {
                path,
                asked: std::cell::Cell::new(0),
            })
        }
    }
    let bench = Bench::new();
    let path = bench.file("a.srm", b"first");
    let kept = bench
        .store
        .capture(&request("dev", &[&path], 1), &Observer)
        .unwrap();
    assert_eq!(kept.manifest().body.copy_safety(), CopySafety::Unconfirmed);
}

/// Older records are read as verified by this exact sentence: rewording it
/// would quietly downgrade every snapshot already stored.
#[test]
fn the_kernel_watch_sentence_never_changes() {
    assert_eq!(
        super::super::store::KERNEL_WATCH_CHECK,
        "the kernel confirmed no program had a save file open at the start, and none opened one for writing during the copy"
    );
}

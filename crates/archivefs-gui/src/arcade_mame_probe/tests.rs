use super::*;

/// Writes a script to run, from a process of its own. If this process wrote
/// it, a process another test starts at that moment would hold a copy of the
/// writable descriptor until it execs, and running the script meanwhile fails
/// with "Text file busy" (ETXTBSY, issue #479).
pub(crate) fn write_script(path: &Path, body: &str) {
    let mut writer = std::process::Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut writer.stdin.take().unwrap(), body.as_bytes()).unwrap();
    assert!(writer.wait().unwrap().success());
}

/// A stand-in for MAME (never the real program): answers `-listxml` with the
/// given machine body and `-verifyroms` with the given text.
pub(crate) fn fake(
    dir: &Path,
    name: &str,
    machine_inner: &str,
    mach_attrs: &str,
    verify: &str,
) -> PathBuf {
    let path = dir.join(name);
    write_script(
        &path,
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n*-listxml*) cat <<'XML'\n<mame><machine name=\"gam\" {mach_attrs}><driver status=\"good\" emulation=\"good\"/>{machine_inner}</machine></mame>\nXML\n;;\n*-verifyroms*) cat <<'V'\n{verify}\nV\n;;\nesac\n"
        ),
    );
    path
}

pub(crate) fn set_dir(root: &Path) -> PathBuf {
    let dir = root.join("arcade").join("gam");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Waits (bounded) for the background probe to finish.
pub(crate) fn settle(executable: &Path, dir: &Path, extras: &[PathBuf]) -> Arc<ArcadeSetProbe> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(Lookup::Done(probe)) = lookup_with(executable, dir, extras, &[]) {
            return probe;
        }
        assert!(Instant::now() < deadline, "probe never finished");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn plan_with_mame() -> LaunchPlan {
    use archivefs_core::launch::{CandidatePreference, FirmwareReadiness, LaunchCandidate};
    LaunchPlan {
        platform_id: Some("Arcade".into()),
        game_key: Some("gam".into()),
        summary: Default::default(),
        candidates: vec![LaunchCandidate {
            target: LaunchTarget::Standalone {
                adapter_id: "mame",
                profile_id: "mame".into(),
                profile_path: None,
            },
            content: archivefs_core::launch::LaunchContentRef {
                kind: None,
                container: None,
                resolved_path: None,
                requires_mount: false,
                provenance: String::new(),
            },
            firmware: FirmwareReadiness::NotRequired,
            blockers: Vec::new(),
            warnings: Vec::new(),
            readiness: LaunchReadiness::Ready,
            preference: CandidatePreference::Undetermined,
        }],
        media_topology: None,
    }
}

#[test]
fn first_lookup_is_checking_off_thread_and_then_resolves_to_ready() {
    let root = tempfile::tempdir().unwrap();
    // A slow stand-in proves the first call returns immediately.
    let exe = root.path().join("slow");
    write_script(
        &exe,
        "#!/bin/sh\nsleep 1\ncase \"$*\" in *-listxml*) echo '<mame><machine name=\"gam\"><driver status=\"good\" emulation=\"good\"/></machine></mame>';; *) echo 'romset gam is good';; esac\n",
    );
    let dir = set_dir(root.path());
    let started = Instant::now();
    let first = lookup_with(&exe, &dir, &[], &[]).unwrap();
    assert!(matches!(first, Lookup::Checking));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "UI thread blocked"
    );
    // One in-flight probe per key: a second call is also just Checking.
    assert!(matches!(
        lookup_with(&exe, &dir, &[], &[]).unwrap(),
        Lookup::Checking
    ));
    let probe = settle(&exe, &dir, &[]);
    assert_eq!(probe.verdict.readiness, ArcadeReadiness::Ready);
    assert_eq!(probe.resolution.as_ref().unwrap().state, SetState::Complete);
}

#[test]
fn imperfect_set_gets_a_named_warning_on_the_mame_candidate() {
    let root = tempfile::tempdir().unwrap();
    let exe = fake(
        root.path(),
        "m2",
        "<feature type=\"sound\" status=\"imperfect\"/>",
        "",
        "romset gam is good",
    );
    let probe = settle(&exe, &set_dir(root.path()), &[]);
    let mut plan = plan_with_mame();
    apply_verdict(&mut plan, &probe, None);
    assert_eq!(
        plan.candidates[0].readiness,
        LaunchReadiness::ReadyWithWarnings
    );
    assert!(plan.candidates[0].warnings[0].detail.contains("sound"));
}

#[test]
fn a_complete_set_with_unfinished_emulation_can_be_played_with_a_warning() {
    let root = tempfile::tempdir().unwrap();
    let exe = root.path().join("early");
    write_script(
        &exe,
        "#!/bin/sh\ncase \"$*\" in *-listxml*) echo '<mame><machine name=\"gam\"><driver status=\"preliminary\" emulation=\"preliminary\"/></machine></mame>';; *) echo 'romset gam is good';; esac\n",
    );
    let probe = settle(&exe, &set_dir(root.path()), &[]);
    let mut plan = plan_with_mame();
    apply_verdict(&mut plan, &probe, None);
    assert!(plan.candidates[0].blockers.is_empty());
    assert_eq!(
        plan.candidates[0].readiness,
        LaunchReadiness::ReadyWithWarnings
    );
    assert!(
        plan.candidates[0].warnings[0]
            .detail
            .contains("not fully working")
    );
}

#[test]
fn a_game_this_mame_does_not_know_is_refused_as_that_and_not_as_incomplete() {
    let root = tempfile::tempdir().unwrap();
    let exe = root.path().join("older");
    write_script(
        &exe,
        "#!/bin/sh\necho \"No matching systems found for 'gam'\"\nexit 5\n",
    );
    let probe = settle(&exe, &set_dir(root.path()), &[]);
    let mut plan = plan_with_mame();
    apply_verdict(&mut plan, &probe, None);
    let blocker = &plan.candidates[0].blockers[0];
    assert_eq!(blocker.kind, LaunchBlockerKind::MameSetUnknown);
    assert!(blocker.detail.contains("newer MAME"), "{}", blocker.detail);
}

#[test]
fn blocked_set_yields_an_exact_blocker_and_an_incomplete_resolution() {
    let root = tempfile::tempdir().unwrap();
    let exe = fake(
        root.path(),
        "m3",
        "",
        "",
        "romset gam is bad\ngam         : x.bin (10 bytes) - NOT FOUND (neogeo)",
    );
    let probe = settle(&exe, &set_dir(root.path()), &[]);
    assert_eq!(
        probe.resolution.as_ref().unwrap().state,
        SetState::Incomplete
    );
    let blocker = blocker_for(&probe);
    assert_eq!(blocker.kind, LaunchBlockerKind::MameDependencyBlocked);
    assert!(blocker.detail.contains("neogeo"));
}

#[test]
fn fruit_and_video_with_the_same_mame_data_get_the_same_readiness() {
    let root = tempfile::tempdir().unwrap();
    let video = fake(
        root.path(),
        "v",
        "<control type=\"joy\"/>",
        "",
        "romset gam is good",
    );
    let fruit = fake(
        root.path(),
        "f",
        "<control type=\"gambling\"/>",
        "ismechanical=\"yes\"",
        "romset gam is good",
    );
    let dir = set_dir(root.path());
    let v = settle(&video, &dir, &[]);
    let f = settle(&fruit, &dir, &[]);
    assert_eq!(
        v.resolution.as_ref().map(|r| r.state.clone()),
        f.resolution.as_ref().map(|r| r.state.clone())
    );
    assert_ne!(f.verdict.readiness, ArcadeReadiness::Blocked);
    assert!(
        f.verdict
            .warnings
            .iter()
            .any(|w| w.contains("gambling/AWP"))
    );
}

#[test]
fn files_unsafe_names_and_non_set_paths_are_never_probed() {
    let root = tempfile::tempdir().unwrap();
    // A stand-in that records every call: it must never run.
    let log = root.path().join("calls");
    let exe = root.path().join("spy");
    write_script(&exe, &format!("#!/bin/sh\necho x >> {}\n", log.display()));
    // Only folders and ZIPs are sets; which ZIPs are arcade ones is the
    // caller's gate (see `is_arcade_set_path`).
    let file = root.path().join("gam.sfc");
    std::fs::write(&file, b"z").unwrap();
    assert!(lookup_with(&exe, &file, &[], &[]).is_none());
    let odd = root.path().join("arcade").join("a b");
    std::fs::create_dir_all(&odd).unwrap();
    assert!(lookup_with(&exe, &odd, &[], &[]).is_none());
    assert!(lookup_with(&exe, &root.path().join("missing"), &[], &[]).is_none());
    std::thread::sleep(Duration::from_millis(200));
    assert!(!log.exists(), "MAME must not run for non-set paths");
}

#[test]
fn timeouts_and_spawn_failures_are_not_cached_as_answers() {
    let root = tempfile::tempdir().unwrap();
    let dir = set_dir(root.path());
    let missing = root.path().join("no-such-mame");
    let probe = settle(&missing, &dir, &[]);
    // A program that cannot be started: no answer, and its own reason.
    assert_eq!(
        probe.verdict.block_reason,
        Some(ArcadeBlockReason::MameCouldNotRun)
    );
    let state = manager().state.lock().unwrap();
    let id: Id = (missing.clone(), dir.clone(), Vec::new());
    assert!(
        !state.done.contains_key(&id),
        "failure was cached as an answer"
    );
    assert!(
        state.failed.contains_key(&id),
        "failure is tracked for back-off only"
    );
}

/// Makes the failure of `exe` on `dir` look old and repeated, as after a
/// minute of failing checks: its back-off is then at its longest.
fn age_failure(exe: &Path, dir: &Path) {
    let id: Id = (exe.to_path_buf(), dir.to_path_buf(), Vec::new());
    let mut state = manager().state.lock().unwrap();
    let failure = state.failed.get_mut(&id).expect("the failure is tracked");
    failure.at = Instant::now() - Duration::from_secs(6);
    failure.attempts = 8;
}

/// A look that must be answered by `executable` itself within a couple of
/// seconds, not after the back-off that follows a failure.
fn answered_soon(executable: &Path, dir: &Path) -> Arc<ArcadeSetProbe> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(Lookup::Done(probe)) = lookup_with(executable, dir, &[], &[])
            && probe.verdict.readiness == ArcadeReadiness::Ready
        {
            return probe;
        }
        assert!(
            Instant::now() < deadline,
            "still the old failure, the new MAME was not tried"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A set that changes under a held answer must lead to a new check by itself:
/// the answer is dropped and the drawn launch input is told (it is rebuilt when
/// the count moves), so the card never stays on "could not build a request".
#[test]
fn a_changed_set_drops_its_answer_tells_the_card_and_is_checked_again() {
    let root = tempfile::tempdir().unwrap();
    let zip = zip_set(root.path());
    let exe = fake(root.path(), "mame", "", "", GOOD);
    let first = settle(&exe, &zip, &[]);
    let before = answers_dropped();
    std::fs::write(&zip, b"an exchanged set, longer").unwrap();
    std::thread::sleep(REVALIDATE_EVERY + Duration::from_millis(100));
    // The window thread is given the held answer, a worker finds it out of
    // date and drops it (the count is shared with other tests, so it only
    // proves it moved), and the next looks ask MAME again by themselves.
    let deadline = Instant::now() + Duration::from_secs(20);
    let second = loop {
        if let Some(Lookup::Done(probe)) = lookup_with(&exe, &zip, &[], &[])
            && !Arc::ptr_eq(&first, &probe)
        {
            break probe;
        }
        assert!(
            Instant::now() < deadline,
            "the changed set never led to a new check"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(answers_dropped() > before, "the drop was not counted");
    drop(second);
}

#[test]
fn a_program_that_could_not_run_is_tried_again_at_once_when_it_is_replaced() {
    let root = tempfile::tempdir().unwrap();
    let dir = set_dir(root.path());
    // Nothing at the path: MAME could not be started.
    let exe = root.path().join("mame");
    let probe = settle(&exe, &dir, &[]);
    assert_eq!(
        probe.verdict.block_reason,
        Some(ArcadeBlockReason::MameCouldNotRun)
    );
    // The same path now holds a working MAME (installed, or a launcher fixed).
    age_failure(&exe, &dir);
    fake(root.path(), "mame", "", "", GOOD);
    answered_soon(&exe, &dir);
}

#[test]
fn a_program_that_ran_and_said_nothing_is_tried_again_at_once_when_it_is_updated() {
    let root = tempfile::tempdir().unwrap();
    let dir = set_dir(root.path());
    let exe = root.path().join("mame");
    write_script(&exe, "#!/bin/sh\nexit 3\n");
    let probe = settle(&exe, &dir, &[]);
    assert!(
        probe
            .verdict
            .block_reason
            .is_some_and(ArcadeBlockReason::is_no_answer),
        "{:?}",
        probe.verdict.block_reason
    );
    age_failure(&exe, &dir);
    fake(root.path(), "mame", "", "", GOOD);
    answered_soon(&exe, &dir);
}

#[test]
fn a_replaced_program_is_not_asked_again_inside_the_minimum_gap() {
    let root = tempfile::tempdir().unwrap();
    let dir = set_dir(root.path());
    let exe = root.path().join("mame");
    settle(&exe, &dir, &[]);
    // A launcher that rewrites itself: changed, but only just failed.
    fake(root.path(), "mame", "", "", GOOD);
    for _ in 0..20 {
        match lookup_with(&exe, &dir, &[], &[]) {
            Some(Lookup::Done(probe)) => assert_ne!(
                probe.verdict.readiness,
                ArcadeReadiness::Ready,
                "asked again inside the minimum gap"
            ),
            _ => panic!("the failure should still be held"),
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_different_program_path_is_not_held_back_by_the_failure_of_the_old_one() {
    let root = tempfile::tempdir().unwrap();
    let dir = set_dir(root.path());
    let broken = root.path().join("no-such-mame");
    settle(&broken, &dir, &[]);
    let working = fake(root.path(), "mame", "", "", GOOD);
    answered_soon(&working, &dir);
}

#[test]
fn cache_refreshes_when_rom_files_the_parent_or_an_extra_path_change() {
    let root = tempfile::tempdir().unwrap();
    let exe = fake(root.path(), "m", "", "", "romset gam is good");
    let dir = set_dir(root.path());
    let bios = root.path().join("bios");
    std::fs::create_dir(&bios).unwrap();
    let extras = [std::fs::canonicalize(&bios).unwrap()];
    let id: Id = (exe.clone(), dir.clone(), extras.to_vec());
    let first = settle(&exe, &dir, &extras);
    let revalidate = |key_changes: Box<dyn Fn()>| {
        key_changes();
        // Force re-validation now rather than waiting for the interval.
        manager()
            .state
            .lock()
            .unwrap()
            .done
            .get_mut(&id)
            .unwrap()
            .validated = Instant::now() - Duration::from_secs(10);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(Lookup::Done(p)) = lookup_with(&exe, &dir, &extras, &[])
                && !Arc::ptr_eq(&p, &first)
            {
                return p;
            }
            assert!(Instant::now() < deadline, "no refresh after change");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    // Unchanged: still the same cached answer.
    manager()
        .state
        .lock()
        .unwrap()
        .done
        .get_mut(&id)
        .unwrap()
        .validated = Instant::now() - Duration::from_secs(10);
    match lookup_with(&exe, &dir, &extras, &[]).unwrap() {
        Lookup::Done(p) => assert!(Arc::ptr_eq(&p, &first)),
        Lookup::Checking => panic!("unchanged folders must not re-probe"),
    }
    let dir2 = dir.clone();
    let after_rom = revalidate(Box::new(move || {
        std::thread::sleep(Duration::from_millis(40));
        std::fs::write(dir2.join("rom.bin"), b"x").unwrap();
    }));
    let bios2 = bios.clone();
    let first_after_rom = after_rom.clone();
    let _ = first_after_rom;
    // Parent folder change (a sibling set appears).
    let parent_new = dir.parent().unwrap().join("sibling");
    std::thread::sleep(Duration::from_millis(40));
    let id2 = id.clone();
    manager()
        .state
        .lock()
        .unwrap()
        .done
        .get_mut(&id2)
        .unwrap()
        .validated = Instant::now() - Duration::from_secs(10);
    std::fs::create_dir(&parent_new).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(Lookup::Done(p)) = lookup_with(&exe, &dir, &extras, &[])
            && !Arc::ptr_eq(&p, &after_rom)
        {
            break;
        }
        assert!(Instant::now() < deadline, "no refresh after parent change");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Extra rompath change.
    let current = settle(&exe, &dir, &extras);
    std::thread::sleep(Duration::from_millis(40));
    manager()
        .state
        .lock()
        .unwrap()
        .done
        .get_mut(&id)
        .unwrap()
        .validated = Instant::now() - Duration::from_secs(10);
    std::fs::write(bios2.join("neogeo.zip"), b"x").unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(Lookup::Done(p)) = lookup_with(&exe, &dir, &extras, &[])
            && !Arc::ptr_eq(&p, &current)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no refresh after extra path change"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn explicit_recheck_forgets_the_cached_answer() {
    let root = tempfile::tempdir().unwrap();
    let exe = fake(root.path(), "m", "", "", "romset gam is good");
    let dir = set_dir(root.path());
    let first = settle(&exe, &dir, &[]);
    invalidate_path(&dir);
    assert!(matches!(
        lookup_with(&exe, &dir, &[], &[]).unwrap(),
        Lookup::Checking
    ));
    let second = settle(&exe, &dir, &[]);
    assert!(!Arc::ptr_eq(&first, &second));
}

#[test]
fn worker_threads_wait_for_the_same_cached_answer() {
    let root = tempfile::tempdir().unwrap();
    let exe = fake(root.path(), "m", "", "", "romset gam is good");
    let dir = set_dir(root.path());
    let cancel = AtomicBool::new(false);
    let result = with_blocking(&cancel, || lookup_with(&exe, &dir, &[], &[]));
    let Some(Lookup::Done(probe)) = result else {
        panic!("blocking lookup must return the answer");
    };
    assert_eq!(probe.verdict.readiness, ArcadeReadiness::Ready);
    // The UI-thread lookup now hits the same cache.
    assert!(matches!(
        lookup_with(&exe, &dir, &[], &[]).unwrap(),
        Lookup::Done(_)
    ));
}

#[test]
fn invalid_extra_rompath_lines_become_visible_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let ok = dir.path().join("bios");
    std::fs::create_dir(&ok).unwrap();
    let (good, diagnostics) =
        split_extra_rompaths(&[ok, PathBuf::from("relative"), dir.path().join("nope")]);
    assert_eq!(good.len(), 1);
    assert_eq!(diagnostics.len(), 2);
    assert!(
        diagnostics
            .iter()
            .all(|d| d.starts_with("ignored extra ROM path"))
    );
    let probe = ArcadeSetProbe {
        set: "gam".into(),
        resolution: Some(plan_resolution()),
        verdict: archivefs_core::arcade_mame_routing::evaluate_arcade_set(
            "gam",
            None,
            &archivefs_core::arcade_mame_routing::parse_verify_output("", "gam"),
            false,
        ),
        condition: ArcadeSetCondition::NeedsOtherMame,
        extra_rompaths: Vec::new(),
        extra_diagnostics: diagnostics,
        bios_evidence: None,
    };
    assert!(
        blocker_for(&probe)
            .detail
            .contains("ignored extra ROM path")
    );
}

fn plan_resolution() -> SetResolution {
    SetResolution {
        identity: SetIdentity {
            source_id: "t".into(),
            game_name: "gam".into(),
        },
        archive_path: "/x".into(),
        state: SetState::Incomplete,
        members_required: Vec::new(),
        members_verified: Vec::new(),
        members_bad: Vec::new(),
        members_optional: Vec::new(),
        members_borrowed: Vec::new(),
        disks_required: Vec::new(),
        disks_identity_matched: Vec::new(),
        disks_parent_required: Vec::new(),
        dependencies: SetDependencyReport {
            state: DependencyState::NotApplicable,
            requirements: Vec::new(),
        },
    }
}

#[test]
fn peek_never_starts_a_probe() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("calls");
    let exe = root.path().join("spy");
    write_script(&exe, &format!("#!/bin/sh\necho x >> {}\n", log.display()));
    let dir = set_dir(root.path());
    let (extras, diagnostics) = (Vec::new(), Vec::new());
    assert!(lookup_inner(&exe, &dir, &extras, &diagnostics, false).is_none());
    std::thread::sleep(Duration::from_millis(200));
    assert!(!log.exists(), "peek must not run MAME");
}

#[test]
fn a_set_blocked_by_its_bios_setting_is_checked_again_once_corrected() {
    let root = tempfile::tempdir().unwrap();
    let ini = root.path().join("ini");
    std::fs::create_dir(&ini).unwrap();
    std::fs::write(ini.join("gam.ini"), "bios us\n").unwrap();
    // A stand-in for MAME: its settings name `ini` as the only ini folder,
    // and verify reports only a file of the non-default BIOS version missing.
    let bios = r#"<biosset name="euro"/><biosset name="us"/><rom name="sp-s2.sp1" bios="euro" size="131072"/><rom name="sp-u2.sp1" bios="us" size="131072"/>"#;
    let exe = root.path().join("m");
    write_script(
        &exe,
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n*-showconfig*) printf 'readconfig 1\\ninipath {}\\nbios \\n' ;;\n*-listxml*) cat <<'XML'\n<mame><machine name=\"gam\" romof=\"neogeo\"><driver status=\"good\" emulation=\"good\"/>{bios}</machine></mame>\nXML\n;;\n*-verifyroms*) cat <<'V'\ngam         : sp-u2.sp1 (131072 bytes) - NOT FOUND (neogeo)\nromset gam [neogeo] is bad\nV\n;;\nesac\n",
            ini.display()
        ),
    );
    let dir = set_dir(root.path());
    let id: Id = (exe.clone(), dir.clone(), Vec::new());
    let first = settle(&exe, &dir, &[]);
    assert_eq!(first.verdict.readiness, ArcadeReadiness::Blocked);
    assert!(first.bios_evidence.is_some());
    // The user puts the default back; force the next re-validation now.
    std::fs::write(ini.join("gam.ini"), "bios euro\n").unwrap();
    manager()
        .state
        .lock()
        .unwrap()
        .done
        .get_mut(&id)
        .unwrap()
        .validated = Instant::now() - Duration::from_secs(10);
    let deadline = Instant::now() + Duration::from_secs(20);
    let again = loop {
        if let Some(Lookup::Done(p)) = lookup_with(&exe, &dir, &[], &[])
            && !Arc::ptr_eq(&p, &first)
        {
            break p;
        }
        assert!(Instant::now() < deadline, "no fresh check after the change");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(again.verdict.readiness, ArcadeReadiness::ReadyWithWarning);
    assert!(
        again
            .verdict
            .warnings
            .iter()
            .any(|n| n.contains("only files for other BIOS versions are missing")),
        "{:?}",
        again.verdict.warnings
    );
    assert!(again.bios_evidence.is_some());
}

pub(crate) fn zip_set(root: &Path) -> PathBuf {
    let collection = root.join("arcade");
    std::fs::create_dir_all(&collection).unwrap();
    let zip = collection.join("gam.zip");
    std::fs::write(&zip, b"set").unwrap();
    zip
}

const GOOD: &str = "romset gam is good";

#[test]
fn a_zip_set_is_judged_by_mame_and_a_disagreement_with_the_catalogue_is_said() {
    let root = tempfile::tempdir().unwrap();
    let zip = zip_set(root.path());
    let exe = fake(
        root.path(),
        "mame",
        "",
        "",
        "gam         : 51xx.bin (1024 bytes) - NOT FOUND (namco51)\nromset gam is bad",
    );
    let probe = settle(&exe, &zip, &[]);
    assert_eq!(probe.set, "gam");
    let mut plan = plan_with_mame();
    apply_verdict(&mut plan, &probe, Some(SetState::Complete));
    assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
    let detail = &plan.candidates[0].blockers[0].detail;
    assert!(
        detail.contains("parent or device set namco51") && detail.contains("51xx.bin"),
        "{detail}"
    );
    assert!(
        detail.contains("identifies this set as complete"),
        "{detail}"
    );

    let exe = fake(root.path(), "mame2", "", "", GOOD);
    let probe = settle(&exe, &zip, &[]);
    let mut plan = plan_with_mame();
    apply_verdict(&mut plan, &probe, Some(SetState::Incomplete));
    assert_eq!(
        plan.candidates[0].readiness,
        LaunchReadiness::ReadyWithWarnings
    );
    assert!(plan.candidates[0].warnings[0].detail.contains("incomplete"));
}

#[test]
fn a_new_mame_or_a_removed_bios_set_discards_a_successful_answer() {
    let root = tempfile::tempdir().unwrap();
    let zip = zip_set(root.path());
    let bios = root.path().join("arcade").join("thebios.zip");
    std::fs::write(&bios, b"bios").unwrap();
    let program = fake(root.path(), "real-mame", "", "romof=\"thebios\"", GOOD);
    // The configured program is a launcher for it, as `~/.local/bin/mame` is.
    let launcher = root.path().join("launcher");
    write_script(
        &launcher,
        &format!("#!/bin/sh\nexec \"{}\" \"$@\"\n", program.display()),
    );
    let ready = |probe: &ArcadeSetProbe| probe.verdict.readiness == ArcadeReadiness::Ready;
    assert!(ready(&settle(&launcher, &zip, &[])));
    // The window thread hands back the held answer while a worker checks it
    // is still current, so a changed one shows up on a later look.
    let later = |exe: &Path, want_ready: bool| {
        std::thread::sleep(REVALIDATE_EVERY + Duration::from_millis(100));
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let probe = settle(exe, &zip, &[]);
            if ready(&probe) == want_ready || Instant::now() > until {
                return probe;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };

    fake(
        root.path(),
        "real-mame",
        "",
        "romof=\"thebios\"",
        "gam : new.bin (16 bytes) - NOT FOUND\nromset gam is bad",
    );
    assert!(
        !ready(&later(&launcher, false)),
        "the upgrade went unnoticed"
    );

    fake(root.path(), "real-mame", "", "romof=\"thebios\"", GOOD);
    assert!(ready(&later(&launcher, true)));
    let before = fingerprint(&launcher, &zip, &[], &["thebios".into()]);
    std::fs::write(&bios, b"other bios").unwrap();
    assert!(before != fingerprint(&launcher, &zip, &[], &["thebios".into()]));
}

/// What a restart does to the in-memory answers.
pub(super) fn forget_session(set_path: &Path) {
    let mut state = manager().state.lock().unwrap();
    state.done.retain(|id, _| id.1 != set_path);
    state.failed.retain(|id, _| id.1 != set_path);
}

#[test]
fn a_successful_answer_survives_a_restart_until_something_it_rested_on_changes() {
    let root = tempfile::tempdir().unwrap();
    let zip = zip_set(root.path());
    saved::TEST_FILE.with(|f| *f.borrow_mut() = Some(root.path().join("saved.json")));
    let calls = root.path().join("calls");
    let exe = root.path().join("counting");
    let program = fake(root.path(), "real", "", "", GOOD);
    write_script(
        &exe,
        &format!(
            "#!/bin/sh\necho x >> {}\nexec \"{}\" \"$@\"\n",
            calls.display(),
            program.display()
        ),
    );
    let runs = || std::fs::read_to_string(&calls).map_or(0, |t| t.lines().count());
    let restart = || {
        forget_session(&zip);
        settle(&exe, &zip, &[])
    };
    let first = settle(&exe, &zip, &[]);
    assert_eq!(first.verdict.readiness, ArcadeReadiness::Ready);
    let once = runs();
    assert!(once > 0);

    assert_eq!(restart().verdict.readiness, ArcadeReadiness::Ready);
    assert_eq!(runs(), once, "MAME ran again for an unchanged set");

    std::fs::write(&zip, b"replaced").unwrap();
    restart();
    let after_change = runs();
    assert!(after_change > once, "a replaced set was not checked again");

    fake(root.path(), "real", "", "", GOOD);
    restart();
    assert!(runs() > after_change, "a new MAME was not noticed");

    let before_recheck = runs();
    invalidate_path(&zip);
    settle(&exe, &zip, &[]);
    assert!(runs() > before_recheck, "recheck used the saved answer");
    saved::TEST_FILE.with(|f| *f.borrow_mut() = None);
}

#[test]
fn a_flatpak_launcher_is_followed_to_the_deployed_commit() {
    let root = tempfile::tempdir().unwrap();
    let branch = root.path().join("app/org.mamedev.MAME/current");
    for commit in ["aaa", "bbb"] {
        std::fs::create_dir_all(branch.join(commit)).unwrap();
    }
    let active = branch.join("active");
    std::os::unix::fs::symlink("aaa", &active).unwrap();
    // As `flatpak` exports it.
    let launcher = root.path().join("org.mamedev.MAME");
    write_script(
        &launcher,
        "#!/bin/sh\nexec /usr/bin/flatpak run --branch=stable --command=mame org.mamedev.MAME \"$@\"\n",
    );
    let roots = [root.path().to_path_buf()];
    let first = flatpak_deployments(&launcher, &roots);
    assert_eq!(first.len(), 1);
    std::fs::remove_file(&active).unwrap();
    std::os::unix::fs::symlink("bbb", &active).unwrap();
    assert_ne!(flatpak_deployments(&launcher, &roots), first);
    let native = fake(root.path(), "mame", "", "", GOOD);
    assert!(flatpak_deployments(&native, &roots).is_empty());
}

#[test]
fn a_bios_rewritten_in_an_extra_rom_path_discards_the_answer() {
    let root = tempfile::tempdir().unwrap();
    let (games, bios) = (root.path().join("games"), root.path().join("bios"));
    std::fs::create_dir_all(&games).unwrap();
    std::fs::create_dir_all(bios.join("loose")).unwrap();
    let set = games.join("game.zip");
    std::fs::write(&set, b"set").unwrap();
    std::fs::write(bios.join("neogeo.zip"), b"good").unwrap();
    std::fs::write(bios.join("loose/a.bin"), b"good").unwrap();
    let extras = vec![bios.clone()];
    let names = vec!["neogeo".to_string(), "loose".to_string()];
    let take = || fingerprint(&set, &set, &extras, &names);

    for dependency in ["neogeo.zip", "loose/a.bin"] {
        let before = take();
        std::fs::write(bios.join(dependency), b"no longer the right bytes").unwrap();
        assert!(before != take(), "{dependency}");
    }
}

#[test]
fn a_file_name_never_answers_for_a_differently_catalogued_set() {
    let root = tempfile::tempdir().unwrap();
    let renamed = root.path().join("pacman.zip");
    std::fs::write(&renamed, b"galaga").unwrap();
    let blocker = renamed_set(&renamed, Some("galaga")).expect("refused");
    assert!(blocker.detail.contains("pacman") && blocker.detail.contains("galaga"));
    assert_eq!(renamed_set(&renamed, Some("pacman")), None);
    // Nothing catalogued: MAME's own content check is the only answer.
    assert_eq!(renamed_set(&renamed, None), None);
}

/// The answer the card and the Launch page get from a finished probe, built
/// the way `run_job` builds it.
fn answer_from(
    exe: &Path,
    dir: &Path,
    probe: archivefs_core::arcade_mame_routing::ArcadeProbe,
) -> ArcadeSetProbe {
    let job = Job {
        id: (exe.to_path_buf(), dir.to_path_buf(), Vec::new()),
        set: "gam".into(),
        executable: exe.to_path_buf(),
        diagnostics: Vec::new(),
        saved: None,
        places: correction::places(),
    };
    answer(&job, probe.verdict)
}

#[test]
fn a_check_that_did_not_finish_is_never_worded_as_mame_refusing_the_game() {
    let root = tempfile::tempdir().unwrap();
    let dir = set_dir(root.path());
    let never_cancelled = AtomicBool::new(false);
    let cancelled = AtomicBool::new(true);

    // Too slow: a MAME that outlasts the limit.
    let slow = root.path().join("slow");
    write_script(&slow, "#!/bin/sh\nsleep 5\n");
    let timed_out = probe_arcade_set(
        &slow,
        "gam",
        &dir,
        &[],
        Duration::from_millis(300),
        &never_cancelled,
    );
    // Stopped by the player.
    let good = fake(root.path(), "good", "", "", GOOD);
    let stopped = probe_arcade_set(&good, "gam", &dir, &[], PROBE_TIMEOUT, &cancelled);
    // Could not be run at all.
    let missing = root.path().join("no-such-mame");
    let not_run = probe_arcade_set(&missing, "gam", &dir, &[], PROBE_TIMEOUT, &never_cancelled);

    // Could not be run at all: its own reason and cure (Emulator Setup).
    let probe = answer_from(&missing, &dir, not_run);
    assert_eq!(
        probe.verdict.block_reason,
        Some(ArcadeBlockReason::MameCouldNotRun)
    );
    assert_eq!(blocker_for(&probe).kind, LaunchBlockerKind::MameCouldNotRun);
    for (exe, probe, what) in [(&slow, timed_out, "timeout"), (&good, stopped, "cancel")] {
        let probe = answer_from(exe, &dir, probe);
        assert_eq!(
            probe.verdict.block_reason,
            Some(ArcadeBlockReason::CheckFailed),
            "{what}"
        );
        // Even where the catalogue calls the set complete.
        let mut plan = plan_with_mame();
        apply_verdict(&mut plan, &probe, Some(SetState::Complete));
        let candidate = &plan.candidates[0];
        assert_eq!(candidate.readiness, LaunchReadiness::Blocked, "{what}");
        let blocker = &candidate.blockers[0];
        assert_eq!(
            blocker.kind,
            LaunchBlockerKind::MameCheckDidNotFinish,
            "{what}"
        );
        assert!(
            !blocker.detail.contains("cannot start it"),
            "{what}: {}",
            blocker.detail
        );
        assert_eq!(
            blocker_for(&probe).kind,
            LaunchBlockerKind::MameCheckDidNotFinish
        );
    }
}

#[test]
fn a_real_refusal_from_mame_still_says_mame_cannot_start_the_game() {
    let root = tempfile::tempdir().unwrap();
    let dir = set_dir(root.path());
    let exe = fake(
        root.path(),
        "refuses",
        "",
        "",
        "gam         : x.bin (10 bytes) - NOT FOUND\nromset gam is bad",
    );
    let probe = settle(&exe, &dir, &[]);
    let mut plan = plan_with_mame();
    apply_verdict(&mut plan, &probe, Some(SetState::Complete));
    let blocker = &plan.candidates[0].blockers[0];
    assert_ne!(blocker.kind, LaunchBlockerKind::MameCheckDidNotFinish);
    assert!(
        blocker.detail.contains("cannot start it as it is"),
        "{}",
        blocker.detail
    );
}

#[test]
fn a_check_that_did_not_finish_is_not_saved_and_try_again_recovers() {
    let root = tempfile::tempdir().unwrap();
    let dir = set_dir(root.path());
    let saved_file = root.path().join("saved.json");
    saved::TEST_FILE.with(|f| *f.borrow_mut() = Some(saved_file.clone()));
    // First the program is missing: the check cannot run.
    let exe = root.path().join("mame-later");
    let first = settle(&exe, &dir, &[]);
    assert!(
        first
            .verdict
            .block_reason
            .is_some_and(ArcadeBlockReason::is_no_answer)
    );
    // Nothing was written down as an answer, so a restart asks again.
    assert!(
        saved::find(&saved_file, &exe, &dir, &[]).is_none(),
        "a check that did not finish was saved"
    );
    // The program now works. Within the back-off the failure is still shown...
    fake(root.path(), "mame-later", "", "", GOOD);
    assert!(matches!(
        lookup_with(&exe, &dir, &[], &[]),
        Some(Lookup::Done(ref p))
            if p.verdict.block_reason.is_some_and(ArcadeBlockReason::is_no_answer)
    ));
    // ... and "Check again" (the explicit recheck) clears it at once.
    invalidate_path(&dir);
    let second = settle(&exe, &dir, &[]);
    assert_eq!(second.verdict.readiness, ArcadeReadiness::Ready);
    saved::TEST_FILE.with(|f| *f.borrow_mut() = None);
}

#[test]
fn an_unfinished_check_leaves_the_set_state_not_known_never_incomplete() {
    let root = tempfile::tempdir().unwrap();
    let dir = set_dir(root.path());
    let missing = root.path().join("no-such-mame");
    let stopped = AtomicBool::new(true);
    let good = fake(root.path(), "good", "", "", GOOD);
    for probe in [
        probe_arcade_set(
            &missing,
            "gam",
            &dir,
            &[],
            PROBE_TIMEOUT,
            &AtomicBool::new(false),
        ),
        probe_arcade_set(&good, "gam", &dir, &[], PROBE_TIMEOUT, &stopped),
    ] {
        let probe = answer_from(&good, &dir, probe);
        assert!(probe.resolution.is_none());
    }
    // A real answer still carries a state.
    let real = settle(&good, &dir, &[]);
    assert_eq!(real.resolution.as_ref().unwrap().state, SetState::Complete);
}

#[test]
fn a_second_lookup_joins_the_running_check_and_closing_stops_it() {
    let root = tempfile::tempdir().unwrap();
    let dir = set_dir(root.path());
    let calls = root.path().join("calls");
    let slow = root.path().join("slow");
    write_script(
        &slow,
        &format!("#!/bin/sh\necho x >> {}\nsleep 20\n", calls.display()),
    );
    // The first lookup starts the check; the second (Play pressed again) finds
    // it running and does not start another.
    assert!(matches!(
        lookup_with(&slow, &dir, &[], &[]),
        Some(Lookup::Checking)
    ));
    assert!(matches!(
        lookup_with(&slow, &dir, &[], &[]),
        Some(Lookup::Checking)
    ));
    // Only two checks run at a time: it starts once those of the tests beside
    // this one leave it a place.
    let deadline = Instant::now() + Duration::from_secs(60);
    // The file is there a moment before its line is.
    let said = || std::fs::read_to_string(&calls).unwrap_or_default();
    while !said().contains('\n') && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let started = said();
    assert_eq!(started.lines().count(), 1, "a second check was started");
    // Closing EmuWiz stops it, and leaves no answer behind. Only this test's
    // own check is stopped (as `cancel_all` stops every one, through the same
    // code): a test running beside this one has checks of its own that closing
    // the whole program would end (the blocking lookup of
    // worker_threads_wait_for_the_same_cached_answer returned "checking").
    let id: Id = (slow.clone(), dir.clone(), Vec::new());
    cancel_where(|other| *other == id);
    let state = manager().state.lock().unwrap();
    assert!(!state.inflight.contains_key(&id), "check still running");
    assert!(!state.done.contains_key(&id) && !state.failed.contains_key(&id));
}

#[test]
fn a_start_is_refused_when_the_folder_changed_since_the_answer_it_relied_on() {
    let root = tempfile::tempdir().unwrap();
    let exe = fake(root.path(), "m", "", "", "romset gam is good");
    let dir = set_dir(root.path());
    let _ = settle(&exe, &dir, &[]);
    assert!(still_holds(&exe, &dir).is_ok(), "nothing changed yet");
    // A ROM file appears (or goes) after the answer was held.
    std::thread::sleep(Duration::from_millis(40));
    std::fs::write(dir.join("rom.bin"), b"x").unwrap();
    let refusal = still_holds(&exe, &dir).unwrap_err();
    assert!(refusal.contains("changed"), "{refusal}");
    // Until MAME has been asked again, it keeps refusing; it never starts on
    // the old answer.
    assert!(still_holds(&exe, &dir).is_err());
}

#[test]
fn a_start_is_refused_when_a_zip_set_was_exchanged_since_the_answer() {
    let root = tempfile::tempdir().unwrap();
    let zip = zip_set(root.path());
    let exe = fake(root.path(), "mz", "", "", GOOD);
    let _ = settle(&exe, &zip, &[]);
    assert!(still_holds(&exe, &zip).is_ok());
    std::thread::sleep(Duration::from_millis(40));
    std::fs::write(&zip, b"a different, longer set").unwrap();
    let refusal = still_holds(&exe, &zip).unwrap_err();
    assert!(refusal.contains("changed"), "{refusal}");
}

/// The library's background pass looks at many games. It used to stop the
/// check of the game that is open each time, so its card stayed on "Checking"
/// for as long as the pass ran. Opening another game still stops it.
#[test]
fn a_background_look_at_another_game_leaves_the_open_games_check_running() {
    let root = tempfile::tempdir().unwrap();
    let dir = set_dir(root.path());
    let slow = root.path().join("slow");
    write_script(&slow, "#!/bin/sh\nexec sleep 20\n");
    assert!(matches!(
        lookup_with(&slow, &dir, &[], &[]),
        Some(Lookup::Checking)
    ));
    let id: Id = (slow.clone(), dir.clone(), Vec::new());
    let flag = manager().state.lock().unwrap().inflight[&id].cancel.clone();
    let other = root.path().join("arcade").join("other");

    let worker = AtomicBool::new(false);
    with_blocking(&worker, || {
        cancel_foreground_except(Some(&other));
        cancel_foreground_except(None);
    });
    assert!(!flag.load(Ordering::Relaxed), "the worker stopped it");
    cancel_foreground_except(Some(&dir));
    assert!(!flag.load(Ordering::Relaxed), "the open game is kept");

    cancel_foreground_except(Some(&other));
    assert!(flag.load(Ordering::Relaxed), "another game was opened");
}

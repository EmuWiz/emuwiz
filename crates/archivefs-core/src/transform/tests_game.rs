//! Whole games (sets and saves), kept checks, the production approval and
//! the permanent removal of kept originals. Fixtures as in the parent.

use super::*;
use crate::dat::rom_organisation::game_rename::RetroArchSaveLocations;
use crate::identity_source::hashing::FileFingerprint;

/// A library entry for a sheet, as a scan of a disc system's folder records
/// it (the fixture's own folder is a cartridge system's).
fn catalogued(path: &Path, root: &Path) -> crate::Archive {
    let meta = std::fs::symlink_metadata(path).unwrap();
    crate::Archive {
        path: path.to_path_buf(),
        kind: crate::ArchiveKind::DirectGameImage,
        identity: crate::ArchiveIdentity::from_path(path, root, Some(&meta)),
        health: crate::ArchiveHealth::Pending,
    }
}

/// A two-track CUE game with RetroArch progress beside it.
struct Set {
    fx: Fx,
    cue: PathBuf,
    files: Vec<PathBuf>,
    content: Vec<Vec<u8>>,
    id: i64,
}

impl Set {
    fn new(cross: bool) -> Self {
        let fx = Fx::new(cross);
        Self::on(fx)
    }

    fn on(fx: Fx) -> Self {
        let folder = fx.source.parent().unwrap().to_path_buf();
        let cue = folder.join("Quest.cue");
        let sheet = "FILE \"Quest (Track 1).bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n\
                     FILE \"Quest (Track 2).bin\" BINARY\n  TRACK 02 AUDIO\n    INDEX 01 00:00:00\n";
        let files = vec![
            cue.clone(),
            folder.join("Quest (Track 1).bin"),
            folder.join("Quest (Track 2).bin"),
            folder.join("Quest.srm"),
        ];
        let content = vec![
            sheet.as_bytes().to_vec(),
            pattern(2352 * 4, 1),
            pattern(2352 * 4, 2),
            pattern(8192, 3),
        ];
        for (f, c) in files.iter().zip(&content) {
            std::fs::write(f, c).unwrap();
        }
        let mut fx = fx;
        let root = fx.root_a.clone();
        let folder_id = fx
            .db
            .list_source_folders()
            .unwrap()
            .into_iter()
            .find(|f| f.path == root)
            .unwrap()
            .id;
        let archive = catalogued(&cue, &root);
        let id = fx
            .db
            .upsert_archive(folder_id, &root, &archive)
            .unwrap()
            .archive_id;
        fx.archive_id = id;
        Self {
            fx,
            cue,
            files,
            content,
            id,
        }
    }

    fn preview(&self, sources: &[PathBuf]) -> Preview {
        plan::plan_relocation_scratch_of(
            &self.fx.db,
            sources,
            &self.fx.dest_dir,
            Some(&self.fx.auth),
            &RetroArchSaveLocations::default(),
        )
    }

    fn plan(&self) -> (Plan, String) {
        let p = self.preview(std::slice::from_ref(&self.cue));
        assert!(p.blockers.is_empty(), "{:?}", p.blockers);
        assert_eq!(p.files.len(), 4, "{:?}", p.files);
        (p.plan.unwrap(), p.digest.unwrap())
    }

    fn moved(&self, i: usize) -> PathBuf {
        self.fx.dest_dir.join(self.files[i].file_name().unwrap())
    }

    fn assert_at_destination(&self, why: &str) {
        for (i, c) in self.content.iter().enumerate() {
            assert_eq!(read(&self.moved(i)).as_ref(), Some(c), "{why}: {i}");
            assert!(!exists(&self.files[i]), "{why}: {i} left behind");
        }
        assert_eq!(self.fx.catalogue_path(), self.moved(0), "{why}");
    }

    fn assert_at_source(&self, why: &str) {
        for (i, c) in self.content.iter().enumerate() {
            assert_eq!(read(&self.files[i]).as_ref(), Some(c), "{why}: {i}");
            assert!(!exists(&self.moved(i)), "{why}: {i} left behind");
        }
        assert_eq!(self.fx.catalogue_path(), self.files[0], "{why}");
        let folder = self.cue.parent().unwrap();
        for dir in [folder, self.fx.dest_dir.as_path()] {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                assert!(
                    !e.file_name().to_string_lossy().starts_with(".emuwiz-"),
                    "{why}: {:?} left behind",
                    e.path()
                );
            }
        }
    }

    /// Every file's content exists somewhere the plan knows.
    fn assert_nothing_lost(&self, plan: &Plan, why: &str) {
        let mut places: Vec<PathBuf> = resources(plan);
        for step in &plan.steps {
            if let Step::CopyToStaging { staged, .. } = step {
                places.push(staged.clone());
            }
        }
        for (i, c) in self.content.iter().enumerate() {
            assert!(
                places.iter().any(|p| read(p).as_ref() == Some(c)),
                "{why}: file {i} lost"
            );
        }
        if plan.strategy == Strategy::CopyVerifyRetire {
            assert_eq!(
                read(&self.fx.catalogue_path()).as_ref(),
                Some(&self.content[0]),
                "{why}: the library names a missing file"
            );
        }
    }

    fn applied(cross: bool) -> (Self, Plan) {
        let set = Self::new(cross);
        let (plan, digest) = set.plan();
        assert_eq!(
            apply(&set.fx.ctx(), &plan, &digest).unwrap(),
            TxnState::Complete
        );
        (set, plan)
    }

    fn add_check(&self, files: &[PathBuf]) -> i64 {
        let members: Vec<FileFingerprint> = files
            .iter()
            .map(|p| FileFingerprint::observe(p).unwrap())
            .collect();
        let facts = if files.len() == 1 {
            serde_json::json!({"audit_file": members[0], "other": 1})
        } else {
            serde_json::json!({"audit_file": members[0], "disc_members": members, "other": 1})
        };
        self.add_facts(self.id, &facts)
    }

    fn add_facts(&self, archive: i64, facts: &serde_json::Value) -> i64 {
        let c = self.fx.sql();
        c.execute(
            "INSERT INTO library_dat_identities(archive_id,dat_source_id,verification_state,completeness,audited_at,facts_json,created_at,updated_at) \
             VALUES(?1,'dat-fixture-'||(SELECT COUNT(*) FROM library_dat_identities),'verified_single_match','exhaustive','t',?2,'t','t')",
            rusqlite::params![archive, serde_json::to_vec(facts).unwrap()],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    fn check(&self, row: i64) -> (String, serde_json::Value) {
        self.fx
            .sql()
            .query_row(
                "SELECT verification_state,facts_json FROM library_dat_identities WHERE id=?1",
                [row],
                |r| {
                    let facts: Vec<u8> = r.get(1)?;
                    Ok((r.get(0)?, serde_json::from_slice(&facts).unwrap()))
                },
            )
            .unwrap()
    }
}

fn needs_cross() -> bool {
    if cross_available() {
        return true;
    }
    eprintln!("SKIPPED: no second ext4 filesystem (set EMUWIZ_OUROBOROS_SECOND_FS)");
    false
}

fn set_journey(cross: bool) {
    let (set, plan) = Set::applied(cross);
    set.assert_at_destination("moved");
    if cross {
        for (m, c) in plan.members().zip(&set.content) {
            assert_eq!(
                read(m.retired_path.unwrap()).as_ref(),
                Some(c),
                "kept original"
            );
        }
    }
    let undo = plan_undo(&set.fx.ctx(), &plan.txn_id).unwrap();
    assert_eq!(
        apply_undo(&set.fx.ctx(), &undo, &plan_digest(&undo)).unwrap(),
        TxnState::Complete
    );
    set.assert_at_source("undone");
}

#[test]
fn a_set_and_its_saved_progress_move_and_undo_on_one_drive() {
    set_journey(false);
}

#[test]
fn a_set_and_its_saved_progress_move_and_undo_between_drives() {
    if needs_cross() {
        set_journey(true);
    }
}

fn set_crash_everywhere(cross: bool) {
    let points = {
        let set = Set::new(cross);
        let (plan, digest) = set.plan();
        let t = FaultPlan::tracing();
        apply(&set.fx.ctx_f(&t), &plan, &digest).unwrap();
        t.trace()
    };
    for point in points.iter().filter(|p| !matches!(p, Point::TornRecord(_))) {
        let set = Set::new(cross);
        let (plan, digest) = set.plan();
        let f = FaultPlan::at(point.clone(), Action::Crash);
        assert!(apply(&set.fx.ctx_f(&f), &plan, &digest).is_err());
        set.assert_nothing_lost(&plan, &format!("{point:?}"));
        assert_eq!(
            recover(&set.fx.ctx(), &plan.txn_id).unwrap(),
            TxnState::Complete,
            "{point:?}"
        );
        set.assert_at_destination(&format!("{point:?}"));
    }
}

#[test]
fn a_set_crash_at_every_point_recovers_on_one_drive() {
    set_crash_everywhere(false);
}

#[test]
fn a_set_crash_at_every_point_recovers_between_drives() {
    if needs_cross() {
        set_crash_everywhere(true);
    }
}

/// An error in any one file's step puts every file of the set back (before
/// the point of no return) or stops with everything accounted for.
#[test]
fn an_error_in_any_step_never_splits_a_set() {
    let cross = cross_available();
    let steps = Set::new(cross).plan().0.steps.len();
    for step in 0..steps {
        let set = Set::new(cross);
        let (plan, digest) = set.plan();
        let f = FaultPlan::at(Point::Step { step, at: "begin" }, Action::Error(libc::EIO));
        let state = apply(&set.fx.ctx_f(&f), &plan, &digest).unwrap();
        set.assert_nothing_lost(&plan, &format!("step {step}"));
        match state {
            TxnState::Compensated { .. } => set.assert_at_source(&format!("step {step}")),
            TxnState::Blocked { .. } => {
                assert!(step > plan.point_of_no_return, "step {step}");
                assert_eq!(
                    recover(&set.fx.ctx(), &plan.txn_id).unwrap(),
                    TxnState::Complete
                );
                set.assert_at_destination(&format!("step {step}"));
            }
            other => panic!("step {step}: {other:?}"),
        }
    }
}

#[test]
fn a_member_or_one_disc_alone_is_refused_and_every_disc_together_moves() {
    let set = Set::new(false);
    let alone = set.preview(std::slice::from_ref(&set.files[1]));
    assert!(
        alone.plan.is_none(),
        "a track never moves without its sheet"
    );
    let folder = set.cue.parent().unwrap().to_path_buf();
    let discs: Vec<PathBuf> = [1, 2]
        .iter()
        .map(|n| folder.join(format!("Saga (USA) (Disc {n}).iso")))
        .collect();
    let mut fx = set.fx;
    let root = fx.root_a.clone();
    let folder_id = fx
        .db
        .list_source_folders()
        .unwrap()
        .into_iter()
        .find(|f| f.path == root)
        .unwrap()
        .id;
    for (i, d) in discs.iter().enumerate() {
        std::fs::write(d, pattern(4096, i as u8 + 9)).unwrap();
        let archive = catalogued(d, &root);
        fx.db.upsert_archive(folder_id, &root, &archive).unwrap();
    }
    let preview = |sources: &[PathBuf]| {
        plan::plan_relocation_scratch_of(
            &fx.db,
            sources,
            &fx.dest_dir,
            Some(&fx.auth),
            &RetroArchSaveLocations::default(),
        )
    };
    let one = preview(&discs[..1]);
    assert!(one.plan.is_none());
    assert_eq!(one.other_discs, discs[1..]);
    let both = preview(&discs);
    assert!(both.blockers.is_empty(), "{:?}", both.blockers);
    let plan = both.plan.unwrap();
    assert_eq!(
        apply(&fx.ctx(), &plan, &both.digest.unwrap()).unwrap(),
        TxnState::Complete
    );
    for d in &discs {
        assert!(!exists(d));
        let there = fx.dest_dir.join(d.file_name().unwrap());
        assert!(
            fx.db
                .find_archive_id_by_absolute_path(&there)
                .unwrap()
                .is_some(),
            "each disc keeps its own library entry"
        );
    }
}

#[test]
fn progress_that_would_be_lost_blocks_the_move() {
    let set = Set::new(false);
    let saves = RetroArchSaveLocations {
        retroarch_running: true,
        ..Default::default()
    };
    let preview = |saves: &RetroArchSaveLocations| {
        plan::plan_relocation_scratch_of(
            &set.fx.db,
            std::slice::from_ref(&set.cue),
            &set.fx.dest_dir,
            Some(&set.fx.auth),
            saves,
        )
    };
    let p = preview(&saves);
    assert!(
        p.blockers
            .iter()
            .any(|b| b.contains("RetroArch is running")),
        "{:?}",
        p.blockers
    );
}

fn checks_follow(cross: bool) {
    let set = Set::new(cross);
    let whole = set.add_check(&set.files[..3]);
    let sheet = set.add_check(&set.files[..1]);
    // A check that is already out of date is never refreshed by a move.
    let mut stale = FileFingerprint::observe(&set.cue).unwrap();
    stale.size_bytes += 1;
    let old = set.add_facts(
        set.id,
        &serde_json::json!({"audit_file": stale, "other": 1}),
    );
    let (plan, digest) = set.plan();
    assert_eq!(
        apply(&set.fx.ctx(), &plan, &digest).unwrap(),
        TxnState::Complete
    );
    let observed = |p: &Path| serde_json::to_value(FileFingerprint::observe(p).unwrap()).unwrap();
    let (state, facts) = set.check(whole);
    assert_eq!(state, "verified_single_match");
    assert_eq!(facts["other"], 1);
    let members: Vec<_> = (0..3).map(|i| observed(&set.moved(i))).collect();
    assert_eq!(facts["disc_members"], serde_json::Value::from(members));
    assert_eq!(set.check(sheet).1["audit_file"], observed(&set.moved(0)));
    assert_eq!(
        set.check(old).1["audit_file"],
        serde_json::to_value(&stale).unwrap()
    );
    // And back, with Undo.
    let undo = plan_undo(&set.fx.ctx(), &plan.txn_id).unwrap();
    assert_eq!(
        apply_undo(&set.fx.ctx(), &undo, &plan_digest(&undo)).unwrap(),
        TxnState::Complete
    );
    let members: Vec<_> = (0..3).map(|i| observed(&set.files[i])).collect();
    let back = set.check(whole).1;
    let place = |v: &serde_json::Value| {
        v.as_array()
            .unwrap()
            .iter()
            .map(|m| m["path"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        place(&back["disc_members"]),
        place(&serde_json::Value::from(members))
    );
    assert_eq!(
        back["audit_file"]["path"],
        observed(&set.cue)["path"],
        "the check names the restored file"
    );
}

#[test]
fn current_checks_follow_a_move_and_its_undo_on_one_drive() {
    checks_follow(false);
}

#[test]
fn current_checks_follow_a_move_and_its_undo_between_drives() {
    if needs_cross() {
        checks_follow(true);
    }
}

// ---- production approval ---------------------------------------------------

/// Reports every drive as errors=continue with this many recorded errors.
fn watched(errors: u64) {
    super::super::fscompat::test_override::set(move |_, facts| {
        let mut f = facts.clone();
        f.fstype = "ext4".into();
        f.journal_options = Some(vec![
            "data=ordered".into(),
            "errors=continue".into(),
            "barrier".into(),
            format!("emuwiz:errors-count={errors}"),
        ]);
        Some(Ok(f))
    });
}

#[test]
fn a_real_library_plan_runs_only_under_its_own_approval() {
    let _guard = OverrideGuard;
    watched(0);
    let set = Set::new(cross_available());
    let journal = set.fx.journal.clone();
    let production = || {
        plan::plan_relocation_scratch_of(
            &set.fx.db,
            std::slice::from_ref(&set.cue),
            &set.fx.dest_dir,
            None,
            &RetroArchSaveLocations::default(),
        )
    };
    let p = production();
    assert!(p.blockers.is_empty(), "{:?}", p.blockers);
    assert!(p.effects.iter().any(|e| e.contains("error count")));
    let (plan, digest) = (p.plan.unwrap(), p.digest.unwrap());
    let refused = |ctx: Context<'_>| {
        let err = apply(&ctx, &plan, &digest).unwrap_err();
        assert!(matches!(err, EngineError::Refused(_)), "{err}");
        set.assert_at_source("refused");
        assert!(!ctx.journal_root.join(&plan.txn_id).exists());
    };
    // No approval; an approval of another plan; both kinds at once; another
    // profile's journal; a test plan under an approval.
    refused(Context::new(&journal));
    let other = production().digest.unwrap();
    refused(Context::new(&journal).with_approval(LibraryApproval::of_plan(&other)));
    refused(
        Context::new(&journal)
            .with_authority(&set.fx.auth)
            .with_approval(LibraryApproval::of_plan(&digest)),
    );
    refused(set.fx.ctx());
    let elsewhere = tempfile::tempdir().unwrap();
    refused(
        Context::new(elsewhere.path().join("journals"))
            .with_approval(LibraryApproval::of_plan(&digest)),
    );
    let (test_plan, test_digest) = set.plan();
    assert!(
        apply(
            &Context::new(&journal).with_approval(LibraryApproval::of_plan(&test_digest)),
            &test_plan,
            &test_digest
        )
        .is_err()
    );
    // Interrupted, then recovered only when asked.
    let approved = || Context::new(&journal).with_approval(LibraryApproval::of_plan(&digest));
    let mut crashing = approved();
    crashing.fault = Some(FaultPlan::at(
        Point::Step {
            step: 4,
            at: "begin",
        },
        Action::Crash,
    ));
    assert!(matches!(
        apply(&crashing, &plan, &digest),
        Err(EngineError::Crashed(_))
    ));
    assert!(recover(&Context::new(&journal), &plan.txn_id).is_err());
    assert!(
        recover(
            &Context::new(&journal).with_approval(LibraryApproval::of_plan(&other)),
            &plan.txn_id
        )
        .is_err()
    );
    let recovery = LibraryApproval::to_recover(&journal, &plan.txn_id).unwrap();
    assert_eq!(
        recover(
            &Context::new(&journal).with_approval(recovery),
            &plan.txn_id
        )
        .unwrap(),
        TxnState::Complete
    );
    set.assert_at_destination("recovered");
    // Undo is another plan, with its own approval.
    let undo = plan_undo(&Context::new(&journal), &plan.txn_id).unwrap();
    let ud = plan_digest(&undo);
    assert!(apply_undo(&approved(), &undo, &ud).is_err());
    assert_eq!(
        apply_undo(
            &Context::new(&journal).with_approval(LibraryApproval::of_plan(&ud)),
            &undo,
            &ud
        )
        .unwrap(),
        TxnState::Complete
    );
    set.assert_at_source("undone");
}

#[test]
fn a_filesystem_error_during_a_move_stops_it_with_the_original_in_place() {
    let _guard = OverrideGuard;
    watched(0);
    let set = Set::new(cross_available());
    let p = plan::plan_relocation_scratch_of(
        &set.fx.db,
        std::slice::from_ref(&set.cue),
        &set.fx.dest_dir,
        None,
        &RetroArchSaveLocations::default(),
    );
    let (plan, digest) = (p.plan.unwrap(), p.digest.unwrap());
    let mut ctx = Context::new(&set.fx.journal).with_approval(LibraryApproval::of_plan(&digest));
    ctx.fault = Some(FaultPlan::tracing().with_hook(
        Point::Step {
            step: 2,
            at: "begin",
        },
        || watched(1),
    ));
    let state = apply(&ctx, &plan, &digest).unwrap();
    assert!(!state.is_success(), "{state:?}");
    set.assert_nothing_lost(&plan, "after the error");
    // A damaged drive is never planned for either.
    let again = plan::plan_relocation_scratch_of(
        &set.fx.db,
        std::slice::from_ref(&set.cue),
        &set.fx.dest_dir,
        None,
        &RetroArchSaveLocations::default(),
    );
    assert!(again.plan.is_none());
    // Repaired: recovery settles it.
    watched(0);
    if !state.is_terminal() {
        let mut ctx = ctx;
        ctx.fault = None;
        assert!(recover(&ctx, &plan.txn_id).unwrap().is_terminal());
    }
    set.assert_at_source("settled");
}

// ---- free up space ---------------------------------------------------------

fn space(plan: &Plan) -> u64 {
    plan.members()
        .filter_map(|m| m.retired_path)
        .map(|p| std::fs::metadata(p).unwrap().blocks() * 512)
        .sum()
}

#[test]
fn kept_originals_are_listed_removed_and_end_undo() {
    if !needs_cross() {
        return;
    }
    let (set, plan) = Set::applied(true);
    let ctx = set.fx.ctx();
    let expected = space(&plan);
    let kept = retained(&ctx);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].reclaimable, expected);
    assert_eq!(kept[0].files.len(), 4);
    assert_eq!(undo_available(&ctx, &plan.txn_id), Ok(()));

    let release = plan_release(&ctx, &plan.txn_id).unwrap();
    for m in plan.members() {
        let path = m.retired_path.unwrap().display().to_string();
        assert!(
            release.effects.iter().any(|e| e.contains(&path)),
            "{:?}",
            release.effects
        );
    }
    // Planning removes nothing, and nothing runs without approval.
    let digest = plan_digest(&release);
    assert!(apply(&Context::new(&set.fx.journal), &release, &digest).is_err());
    assert_eq!(retained(&ctx), kept);

    assert_eq!(apply(&ctx, &release, &digest).unwrap(), TxnState::Complete);
    set.assert_at_destination("released");
    let dir = plan.retired_path.as_ref().unwrap().parent().unwrap();
    assert!(!exists(dir), "the retention folder is gone");
    assert_eq!(reclaimed(&ctx, &release.txn_id), Some(expected));
    assert!(retained(&ctx).is_empty());
    assert_eq!(
        released_by(&ctx, &plan.txn_id),
        Some(release.txn_id.clone())
    );
    assert!(
        undo_blocker(&ctx, &plan.txn_id)
            .unwrap()
            .contains("permanently removed")
    );
    assert!(undo_available(&ctx, &plan.txn_id).is_err());
    assert!(
        plan_release(&ctx, &plan.txn_id)
            .unwrap_err()
            .contains("already removed")
    );
    // Going back is an ordinary new move.
    let back = plan::plan_relocation_scratch_of(
        &set.fx.db,
        &[set.moved(0)],
        set.cue.parent().unwrap(),
        Some(&set.fx.auth),
        &RetroArchSaveLocations::default(),
    );
    assert!(back.blockers.is_empty(), "{:?}", back.blockers);
    assert_eq!(
        apply(&ctx, &back.plan.unwrap(), &back.digest.unwrap()).unwrap(),
        TxnState::Complete
    );
    for (f, c) in set.files.iter().zip(&set.content) {
        assert_eq!(read(f).as_ref(), Some(c));
    }
}

#[test]
fn an_interrupted_removal_is_finished_and_counts_the_space_once() {
    if !needs_cross() {
        return;
    }
    let points = {
        let (set, plan) = Set::applied(true);
        let release = plan_release(&set.fx.ctx(), &plan.txn_id).unwrap();
        let t = FaultPlan::tracing();
        apply(&set.fx.ctx_f(&t), &release, &plan_digest(&release)).unwrap();
        t.trace()
    };
    for point in points.iter().filter(|p| !matches!(p, Point::TornRecord(_))) {
        let (set, plan) = Set::applied(true);
        let expected = space(&plan);
        let release = plan_release(&set.fx.ctx(), &plan.txn_id).unwrap();
        let f = FaultPlan::at(point.clone(), Action::Crash);
        assert!(apply(&set.fx.ctx_f(&f), &release, &plan_digest(&release)).is_err());
        set.assert_at_destination(&format!("{point:?}"));
        let (mid, _) = status(&set.fx.ctx(), &release.txn_id);
        if mid != TxnState::Complete {
            // An unfinished removal ends Undo and cannot be started twice.
            assert!(undo_blocker(&set.fx.ctx(), &plan.txn_id).is_some());
            assert!(plan_release(&set.fx.ctx(), &plan.txn_id).is_err());
            // Asked to stop at recovery, it never claims to have put a
            // removed original back.
            let stop = std::sync::atomic::AtomicBool::new(true);
            let mut ctx = set.fx.ctx();
            ctx.cancel = Some(&stop);
            let removed = !exists(plan.retired_path.as_ref().unwrap());
            let state = recover(&ctx, &release.txn_id).unwrap();
            assert!(
                state.is_success() || !removed,
                "{point:?}: {state:?} although an original is gone"
            );
            if !state.is_success() {
                for (m, c) in plan.members().zip(&set.content) {
                    assert_eq!(read(m.retired_path.unwrap()).as_ref(), Some(c));
                }
                assert_eq!(undo_available(&set.fx.ctx(), &plan.txn_id), Ok(()));
                continue;
            }
        }
        assert!(retained(&set.fx.ctx()).is_empty(), "{point:?}");
        assert_eq!(
            reclaimed(&set.fx.ctx(), &release.txn_id),
            Some(expected),
            "{point:?}"
        );
        set.assert_at_destination(&format!("{point:?} finished"));
    }
}

/// An error before the first removal removes nothing; one after it stops
/// with the rest kept, and recovery finishes.
#[test]
fn an_error_during_removal_never_loses_the_game() {
    if !needs_cross() {
        return;
    }
    let steps = {
        let (set, plan) = Set::applied(true);
        plan_release(&set.fx.ctx(), &plan.txn_id)
            .unwrap()
            .steps
            .len()
    };
    for step in 0..steps {
        for at in ["begin", "before_unlink", "after_unlink"] {
            let (set, plan) = Set::applied(true);
            let release = plan_release(&set.fx.ctx(), &plan.txn_id).unwrap();
            let f = FaultPlan::at(Point::Step { step, at }, Action::Error(libc::EIO));
            let state = apply(&set.fx.ctx_f(&f), &release, &plan_digest(&release)).unwrap();
            set.assert_at_destination(&format!("{step} {at}"));
            let left = plan
                .members()
                .filter(|m| exists(m.retired_path.unwrap()))
                .count();
            match state {
                TxnState::Compensated { .. } => assert_eq!(left, 4, "{step} {at}"),
                TxnState::Blocked { .. } => {
                    assert!(left < 4 || step > 0, "{step} {at}");
                    assert_eq!(
                        recover(&set.fx.ctx(), &release.txn_id).unwrap(),
                        TxnState::Complete,
                        "{step} {at}"
                    );
                }
                TxnState::Complete => assert!(!f.fired(), "{step} {at}"),
                other => panic!("{step} {at}: {other:?}"),
            }
        }
    }
}

#[test]
fn originals_are_kept_whenever_the_new_copy_or_the_library_is_not_proved() {
    if !needs_cross() {
        return;
    }
    let refuse = |change: &dyn Fn(&Set, &Plan), why: &str| {
        // Refused at planning...
        let (set, plan) = Set::applied(true);
        change(&set, &plan);
        let err = plan_release(&set.fx.ctx(), &plan.txn_id).unwrap_err();
        assert!(err.contains(why), "{err} should mention {why}");
        // ...and, when it happens after planning, before anything is removed.
        let (set, plan) = Set::applied(true);
        let release = plan_release(&set.fx.ctx(), &plan.txn_id).unwrap();
        change(&set, &plan);
        let state = apply(&set.fx.ctx(), &release, &plan_digest(&release)).unwrap();
        assert!(
            matches!(state, TxnState::Compensated { .. }),
            "{why}: {state:?}"
        );
        for m in plan.members() {
            assert!(
                exists(m.retired_path.unwrap()),
                "{why}: an original was removed"
            );
        }
    };
    refuse(
        &|s, _| std::fs::write(s.moved(2), pattern(2352 * 4, 99)).unwrap(),
        "originals are kept",
    );
    refuse(&|s, _| std::fs::remove_file(s.moved(1)).unwrap(), "Track 1");
    refuse(
        &|s, _| {
            s.fx.sql()
                .execute(
                    "UPDATE archives SET last_verified_missing_at='t' WHERE id=?1",
                    [s.id],
                )
                .unwrap();
        },
        "",
    );
    refuse(
        &|_, p| {
            let dir = p.retired_path.as_ref().unwrap().parent().unwrap();
            std::fs::write(dir.join("mine.txt"), b"x").unwrap();
        },
        "not something EmuWiz put there",
    );
    refuse(
        &|_, p| {
            let kept = p.companions[0].retired_path.as_ref().unwrap();
            std::fs::write(kept, b"changed").unwrap();
        },
        "no longer the original",
    );
    // An unfinished Undo needs the originals.
    let (set, plan) = Set::applied(true);
    let undo = plan_undo(&set.fx.ctx(), &plan.txn_id).unwrap();
    let f = FaultPlan::at(
        Point::Step {
            step: 1,
            at: "begin",
        },
        Action::Crash,
    );
    assert!(apply_undo(&set.fx.ctx_f(&f), &undo, &plan_digest(&undo)).is_err());
    let err = plan_release(&set.fx.ctx(), &plan.txn_id).unwrap_err();
    assert!(err.contains("Undo of this move is unfinished"), "{err}");
}

#[test]
fn progress_made_after_the_move_is_kept_and_the_game_files_are_released() {
    if !needs_cross() {
        return;
    }
    let (set, plan) = Set::applied(true);
    std::fs::write(set.moved(3), b"played on").unwrap();
    let release = plan_release(&set.fx.ctx(), &plan.txn_id).unwrap();
    assert!(
        release
            .effects
            .iter()
            .any(|e| e.starts_with("keeps ") && e.contains("progress")),
        "{:?}",
        release.effects
    );
    assert_eq!(
        apply(&set.fx.ctx(), &release, &plan_digest(&release)).unwrap(),
        TxnState::Complete
    );
    assert_eq!(read(&set.moved(3)).as_deref(), Some(&b"played on"[..]));
    let kept: Vec<_> = plan
        .members()
        .filter_map(|m| m.retired_path.filter(|p| exists(p)))
        .collect();
    assert_eq!(kept, [plan.companions[2].retired_path.as_ref().unwrap()]);
    assert_eq!(read(kept[0]).as_ref(), Some(&set.content[3]));
}

#[test]
fn a_forged_or_edited_release_plan_is_refused() {
    if !needs_cross() {
        return;
    }
    let (set, plan) = Set::applied(true);
    let good = plan_release(&set.fx.ctx(), &plan.txn_id).unwrap();
    let victim = set.fx.source.clone();
    type Edit<'a> = Box<dyn Fn(&mut Plan) + 'a>;
    let edits: Vec<(&str, Edit<'_>)> = vec![
        (
            "another file",
            Box::new(|p: &mut Plan| {
                if let Step::DiscardDuplicate { path, .. } = &mut p.steps[1] {
                    path.clone_from(&victim);
                }
            }),
        ),
        (
            "another keeper",
            Box::new(|p: &mut Plan| {
                if let Step::DiscardDuplicate { keeper, .. } = &mut p.steps[1] {
                    keeper.clone_from(&victim);
                }
            }),
        ),
        (
            "another retained path",
            Box::new(|p: &mut Plan| p.retired_path = Some(victim.clone())),
        ),
        (
            "a whole different game",
            Box::new(|p: &mut Plan| {
                p.source_path.clone_from(&victim);
                p.destination_path = p
                    .destination_path
                    .with_file_name(victim.file_name().unwrap());
            }),
        ),
        (
            "another move",
            Box::new(|p: &mut Plan| {
                if let PlanKind::Release { of_txn, .. } = &mut p.kind {
                    *of_txn = "f".repeat(32);
                }
            }),
        ),
        (
            "another digest",
            Box::new(|p: &mut Plan| {
                if let PlanKind::Release { of_plan_digest, .. } = &mut p.kind {
                    *of_plan_digest = "0".repeat(64);
                }
            }),
        ),
        (
            "a track left out",
            Box::new(|p: &mut Plan| {
                p.companions[0].published_identity = None;
                let (steps, pnr) = shape::release(
                    &shape::moving(p),
                    &p.members()
                        .map(|m| m.retired_path.cloned())
                        .collect::<Vec<_>>(),
                    &p.source_root.path,
                )
                .unwrap();
                p.steps = steps;
                p.point_of_no_return = pnr;
            }),
        ),
        (
            "no precondition check",
            Box::new(|p: &mut Plan| {
                p.steps.remove(0);
                p.point_of_no_return = 0;
            }),
        ),
    ];
    for (what, edit) in edits {
        let mut forged = good.clone();
        edit(&mut forged);
        let result = apply(&set.fx.ctx(), &forged, &plan_digest(&forged));
        assert!(
            matches!(result, Err(EngineError::Refused(_))),
            "{what}: {result:?}"
        );
        assert_eq!(read(&victim).as_ref(), Some(&set.fx.content));
        for m in plan.members() {
            assert!(exists(m.retired_path.unwrap()), "{what}");
        }
    }
    // A same-drive move kept nothing to remove.
    let (same, plan) = Set::applied(false);
    assert!(retained(&same.fx.ctx()).is_empty());
    assert!(plan_release(&same.fx.ctx(), &plan.txn_id).is_err());
}

// ---- free up space after the game moved again --------------------------------

fn moved_single() -> (Fx, Plan) {
    let fx = Fx::new(true);
    let (plan, digest) = fx.plan();
    assert_eq!(
        apply(&fx.ctx(), &plan, &digest).unwrap(),
        TxnState::Complete
    );
    (fx, plan)
}

fn released(fx: &Fx, plan: &Plan, at: &Path) {
    let release = plan_release(&fx.ctx(), &plan.txn_id).unwrap();
    assert_eq!(release.destination_path, at);
    assert!(
        release
            .effects
            .iter()
            .any(|e| e.contains("has moved since")),
        "{:?}",
        release.effects
    );
    assert_eq!(
        apply(&fx.ctx(), &release, &plan_digest(&release)).unwrap(),
        TxnState::Complete
    );
    assert!(!exists(plan.retired_path.as_ref().unwrap()));
    assert_eq!(read(at).as_ref(), Some(&fx.content));
    assert!(retained(&fx.ctx()).iter().all(|r| r.txn_id != plan.txn_id));
}

fn rename(fx: &Fx, from: &Path, name: &str) -> PathBuf {
    use crate::dat::rom_organisation::game_rename::{apply_game_rename, preview_game_rename};
    crate::Database::open_or_create(fx.db.path())
        .unwrap()
        .set_manual_platform(fx.archive_id, "nes")
        .unwrap();
    let saves = RetroArchSaveLocations::default();
    let preview = preview_game_rename(&fx.db, from, name, 1, &saves).unwrap();
    apply_game_rename(
        &preview,
        &crate::dat::rom_organisation::game_rename::approve_preview(
            &[&preview],
            crate::dat::rom_organisation::game_rename::ApprovalSurface::RenamePageButton,
        ),
        &fx.db,
        &fx.db
            .path()
            .parent()
            .unwrap()
            .join(crate::dat::rename_apply::journal::RENAME_TRANSACTIONS_DIRECTORY),
        &std::sync::atomic::AtomicBool::new(false),
        &saves,
    )
    .unwrap();
    preview.destination
}

#[test]
fn space_is_freed_after_emuwiz_renamed_the_moved_game() {
    if !needs_cross() {
        return;
    }
    let (fx, plan) = moved_single();
    let now = rename(&fx, &plan.destination_path, "Better Name (Europe)");
    assert_eq!(fx.catalogue_path(), now);
    assert_eq!(retained(&fx.ctx())[0].game.as_ref(), Some(&now));
    released(&fx, &plan, &now);
}

#[test]
fn space_is_freed_after_the_game_was_relocated_again() {
    if !needs_cross() {
        return;
    }
    let (set, plan) = Set::applied(true);
    let again = set.fx.root_b.join("other");
    std::fs::create_dir(&again).unwrap();
    let second = plan::plan_relocation_scratch_of(
        &set.fx.db,
        &[set.moved(0)],
        &again,
        Some(&set.fx.auth),
        &RetroArchSaveLocations::default(),
    );
    assert!(second.blockers.is_empty(), "{:?}", second.blockers);
    let ctx = set.fx.ctx();
    assert_eq!(
        apply(&ctx, &second.plan.unwrap(), &second.digest.unwrap()).unwrap(),
        TxnState::Complete
    );
    let release = plan_release(&ctx, &plan.txn_id).unwrap();
    for (m, f) in release.members().zip(&set.files) {
        assert_eq!(*m.destination_path, again.join(f.file_name().unwrap()));
        assert!(m.published_identity.is_some(), "saves are found as well");
    }
    assert_eq!(
        apply(&ctx, &release, &plan_digest(&release)).unwrap(),
        TxnState::Complete
    );
    assert!(retained(&ctx).is_empty());
    for (f, c) in set.files.iter().zip(&set.content) {
        assert_eq!(read(&again.join(f.file_name().unwrap())).as_ref(), Some(c));
    }
    // Back on the first drive as a third move: that one's own originals are
    // released against the game where it is now.
    let back = plan::plan_relocation_scratch_of(
        &set.fx.db,
        &[again.join("Quest.cue")],
        set.cue.parent().unwrap(),
        Some(&set.fx.auth),
        &RetroArchSaveLocations::default(),
    );
    let back_plan = back.plan.unwrap();
    assert_eq!(
        apply(&ctx, &back_plan, &back.digest.unwrap()).unwrap(),
        TxnState::Complete
    );
    let release = plan_release(&ctx, &back_plan.txn_id).unwrap();
    assert_eq!(
        apply(&ctx, &release, &plan_digest(&release)).unwrap(),
        TxnState::Complete
    );
    for (f, c) in set.files.iter().zip(&set.content) {
        assert_eq!(read(f).as_ref(), Some(c));
    }
}

/// The originals of a first move stay removable when the game came back to
/// exactly where it started.
#[test]
fn space_is_freed_when_the_game_is_back_at_its_first_place() {
    if !needs_cross() {
        return;
    }
    let (fx, plan) = moved_single();
    let back = fx.preview(&plan.destination_path, fx.source.parent().unwrap());
    assert!(back.blockers.is_empty(), "{:?}", back.blockers);
    assert_eq!(
        apply(&fx.ctx(), &back.plan.unwrap(), &back.digest.unwrap()).unwrap(),
        TxnState::Complete
    );
    let at = fx.source.clone();
    released(&fx, &plan, &at);
}

#[test]
fn a_missing_modified_or_ambiguous_game_keeps_its_originals() {
    if !needs_cross() {
        return;
    }
    let kept = |fx: &Fx, plan: &Plan, at: &[PathBuf], why: &str| {
        let err = plan_release_at(&fx.ctx(), &plan.txn_id, at).unwrap_err();
        assert!(err.contains(why), "{err} should mention {why}");
        assert_eq!(
            read(plan.retired_path.as_ref().unwrap()).as_ref(),
            Some(&fx.content)
        );
    };
    // Missing: moved outside EmuWiz, so the library row leads nowhere.
    let (mut fx, plan) = moved_single();
    let outside = fx.root_b.join("nes").join("Elsewhere.nes");
    std::fs::rename(&plan.destination_path, &outside).unwrap();
    kept(&fx, &plan, &[], "no longer knows where");
    assert_eq!(retained(&fx.ctx())[0].game, None);
    // Pointed at, but not (yet) known to the library.
    kept(&fx, &plan, std::slice::from_ref(&outside), "does not name");
    // Pointed at something else, or at the kept original itself.
    let other = fx.root_b.join("nes").join("Other.nes");
    std::fs::write(&other, pattern(SMALL, 8)).unwrap();
    kept(&fx, &plan, &[other], "no file with the content");
    let itself = plan.retired_path.clone().unwrap();
    assert!(plan_release_at(&fx.ctx(), &plan.txn_id, &[itself]).is_err());
    // Two identical files: which one is the game?
    let twin = fx.root_b.join("nes").join("Twin.nes");
    std::fs::write(&twin, &fx.content).unwrap();
    kept(&fx, &plan, &[outside.clone(), twin], "more than one file");
    // Scanned and pointed at: verified, and the space is freed.
    let root = fx.root_b.clone();
    let folder = fx
        .db
        .list_source_folders()
        .unwrap()
        .into_iter()
        .find(|f| f.path == root)
        .unwrap()
        .id;
    let archive = crate::Archive::from_path_in_root(&outside, &root).unwrap();
    fx.db.upsert_archive(folder, &root, &archive).unwrap();
    let release = plan_release_at(&fx.ctx(), &plan.txn_id, std::slice::from_ref(&outside)).unwrap();
    assert_eq!(
        apply(&fx.ctx(), &release, &plan_digest(&release)).unwrap(),
        TxnState::Complete
    );
    assert!(!exists(plan.retired_path.as_ref().unwrap()));
    assert_eq!(read(&outside).as_ref(), Some(&fx.content));

    // Modified after an EmuWiz rename.
    let (fx, plan) = moved_single();
    let now = rename(&fx, &plan.destination_path, "New Name");
    std::fs::write(&now, pattern(SMALL, 9)).unwrap();
    kept(&fx, &plan, &[], "does not hold the content");
    // The library leads to the game, so pointing elsewhere is ambiguous.
    let (fx, plan) = moved_single();
    let copy = fx.root_b.join("nes").join("Copy.nes");
    std::fs::write(&copy, &fx.content).unwrap();
    kept(&fx, &plan, &[copy], "does not name");
    // Moved between the approval and the removal: nothing is removed.
    let (fx, plan) = moved_single();
    let release = plan_release(&fx.ctx(), &plan.txn_id).unwrap();
    rename(&fx, &plan.destination_path, "Renamed Meanwhile");
    let state = apply(&fx.ctx(), &release, &plan_digest(&release)).unwrap();
    assert!(matches!(state, TxnState::Compensated { .. }), "{state:?}");
    assert!(exists(plan.retired_path.as_ref().unwrap()));
    // A rename record that cannot be read: an unfinished rename of this game
    // cannot be ruled out.
    let (fx, plan) = moved_single();
    let dir = fx
        .db
        .path()
        .parent()
        .unwrap()
        .join(crate::dat::rename_apply::journal::RENAME_TRANSACTIONS_DIRECTORY);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("rename-1.json"), b"{ not json").unwrap();
    kept(&fx, &plan, &[], "cannot be ruled out");
}

/// A disc's damaged track is not replaced by another disc's identical one,
/// even when a playlist names both discs.
#[test]
fn another_discs_identical_track_never_stands_in() {
    if !needs_cross() {
        return;
    }
    let (set, plan) = Set::applied(true);
    let there = &set.fx.dest_dir;
    let twin = there.join("Other (Track 2).bin");
    std::fs::write(&twin, &set.content[2]).unwrap();
    std::fs::write(
        there.join("Other.cue"),
        "FILE \"Other (Track 2).bin\" BINARY\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n",
    )
    .unwrap();
    std::fs::write(there.join("Both.m3u"), "Quest.cue\nOther.cue\n").unwrap();
    std::fs::write(set.moved(2), pattern(2352 * 4, 77)).unwrap();
    let err = plan_release(&set.fx.ctx(), &plan.txn_id).unwrap_err();
    assert!(err.contains("no file with the content"), "{err}");
    std::fs::write(set.moved(2), &set.content[2]).unwrap();
    let release = plan_release(&set.fx.ctx(), &plan.txn_id).unwrap();
    assert!(release.members().all(|m| *m.destination_path != twin));
}

/// The kept file (or the original) changing after it was proved, up to the
/// moment before the unlink, stops the removal.
#[test]
fn a_file_changed_between_its_proof_and_the_removal_keeps_the_original() {
    if !needs_cross() {
        return;
    }
    for at in ["before_settle", "before_unlink"] {
        for delete in [true, false] {
            let (fx, plan) = moved_single();
            let kept = plan.retired_path.clone().unwrap();
            let release = plan_release(&fx.ctx(), &plan.txn_id).unwrap();
            let mut ctx = fx.ctx();
            let game = plan.destination_path.clone();
            ctx.fault = Some(FaultPlan::tracing().with_hook(
                Point::Step { step: 1, at },
                move || {
                    if delete {
                        std::fs::remove_file(&game).unwrap();
                    } else {
                        std::fs::write(&game, pattern(SMALL, 99)).unwrap();
                    }
                },
            ));
            let state = apply(&ctx, &release, &plan_digest(&release)).unwrap();
            assert!(!state.is_success(), "{at} {delete}: {state:?}");
            assert_eq!(read(&kept).as_ref(), Some(&fx.content), "{at} {delete}");
        }
    }
}

/// Originals of a playlist set, whose discs (not the playlist) are the
/// library's entries, can be released too; and a damaged journal folder
/// entry refuses.
#[test]
fn a_playlist_sets_originals_are_released() {
    if !needs_cross() {
        return;
    }
    let set = Set::new(true);
    let list = set.cue.with_file_name("Quest.m3u");
    std::fs::write(&list, "Quest.cue\n").unwrap();
    let p = set.preview(std::slice::from_ref(&list));
    assert!(p.blockers.is_empty(), "{:?}", p.blockers);
    let (plan, digest) = (p.plan.unwrap(), p.digest.unwrap());
    let ctx = set.fx.ctx();
    assert_eq!(apply(&ctx, &plan, &digest).unwrap(), TxnState::Complete);
    let foreign = ctx.journal_root.join("not-a-transaction");
    std::fs::create_dir(&foreign).unwrap();
    assert!(
        plan_release(&ctx, &plan.txn_id)
            .unwrap_err()
            .contains("cannot be read")
    );
    std::fs::remove_dir(&foreign).unwrap();
    let release = plan_release(&ctx, &plan.txn_id).unwrap();
    // Finishing a removal always needs its exact plan approved.
    let mut crash = set.fx.ctx();
    crash.fault = Some(FaultPlan::at(
        Point::Step {
            step: 1,
            at: "before_unlink",
        },
        Action::Crash,
    ));
    assert!(apply(&crash, &release, &plan_digest(&release)).is_err());
    assert!(LibraryApproval::to_recover(&ctx.journal_root, &release.txn_id).is_err());
    recover(&ctx, &release.txn_id).unwrap();
    let release = match plan_release(&ctx, &plan.txn_id) {
        Ok(again) => again,
        Err(_) => return assert!(retained(&ctx).is_empty()),
    };
    assert_eq!(
        apply(&ctx, &release, &plan_digest(&release)).unwrap(),
        TxnState::Complete
    );
    assert!(retained(&ctx).is_empty());
    assert!(exists(&set.fx.dest_dir.join("Quest.m3u")));
}

// ---- drive health before a permanent removal -----------------------------------

fn production_move(fx: &Fx) -> Plan {
    let p = plan::plan_relocation_scratch_of(
        &fx.db,
        std::slice::from_ref(&fx.source),
        &fx.dest_dir,
        None,
        &RetroArchSaveLocations::default(),
    );
    assert!(p.blockers.is_empty(), "{:?}", p.blockers);
    let (plan, digest) = (p.plan.unwrap(), p.digest.unwrap());
    assert_eq!(
        apply(&approved(fx, &digest), &plan, &digest).unwrap(),
        TxnState::Complete
    );
    plan
}

fn approved(fx: &Fx, digest: &str) -> Context<'static> {
    Context::new(&fx.journal).with_approval(LibraryApproval::of_plan(digest))
}

/// Drive facts as a real errors=continue drive reports them, with this
/// counter (`None`: it cannot be read).
fn counter(errors: Option<u64>) {
    super::super::fscompat::test_override::set(move |_, facts| {
        let mut f = facts.clone();
        f.fstype = "ext4".into();
        let mut options = vec![
            "data=ordered".to_string(),
            "errors=continue".into(),
            "barrier".into(),
        ];
        options.extend(errors.map(|n| format!("emuwiz:errors-count={n}")));
        f.journal_options = Some(options);
        Some(Ok(f))
    });
}

#[test]
fn a_bad_unknown_or_rising_error_counter_prevents_every_permanent_removal() {
    if !needs_cross() {
        return;
    }
    let _guard = OverrideGuard;
    for bad in [Some(1), None] {
        counter(Some(0));
        let fx = Fx::new(true);
        let plan = production_move(&fx);
        let kept = plan.retired_path.clone().unwrap();
        let ctx = Context::new(&fx.journal);
        // Known to be bad, or unknown: not even planned.
        counter(bad);
        assert!(plan_release(&ctx, &plan.txn_id).is_err(), "{bad:?}");
        // Turning bad after approval: at the start, and at the last moment.
        for at in ["begin", "before_settle"] {
            counter(Some(0));
            let release = plan_release(&ctx, &plan.txn_id).unwrap();
            let digest = plan_digest(&release);
            let mut run = approved(&fx, &digest);
            run.fault = Some(
                FaultPlan::tracing().with_hook(Point::Step { step: 1, at }, move || counter(bad)),
            );
            let state = apply(&run, &release, &digest).unwrap();
            assert!(!state.is_success(), "{bad:?} {at}: {state:?}");
            assert_eq!(read(&kept).as_ref(), Some(&fx.content), "{bad:?} {at}");
            // Recovery refuses as well while it is bad, and settles (nothing
            // was removed) once the drive is healthy again.
            run.fault = None;
            if !state.is_terminal() {
                assert!(!recover(&run, &release.txn_id).unwrap().is_terminal());
                assert!(exists(&kept));
                counter(Some(0));
                assert!(matches!(
                    recover(&run, &release.txn_id).unwrap(),
                    TxnState::Compensated { .. }
                ));
            }
            assert_eq!(read(&kept).as_ref(), Some(&fx.content));
        }
        // Healthy: the removal runs.
        counter(Some(0));
        let release = plan_release(&ctx, &plan.txn_id).unwrap();
        let digest = plan_digest(&release);
        assert_eq!(
            apply(&approved(&fx, &digest), &release, &digest).unwrap(),
            TxnState::Complete
        );
    }
}

/// The counter read for a path is the one of the filesystem the path is on.
#[test]
fn the_error_counter_belongs_to_the_paths_own_filesystem() {
    let fx = Fx::new(cross_available());
    for root in [&fx.root_a, &fx.root_b] {
        let facts = super::super::fscompat::inspect(root).unwrap();
        let dev = std::fs::metadata(root).unwrap().dev();
        let Ok(link) = std::fs::read_link(format!(
            "/sys/dev/block/{}:{}",
            libc::major(dev),
            libc::minor(dev)
        )) else {
            continue;
        };
        let name = link.file_name().unwrap().to_string_lossy().into_owned();
        let Ok(text) = std::fs::read_to_string(format!("/sys/fs/ext4/{name}/errors_count")) else {
            continue;
        };
        assert!(
            facts
                .journal_options
                .as_ref()
                .unwrap()
                .contains(&format!("emuwiz:errors-count={}", text.trim())),
            "{facts:?}"
        );
    }
}

/// Real ext4 filesystems, real ext4 errors. Runs only where
/// `scripts/qa/ouroboros-ext4-fixture.sh` made disposable filesystems (a
/// throwaway CI machine; the script refuses anywhere else):
/// `EMUWIZ_OUROBOROS_ERROR_FS=/a:/b` and `EMUWIZ_OUROBOROS_ERROR_CTL`, the
/// command that acts on `/b` (`trigger`, `repair`, `break`, `heal`).
#[test]
fn real_ext4_errors_stop_moves_and_permanent_removals() {
    let (Ok(spec), Ok(ctl)) = (
        std::env::var("EMUWIZ_OUROBOROS_ERROR_FS"),
        std::env::var("EMUWIZ_OUROBOROS_ERROR_CTL"),
    ) else {
        eprintln!("SKIPPED: no disposable ext4 fixture; real ext4 errors NOT exercised here");
        return;
    };
    let (a, b) = spec.split_once(':').unwrap();
    let (a, b) = (PathBuf::from(a), PathBuf::from(b));
    let act = move |what: &str| {
        let mut words = ctl.split(' ');
        let ok = std::process::Command::new(words.next().unwrap())
            .args(words)
            .arg(what)
            .status()
            .unwrap()
            .success();
        assert!(ok, "fixture command {what} failed");
    };
    let count = |p: &Path| -> u64 {
        super::super::fscompat::inspect(p)
            .unwrap()
            .journal_options
            .unwrap()
            .iter()
            .find_map(|o| o.strip_prefix("emuwiz:errors-count=").map(str::to_string))
            .expect("the counter is available")
            .parse()
            .unwrap()
    };
    let fixture = || {
        let mut fx = Fx::in_dirs(
            tempfile::tempdir_in(&a).unwrap(),
            tempfile::tempdir_in(&b).unwrap(),
            true,
            pattern(3 << 20, 5),
        );
        fx.journal = fx.db.path().parent().unwrap().join("journals");
        fx
    };
    // 1. The counter appears promptly, on that filesystem only.
    assert_eq!((count(&a), count(&b)), (0, 0));
    let begun = std::time::Instant::now();
    act("trigger");
    let mut seen = None;
    while begun.elapsed().as_secs() < 10 {
        if count(&b) > 0 {
            seen = Some(begun.elapsed());
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let seen = seen.expect("the kernel counted the error");
    eprintln!("errors_count rose {seen:?} after the error (command time included)");
    assert!(
        seen.as_millis() < 500,
        "slower than the removal's wait: {seen:?}"
    );
    assert_eq!(count(&a), 0, "the other drive's counter is its own");
    {
        let fx = fixture();
        let p = plan::plan_relocation_scratch_of(
            &fx.db,
            std::slice::from_ref(&fx.source),
            &fx.dest_dir,
            None,
            &RetroArchSaveLocations::default(),
        );
        assert!(p.plan.is_none());
        assert!(
            p.blockers.iter().any(|b| b.contains("filesystem error")),
            "{:?}",
            p.blockers
        );
    }
    act("repair");
    assert_eq!(count(&b), 0, "a checked and repaired drive counts from 0");

    // 2. An error during a move: the original stays, and recovery settles
    // only after the repair.
    {
        let fx = fixture();
        let p = plan::plan_relocation_scratch_of(
            &fx.db,
            std::slice::from_ref(&fx.source),
            &fx.dest_dir,
            None,
            &RetroArchSaveLocations::default(),
        );
        let (plan, digest) = (p.plan.unwrap(), p.digest.unwrap());
        let mut run = approved(&fx, &digest);
        let hook = act.clone();
        run.fault = Some(FaultPlan::tracing().with_hook(
            Point::Step {
                step: 4,
                at: "begin",
            },
            move || {
                hook("trigger");
                std::thread::sleep(std::time::Duration::from_millis(500));
            },
        ));
        let state = apply(&run, &plan, &digest).unwrap();
        assert!(matches!(state, TxnState::Blocked { .. }), "{state:?}");
        assert_eq!(read(&fx.source).as_ref(), Some(&fx.content));
        run.fault = None;
        assert!(!recover(&run, &plan.txn_id).unwrap().is_terminal());
        act("repair");
        assert!(recover(&run, &plan.txn_id).unwrap().is_terminal());
        assert_eq!(read(&fx.catalogue_path()).as_ref(), Some(&fx.content));
        assert_eq!(read(&fx.source).as_ref(), Some(&fx.content));
    }

    // 3. An error at the last moment before a permanent removal, then a drive
    // that stops returning data: nothing is removed either time.
    {
        let fx = fixture();
        let plan = production_move(&fx);
        let kept = plan.retired_path.clone().unwrap();
        let ctx = Context::new(&fx.journal);
        let release = plan_release(&ctx, &plan.txn_id).unwrap();
        let digest = plan_digest(&release);
        let mut run = approved(&fx, &digest);
        let hook = act.clone();
        run.fault = Some(FaultPlan::tracing().with_hook(
            Point::Step {
                step: 1,
                at: "before_settle",
            },
            // No wait here: the engine's own wait has to be enough.
            move || hook("trigger"),
        ));
        let state = apply(&run, &release, &digest).unwrap();
        assert!(!state.is_success(), "{state:?}");
        assert_eq!(read(&kept).as_ref(), Some(&fx.content));
        act("repair");
        run.fault = None;
        assert!(recover(&run, &release.txn_id).unwrap().is_terminal());
        assert_eq!(read(&kept).as_ref(), Some(&fx.content));

        // The device is cut off straight after a completed move: whatever was
        // not written out is lost with the unmount. The moved file is not.
        {
            let fx = fixture();
            let plan = production_move(&fx);
            act("break");
            act("heal");
            act("repair");
            assert_eq!(
                super::super::fsops::device_sha256(&plan.destination_path).unwrap(),
                plan.source_identity.freshness.as_ref().unwrap().sha256
            );
        }

        let release = plan_release(&ctx, &plan.txn_id).unwrap();
        let digest = plan_digest(&release);
        let mut run = approved(&fx, &digest);
        let hook = act.clone();
        run.fault = Some(FaultPlan::tracing().with_hook(
            Point::Step {
                step: 1,
                at: "begin",
            },
            move || hook("break"),
        ));
        let state = apply(&run, &release, &digest);
        assert!(!matches!(state, Ok(TxnState::Complete)), "{state:?}");
        assert_eq!(
            read(&kept).as_ref(),
            Some(&fx.content),
            "the only readable copy is kept"
        );
        act("heal");
        act("repair");
        run.fault = None;
        let state = recover(&run, &release.txn_id).unwrap();
        assert!(state.is_terminal(), "{state:?}");

        // 4. Killed between removing the file and recording it, then
        // finished on the healthy drive.
        let release = plan_release(&ctx, &plan.txn_id).unwrap();
        let digest = plan_digest(&release);
        let mut run = approved(&fx, &digest);
        run.fault = Some(FaultPlan::at(
            Point::Step {
                step: 1,
                at: "after_unlink",
            },
            Action::Crash,
        ));
        assert!(matches!(
            apply(&run, &release, &digest),
            Err(EngineError::Crashed(_))
        ));
        run.fault = None;
        assert_eq!(recover(&run, &release.txn_id).unwrap(), TxnState::Complete);
        assert!(!exists(&kept));
        assert_eq!(
            super::super::fsops::device_sha256(&plan.destination_path)
                .unwrap()
                .to_vec(),
            plan.source_identity
                .freshness
                .as_ref()
                .unwrap()
                .sha256
                .to_vec()
        );
    }
}

// ---- saved progress at the destination, and since planning ---------------------

/// A game of the same name at the destination, or a save already there, would
/// share or take over progress: refused at planning and again at Apply.
#[test]
fn saved_progress_never_mixes_with_another_game_at_the_destination() {
    let beside = |set: &mut Set, name: &str| -> PathBuf {
        let other = set.fx.dest_dir.join(name);
        std::fs::write(&other, pattern(4096, 8)).unwrap();
        let root = set.fx.root_b.clone();
        let folder = set
            .fx
            .db
            .list_source_folders()
            .unwrap()
            .into_iter()
            .find(|f| f.path == root)
            .unwrap()
            .id;
        let archive = catalogued(&other, &root);
        set.fx.db.upsert_archive(folder, &root, &archive).unwrap();
        other
    };
    let refused = |set: &Set, text: &str| {
        let p = set.preview(std::slice::from_ref(&set.cue));
        assert!(p.plan.is_none());
        assert!(
            p.blockers.iter().any(|b| b.contains(text)),
            "{:?}",
            p.blockers
        );
    };
    // Planned first, then the other game or save appears.
    let mut set = Set::new(false);
    let (plan, digest) = set.plan();
    let other = beside(&mut set, "Quest.nes");
    refused(&set, "would share this game's saved progress");
    assert!(apply(&set.fx.ctx(), &plan, &digest).unwrap() != TxnState::Complete);
    set.assert_at_source("a game of the same name appeared");
    assert!(exists(&other));
    // Also while a scan still has that game as missing.
    let mut set = Set::new(false);
    beside(&mut set, "Quest.nes");
    set.fx
        .sql()
        .execute(
            "UPDATE archives SET last_verified_missing_at='t' WHERE id<>?1",
            [set.id],
        )
        .unwrap();
    refused(&set, "would share this game's saved progress");
    // A longer name that only starts the same way is another game's.
    let mut set = Set::new(false);
    beside(&mut set, "Quest 2.nes");
    set.plan();
    // One whose own save names include the one brought, and at the source one
    // whose save would be taken for this game's.
    let mut set = Set::new(false);
    let numbered = set.files[3].with_file_name("Quest.2.srm");
    std::fs::write(&numbered, pattern(8192, 4)).unwrap();
    beside(&mut set, "Quest.2.nes");
    refused(&set, "would share this game's saved progress");
    let set = Set::new(false);
    let numbered = set.files[3].with_file_name("Quest.2.srm");
    let other = set.fx.source.with_file_name("Quest.2.nes");
    std::fs::write(&numbered, pattern(8192, 4)).unwrap();
    std::fs::write(&other, pattern(4096, 5)).unwrap();
    let mut set = set;
    let root = set.fx.root_a.clone();
    let folder = set
        .fx
        .db
        .list_source_folders()
        .unwrap()
        .into_iter()
        .find(|f| f.path == root)
        .unwrap()
        .id;
    let archive = catalogued(&other, &root);
    set.fx.db.upsert_archive(folder, &root, &archive).unwrap();
    refused(&set, "another game in this folder may own");
    // A save RetroArch keeps in a folder below the destination, by core.
    let set = Set::new(false);
    let core = set.fx.dest_dir.join("Nestopia");
    std::fs::create_dir(&core).unwrap();
    std::fs::write(core.join("Quest.srm"), pattern(8192, 9)).unwrap();
    refused(&set, "already at the destination");
    // One it keeps elsewhere, by the destination folder's name.
    let set = Set::new(false);
    let saves = set.fx.root_a.parent().unwrap().join("saves");
    let locations = RetroArchSaveLocations {
        directories: vec![saves.clone()],
        ..Default::default()
    };
    let to = set.fx.root_b.join("famicom");
    for dir in [&to, &saves.join("famicom")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let preview = || {
        plan::plan_relocation_scratch_of(
            &set.fx.db,
            std::slice::from_ref(&set.cue),
            &to,
            Some(&set.fx.auth),
            &locations,
        )
    };
    let planned = preview();
    assert!(planned.blockers.is_empty(), "{:?}", planned.blockers);
    std::fs::write(saves.join("famicom/Quest.srm"), pattern(8192, 9)).unwrap();
    let p = preview();
    assert!(
        p.blockers.iter().any(|b| b.contains("choose a")),
        "{:?}",
        p.blockers
    );
    plan::TEST_SAVE_LOCATIONS.with(|l| *l.borrow_mut() = locations.clone());
    let state = apply(
        &set.fx.ctx(),
        &planned.plan.unwrap(),
        &planned.digest.unwrap(),
    )
    .unwrap();
    plan::TEST_SAVE_LOCATIONS.with(|l| *l.borrow_mut() = Default::default());
    assert!(matches!(state, TxnState::Compensated { .. }), "{state:?}");
    set.assert_at_source("a save by the destination folder's name");
    // A save that is already there, for a game that brings none.
    let set = Set::new(false);
    std::fs::remove_file(&set.files[3]).unwrap();
    let stray = set.fx.dest_dir.join("Quest.srm");
    std::fs::write(&stray, pattern(8192, 9)).unwrap();
    refused(&set, "already at the destination");
    assert_eq!(read(&stray), Some(pattern(8192, 9)));
}

/// A first save made between the preview and Apply is never left behind.
#[test]
fn progress_made_since_planning_stops_the_move() {
    let set = Set::new(false);
    std::fs::remove_file(&set.files[3]).unwrap();
    let p = set.preview(std::slice::from_ref(&set.cue));
    let (plan, digest) = (p.plan.unwrap(), p.digest.unwrap());
    std::fs::write(&set.files[3], &set.content[3]).unwrap();
    let state = apply(&set.fx.ctx(), &plan, &digest).unwrap();
    assert!(matches!(state, TxnState::Compensated { .. }), "{state:?}");
    set.assert_at_source("a save appeared after planning");
    let (plan, digest) = set.plan();
    assert_eq!(
        apply(&set.fx.ctx(), &plan, &digest).unwrap(),
        TxnState::Complete
    );
    set.assert_at_destination("planned again");
}

/// A first save made while an interrupted copy waits for Recover is not left
/// behind: the move is put back, with the save beside its game.
#[test]
fn progress_made_before_recovery_puts_the_move_back() {
    if !needs_cross() {
        return;
    }
    let set = Set::new(true);
    std::fs::remove_file(&set.files[3]).unwrap();
    let p = set.preview(std::slice::from_ref(&set.cue));
    let (plan, digest) = (p.plan.unwrap(), p.digest.unwrap());
    let copy = plan
        .steps
        .iter()
        .position(|s| matches!(s, Step::CopyToStaging { .. }))
        .unwrap();
    let f = FaultPlan::at(
        Point::Step {
            step: copy,
            at: "begin",
        },
        Action::Crash,
    );
    assert!(apply(&set.fx.ctx_f(&f), &plan, &digest).is_err());
    std::fs::write(&set.files[3], &set.content[3]).unwrap();
    let state = recover(&set.fx.ctx(), &plan.txn_id).unwrap();
    assert!(matches!(state, TxnState::Compensated { .. }), "{state:?}");
    set.assert_at_source("a save made before recovery");
}

// ---- from a normal library scan ------------------------------------------------

/// A game found by a normal scan, never an entry made by the test: scan ->
/// readiness -> move -> rescan -> Undo -> move -> free space -> rescan.
fn scanned_journey(
    cross: bool,
    folder: &str,
    entries: &[&str],
    pick: &str,
    files: &[(String, Vec<u8>)],
) {
    use crate::launch::evidence_bridge::launch_content_ref_for_unmounted;
    let why = format!("{folder}/{pick} cross={cross}");
    let mut fx = Fx::new(cross);
    let (from, to) = (fx.root_a.join(folder), fx.root_b.join(folder));
    for dir in [&from, &to] {
        std::fs::create_dir_all(dir).unwrap();
    }
    for (name, bytes) in files {
        std::fs::write(from.join(name), bytes).unwrap();
    }
    let config = crate::Config {
        configured_source_roots: Some(vec![fx.root_a.clone(), fx.root_b.clone()]),
        source_folders: vec![fx.root_a.clone(), fx.root_b.clone()],
        mount_root: fx.root_a.parent().unwrap().join("mount"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    // Every entry of the two folders, as (id, path, missing).
    let rows = |fx: &mut Fx| {
        crate::scan_and_persist(&mut fx.db, &config, "test").unwrap();
        let mut rows: Vec<_> = fx
            .db
            .load_archives()
            .unwrap()
            .into_iter()
            .filter(|r| r.absolute_path.parent().unwrap().ends_with(folder))
            .map(|r| (r.id, r.absolute_path, r.last_verified_missing_at.is_some()))
            .collect();
        rows.sort();
        rows
    };
    let first = rows(&mut fx);
    let mut listed: Vec<_> = first.iter().map(|r| r.1.clone()).collect();
    listed.sort();
    let mut expected: Vec<_> = entries.iter().map(|e| from.join(e)).collect();
    expected.sort();
    assert_eq!(listed, expected, "{why}: scanned entries");
    let at = |dir: &Path| -> Vec<_> {
        first
            .iter()
            .map(|(id, path, _)| (*id, dir.join(path.file_name().unwrap()), false))
            .collect()
    };
    let whole = |here: &Path, gone: &Path, when: &str| {
        for (name, bytes) in files {
            assert_eq!(
                read(&here.join(name)).as_ref(),
                Some(bytes),
                "{why} {when}: {name}"
            );
            assert!(
                !exists(&gone.join(name)),
                "{why} {when}: {name} left behind"
            );
        }
        for entry in entries {
            let sheet = here.join(entry);
            let content =
                launch_content_ref_for_unmounted(crate::ArchiveKind::DirectGameImage, &sheet)
                    .unwrap();
            let withheld = folder == "dreamcast" && entry.ends_with(".cue");
            assert_eq!(
                content.resolved_path,
                (!withheld).then_some(sheet),
                "{why} {when}: {}",
                content.provenance
            );
        }
    };
    whole(&from, &to, "scanned");
    let relocate = |fx: &Fx| {
        let p = plan::plan_relocation_scratch_of(
            &fx.db,
            &[from.join(pick)],
            &to,
            Some(&fx.auth),
            &RetroArchSaveLocations::default(),
        );
        assert!(p.blockers.is_empty(), "{why}: {:?}", p.blockers);
        assert_eq!(p.files.len(), files.len(), "{why}: {:?}", p.files);
        let (plan, digest) = (p.plan.unwrap(), p.digest.unwrap());
        assert_eq!(
            apply(&fx.ctx(), &plan, &digest).unwrap(),
            TxnState::Complete,
            "{why}"
        );
        plan
    };
    let plan = relocate(&fx);
    whole(&to, &from, "moved");
    assert_eq!(rows(&mut fx), at(&to), "{why}: rescan after the move");
    let undo = plan_undo(&fx.ctx(), &plan.txn_id).unwrap();
    assert_eq!(
        apply_undo(&fx.ctx(), &undo, &plan_digest(&undo)).unwrap(),
        TxnState::Complete,
        "{why}"
    );
    whole(&from, &to, "undone");
    assert_eq!(rows(&mut fx), at(&from), "{why}: rescan after Undo");
    if !cross {
        return;
    }
    let plan = relocate(&fx);
    assert_eq!(rows(&mut fx), at(&to), "{why}: rescan before freeing space");
    let release = plan_release(&fx.ctx(), &plan.txn_id).unwrap();
    assert_eq!(
        apply(&fx.ctx(), &release, &plan_digest(&release)).unwrap(),
        TxnState::Complete,
        "{why}"
    );
    assert!(retained(&fx.ctx()).iter().all(|r| r.txn_id != plan.txn_id));
    assert!(undo_available(&fx.ctx(), &plan.txn_id).is_err(), "{why}");
    whole(&to, &from, "freed");
    assert_eq!(rows(&mut fx), at(&to), "{why}: rescan after freeing space");
}

fn scanned_journeys(cross: bool) {
    use crate::database::disc_sheet_tests::discs;
    for (folder, disc) in discs() {
        let mut files = disc.files.clone();
        files.push((
            Path::new(disc.sheet)
                .with_extension("srm")
                .display()
                .to_string(),
            pattern(8192, 3),
        ));
        scanned_journey(cross, folder, &[disc.sheet], disc.sheet, &files);
    }
    // Two Saturn discs of one game and the playlist that names them.
    let saturn = discs().remove(0).1;
    let mut files = Vec::new();
    for disc in ["1", "2"] {
        for (name, bytes) in &saturn.files {
            let renamed =
                |text: &str| text.replace("Ring (USA)", &format!("Ring (USA) (Disc {disc})"));
            let mut bytes = match name.ends_with(".cue") {
                true => renamed(std::str::from_utf8(bytes).unwrap()).into_bytes(),
                false => bytes.clone(),
            };
            if !name.ends_with(".cue") {
                bytes[0] = disc.as_bytes()[0];
            }
            files.push((renamed(name), bytes));
        }
    }
    let discs = ["Ring (USA) (Disc 1).cue", "Ring (USA) (Disc 2).cue"];
    files.push((
        "Ring (USA).m3u".into(),
        format!("{}\n{}\n", discs[0], discs[1]).into_bytes(),
    ));
    scanned_journey(cross, "saturn", &discs, "Ring (USA).m3u", &files);
}

#[test]
fn scanned_disc_games_move_and_undo_on_one_drive() {
    scanned_journeys(false);
}

#[test]
fn scanned_disc_games_move_undo_and_free_space_between_drives() {
    if needs_cross() {
        scanned_journeys(true);
    }
}

/// O8: a game with no save yet that RetroArch has open is not moved (its
/// first save would land in the old folder); when RetroArch is open but
/// EmuWiz cannot tell which game, the move goes ahead with a notice; where
/// RetroArch keeps saves in its own folder, nothing changes.
#[test]
fn a_game_retroarch_has_open_without_a_save_yet_is_not_moved() {
    let set = Set::new(false);
    std::fs::remove_file(&set.files[3]).unwrap();
    // RetroArch keeps a first save beside the game and has this one loaded.
    let loaded = RetroArchSaveLocations {
        retroarch_running: true,
        retroarch_open: vec![set.cue.clone()],
        first_save_beside: true,
        ..Default::default()
    };
    let cannot_tell = RetroArchSaveLocations {
        retroarch_open: vec![PathBuf::from("/elsewhere/Other.sfc")],
        ..loaded.clone()
    };
    let preview = |saves: &RetroArchSaveLocations| {
        plan::plan_relocation_scratch_of(
            &set.fx.db,
            std::slice::from_ref(&set.cue),
            &set.fx.dest_dir,
            Some(&set.fx.auth),
            saves,
        )
    };

    let p = preview(&loaded);
    assert!(
        p.blockers.iter().any(|b| b == plan::FIRST_SAVE_LOADED),
        "{:?}",
        p.blockers
    );

    let p = preview(&cannot_tell);
    assert!(p.blockers.is_empty(), "{:?}", p.blockers);
    assert!(
        p.effects.iter().any(|e| e == plan::FIRST_SAVE_MAYBE),
        "{:?}",
        p.effects
    );

    // Every profile keeps saves in its own folder: a first save never lands
    // beside the game, so a move never strands it. Discovery lists only a
    // save folder that is there (one gone by the move is refused as a drive
    // that went away), so the folder is made.
    let own_folder = set.fx.root_a.parent().unwrap().join("saves");
    std::fs::create_dir_all(&own_folder).unwrap();
    let own = RetroArchSaveLocations {
        directories: vec![own_folder],
        first_save_beside: false,
        ..loaded.clone()
    };
    let p = preview(&own);
    assert!(p.blockers.is_empty(), "{:?}", p.blockers);

    // Loaded between the preview and Apply: refused then, nothing moved.
    let p = preview(&RetroArchSaveLocations::default());
    let (plan, digest) = (p.plan.unwrap(), p.digest.unwrap());
    plan::TEST_SAVE_LOCATIONS.with(|l| *l.borrow_mut() = loaded.clone());
    let state = apply(&set.fx.ctx(), &plan, &digest);
    plan::TEST_SAVE_LOCATIONS.with(|l| *l.borrow_mut() = Default::default());
    assert!(!matches!(state, Ok(TxnState::Complete)), "{state:?}");
    for i in 0..3 {
        assert_eq!(read(&set.files[i]).as_ref(), Some(&set.content[i]), "{i}");
        assert!(!exists(&set.moved(i)), "{i} moved");
    }
}

/// O8 (reviewer C B3): an Undo that takes saves back is refused while
/// RetroArch runs, as the move is; an Undo of a game without saves while
/// RetroArch is open but cannot be read says so in its preview.
#[test]
fn undo_that_takes_saves_back_waits_for_retroarch_to_close() {
    let set = Set::new(false);
    let (plan, digest) = set.plan();
    assert_eq!(
        apply(&set.fx.ctx(), &plan, &digest).unwrap(),
        TxnState::Complete
    );
    assert!(exists(&set.moved(3)), "the save moved with the game");
    let running = RetroArchSaveLocations {
        retroarch_running: true,
        first_save_beside: true,
        ..Default::default()
    };
    plan::TEST_SAVE_LOCATIONS.with(|l| *l.borrow_mut() = running.clone());
    let refused = plan_undo(&set.fx.ctx(), &plan.txn_id);
    plan::TEST_SAVE_LOCATIONS.with(|l| *l.borrow_mut() = Default::default());
    let why = refused.unwrap_err();
    assert!(why.contains("RetroArch is running"), "{why}");
    assert!(
        exists(&set.moved(3)) && !exists(&set.files[3]),
        "nothing moved"
    );

    let set = Set::new(false);
    std::fs::remove_file(&set.files[3]).unwrap();
    let p = set.preview(std::slice::from_ref(&set.cue));
    let (plan, digest) = (p.plan.unwrap(), p.digest.unwrap());
    assert_eq!(
        apply(&set.fx.ctx(), &plan, &digest).unwrap(),
        TxnState::Complete
    );
    plan::TEST_SAVE_LOCATIONS.with(|l| *l.borrow_mut() = running.clone());
    let undo = plan_undo(&set.fx.ctx(), &plan.txn_id);
    plan::TEST_SAVE_LOCATIONS.with(|l| *l.borrow_mut() = Default::default());
    let undo = undo.unwrap();
    assert!(
        undo.effects
            .iter()
            .any(|e| e == plan::FIRST_SAVE_MAYBE_UNDO),
        "{:?}",
        undo.effects
    );
}

/// O8 (reviewer C): an interrupted Undo resumed after a first save appeared
/// at the new place looks again and leaves nothing behind.
#[test]
fn a_resumed_undo_looks_again_for_a_save_made_meanwhile() {
    let set = Set::new(false);
    std::fs::remove_file(&set.files[3]).unwrap();
    let p = set.preview(std::slice::from_ref(&set.cue));
    let (plan, digest) = (p.plan.unwrap(), p.digest.unwrap());
    assert_eq!(
        apply(&set.fx.ctx(), &plan, &digest).unwrap(),
        TxnState::Complete
    );
    let undo = plan_undo(&set.fx.ctx(), &plan.txn_id).unwrap();
    let step = undo
        .steps
        .iter()
        .position(|s| matches!(s, Step::CommitCatalogue { .. }))
        .expect("an Undo commits the catalogue");
    let f = FaultPlan::at(Point::Step { step, at: "begin" }, Action::Crash);
    assert!(apply_undo(&set.fx.ctx_f(&f), &undo, &plan_digest(&undo)).is_err());
    let first_save = set.moved(3);
    std::fs::write(&first_save, pattern(8192, 9)).unwrap();
    let state = recover(&set.fx.ctx(), &undo.txn_id);
    assert!(!matches!(state, Ok(TxnState::Complete)), "{state:?}");
    assert_eq!(read(&first_save), Some(pattern(8192, 9)), "save untouched");
    assert!(!exists(&set.files[3]), "nothing written at the old place");
}

/// A moved game without a save, then progress saved at its new place.
fn moved_then_played(cross: bool) -> (Set, Plan, PathBuf) {
    let set = Set::new(cross);
    std::fs::remove_file(&set.files[3]).unwrap();
    let p = set.preview(std::slice::from_ref(&set.cue));
    assert!(p.blockers.is_empty(), "{:?}", p.blockers);
    let (plan, digest) = (p.plan.unwrap(), p.digest.unwrap());
    assert_eq!(
        apply(&set.fx.ctx(), &plan, &digest).unwrap(),
        TxnState::Complete
    );
    let first_save = set.moved(3);
    std::fs::write(&first_save, pattern(8192, 7)).unwrap();
    (set, plan, first_save)
}

/// Owner 2026-12-22: Undo brings progress saved at the new place since the
/// move back with the game (RetroArch closed, the save certainly the
/// game's); never over an existing save at the old place, and never across
/// drives yet: then the game stays, both files kept, Undo stays offered.
#[test]
fn undo_brings_a_save_made_since_the_move_back_with_the_game() {
    // A carried save the plan points anywhere else is refused unchanged.
    let (set, plan, first_save) = moved_then_played(false);
    let mut forged = plan_undo(&set.fx.ctx(), &plan.txn_id).unwrap();
    let elsewhere = set.files[3].with_file_name("Other.srm");
    forged.companions.last_mut().unwrap().source_path = elsewhere.clone();
    let state = apply_undo(&set.fx.ctx(), &forged, &plan_digest(&forged));
    assert!(!matches!(state, Ok(TxnState::Complete)), "{state:?}");
    assert!(!exists(&elsewhere) && exists(&first_save) && exists(&set.moved(0)));

    let (set, plan, first_save) = moved_then_played(false);
    let undo = plan_undo(&set.fx.ctx(), &plan.txn_id).unwrap();
    assert!(
        undo.effects
            .iter()
            .any(|e| e.contains("progress saved since")),
        "{:?}",
        undo.effects
    );
    assert_eq!(
        apply_undo(&set.fx.ctx(), &undo, &plan_digest(&undo)).unwrap(),
        TxnState::Complete
    );
    assert!(exists(&set.cue) && !exists(&set.moved(0)));
    assert_eq!(
        read(&set.files[3]),
        Some(pattern(8192, 7)),
        "save came back"
    );
    assert!(!exists(&first_save));

    // An older save at the old place: nothing moves or is overwritten.
    let (set, plan, first_save) = moved_then_played(false);
    std::fs::write(&set.files[3], pattern(8192, 4)).unwrap();
    let why = plan_undo(&set.fx.ctx(), &plan.txn_id).unwrap_err();
    assert!(
        why.contains("never overwritten") && why.contains("History"),
        "{why}"
    );
    assert_eq!(read(&set.files[3]), Some(pattern(8192, 4)));
    assert_eq!(read(&first_save), Some(pattern(8192, 7)));
    assert!(exists(&set.moved(0)));

    // Moved to another drive: kept, named.
    if needs_cross() {
        let (set, plan, first_save) = moved_then_played(true);
        let why = plan_undo(&set.fx.ctx(), &plan.txn_id).unwrap_err();
        assert!(why.contains("another drive"), "{why}");
        assert_eq!(read(&first_save), Some(pattern(8192, 7)));
        assert!(!exists(&set.files[3]));
    }
}

/// ORACLE point 4: RetroArch is read again when the Undo starts. An Undo
/// prepared while it was closed, run after it started, moves nothing.
/// An Undo prepared before a save appeared is refused, nothing changed.
#[test]
fn a_prepared_undo_rechecks_retroarch_and_saves_when_it_starts() {
    let (set, plan, first_save) = moved_then_played(false);
    let undo = plan_undo(&set.fx.ctx(), &plan.txn_id).unwrap();
    plan::TEST_SAVE_LOCATIONS.with(|l| {
        *l.borrow_mut() = RetroArchSaveLocations {
            retroarch_running: true,
            ..Default::default()
        }
    });
    let state = apply_undo(&set.fx.ctx(), &undo, &plan_digest(&undo));
    plan::TEST_SAVE_LOCATIONS.with(|l| *l.borrow_mut() = Default::default());
    assert!(!matches!(state, Ok(TxnState::Complete)), "{state:?}");
    assert_eq!(read(&first_save), Some(pattern(8192, 7)));
    assert!(exists(&set.moved(0)) && !exists(&set.files[3]));

    let (set, plan, first_save) = moved_then_played(false);
    std::fs::remove_file(&first_save).unwrap();
    let undo = plan_undo(&set.fx.ctx(), &plan.txn_id).unwrap();
    std::fs::write(&first_save, pattern(8192, 7)).unwrap();
    let state = apply_undo(&set.fx.ctx(), &undo, &plan_digest(&undo));
    assert!(!matches!(state, Ok(TxnState::Complete)), "{state:?}");
    assert_eq!(read(&first_save), Some(pattern(8192, 7)));
    assert!(!exists(&set.files[3]));
}

/// ORACLE point 1: an Undo carrying a newer save crashes at the start of
/// every step; after Recover the game and that save are always on the same
/// side, the save's bytes unchanged.
#[test]
fn a_carrying_move_undo_crashed_at_any_step_keeps_game_and_save_together() {
    let steps = {
        let (set, plan, _) = moved_then_played(false);
        plan_undo(&set.fx.ctx(), &plan.txn_id).unwrap().steps.len()
    };
    for step in 0..steps {
        let (set, plan, first_save) = moved_then_played(false);
        let undo = plan_undo(&set.fx.ctx(), &plan.txn_id).unwrap();
        let f = FaultPlan::at(Point::Step { step, at: "begin" }, Action::Crash);
        let _ = apply_undo(&set.fx.ctx_f(&f), &undo, &plan_digest(&undo));
        let _ = recover(&set.fx.ctx(), &undo.txn_id);
        let back = exists(&set.cue);
        assert_eq!(
            back,
            !exists(&set.moved(0)),
            "step {step}: game in one place"
        );
        let (here, gone) = if back {
            (&set.files[3], &first_save)
        } else {
            (&first_save, &set.files[3])
        };
        assert_eq!(
            read(here),
            Some(pattern(8192, 7)),
            "step {step}: save with game"
        );
        assert!(!exists(gone), "step {step}: no second copy");
    }
}

fn history_of(fx: &Fx) -> PathBuf {
    fx.db
        .path()
        .parent()
        .unwrap()
        .join(crate::dat::rename_apply::journal::RENAME_TRANSACTIONS_DIRECTORY)
}

/// Moving a game does not take a name an unfinished Undo needs: refused in
/// the preview, and directly before the first write for an older preview.
#[test]
fn a_move_does_not_take_a_name_an_unfinished_undo_needs() {
    use crate::dat::rom_organisation::rename_guard_tests::{finish_undo, unfinished_undo};
    let fx = Fx::new(false);
    let (plan, digest) = fx.plan();
    let history = history_of(&fx);
    let now = fx.root_b.join("nes").join("Renamed.nes");
    let mut undo = unfinished_undo(&history, &plan.destination_path, &now);

    let late = fx.preview(&fx.source, &fx.dest_dir);
    assert!(late.plan.is_none());
    assert!(
        late.blockers
            .iter()
            .any(|why| why.contains("is the old name")),
        "{:?}",
        late.blockers
    );
    let refused = apply(&fx.ctx(), &plan, &digest);
    assert!(
        !matches!(refused, Ok(TxnState::Complete)),
        "it has to refuse: {refused:?}"
    );
    assert_eq!(read(&fx.source).as_ref(), Some(&fx.content));
    assert!(!exists(&plan.destination_path));

    finish_undo(&history, &mut undo);
    let (plan, digest) = fx.plan();
    assert_eq!(
        apply(&fx.ctx(), &plan, &digest).unwrap(),
        TxnState::Complete
    );
}

/// A damaged History record does not stop a move, but the preview says it;
/// an Undo that starts after the first check still keeps its name.
#[test]
fn a_move_names_a_damaged_record_and_asks_again_before_the_rename() {
    use crate::dat::rom_organisation::rename_guard_tests::unfinished_undo;
    let fx = Fx::new(false);
    let history = history_of(&fx);
    std::fs::create_dir_all(&history).unwrap();
    std::fs::write(history.join("zz-damaged.json"), b"{ not a journal").unwrap();
    let preview = fx.preview(&fx.source, &fx.dest_dir);
    let (plan, digest) = (preview.plan.unwrap(), preview.digest.unwrap());
    assert!(
        preview
            .effects
            .iter()
            .any(|line| line.contains("could not be read")),
        "{:?}",
        preview.effects
    );
    let step = plan
        .steps
        .iter()
        .position(|step| matches!(step, Step::Rename { to, .. } if *to == plan.destination_path))
        .unwrap();
    let (wanted, now) = (
        plan.destination_path.clone(),
        fx.root_b.join("nes/Renamed.nes"),
    );
    let mut ctx = fx.ctx();
    ctx.fault = Some(FaultPlan::tracing().with_hook(
        Point::Step {
            step,
            at: "before_rename",
        },
        move || {
            unfinished_undo(&history, &wanted, &now);
        },
    ));
    let state = apply(&ctx, &plan, &digest);
    assert!(!matches!(state, Ok(TxnState::Complete)), "{state:?}");
    assert!(!exists(&plan.destination_path));
    assert_eq!(read(&fx.source).as_ref(), Some(&fx.content));
}

/// The kept originals of a move are not removed for good while an Undo that
/// held this game back still needs it; other games' Undos do not matter, and
/// it ends with that Undo.
#[test]
fn kept_originals_stay_while_an_unfinished_undo_needs_the_game() {
    use super::super::release::unfinished_renames;
    use crate::dat::rom_organisation::rename_guard_tests::{finish_undo, unfinished_undo};
    let fx = Fx::new(false);
    let history = history_of(&fx);
    let catalogue = fx.db.path().to_path_buf();
    let ours = [fx.source.clone()];
    let nes = fx.root_a.join("nes");
    unfinished_undo(&history, &nes.join("Else.nes"), &nes.join("Else now.nes"));
    unfinished_renames(&catalogue, &ours).unwrap();
    let mut undo = unfinished_undo(&history, &nes.join("Old Name.nes"), &fx.source);
    let why = unfinished_renames(&catalogue, &ours).unwrap_err();
    assert!(
        why.contains("an earlier Undo still needs") && why.contains("nothing was removed"),
        "{why}"
    );
    finish_undo(&history, &mut undo);
    unfinished_renames(&catalogue, &ours).unwrap();
}

/// ORACLE (2026-12-24): Organise's save guard sends a game with saves beside
/// it to "Move a game between library folders". That move takes the game
/// into a system folder of the SAME library folder, with its save beside it.
#[test]
fn a_move_within_the_same_library_folder_takes_the_save_beside_the_game_along() {
    let set = Set::new(false);
    let system = set.fx.root_a.join("Sony - PlayStation");
    std::fs::create_dir_all(&system).unwrap();
    let p = plan::plan_relocation_scratch_of(
        &set.fx.db,
        std::slice::from_ref(&set.cue),
        &system,
        Some(&set.fx.auth),
        &RetroArchSaveLocations::default(),
    );
    assert!(p.blockers.is_empty(), "{:?}", p.blockers);
    assert_eq!(
        p.files.len(),
        4,
        "the game, its tracks and its save: {:?}",
        p.files
    );
    let (plan, digest) = (p.plan.unwrap(), p.digest.unwrap());
    assert_eq!(
        apply(&set.fx.ctx(), &plan, &digest).unwrap(),
        TxnState::Complete
    );
    for (file, content) in set.files.iter().zip(&set.content) {
        let there = system.join(file.file_name().unwrap());
        assert_eq!(read(&there).as_ref(), Some(content), "{}", there.display());
        assert!(!exists(file), "{} left behind", file.display());
    }
}

//! Synthetic temp databases only. Every refusal must leave rows and files untouched.
archivefs_core::install_test_environment!();

use archivefs_core::catalogue_health::{
    DuplicateProof, FORGET_PLAN_STALE, MissingClassification as C,
};
use archivefs_core::{Archive, Config, Database, scan_and_persist};
use rusqlite::Connection;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

struct F {
    temp: TempDir,
    db: Database,
    roots: Vec<PathBuf>,
}
impl F {
    fn new(names: &[&str]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let roots: Vec<_> = names.iter().map(|n| temp.path().join(n)).collect();
        for r in &roots {
            fs::create_dir_all(r).unwrap();
        }
        let mut db = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
        db.register_source_folders(&roots).unwrap();
        Self { temp, db, roots }
    }
    fn sql(&self) -> Connection {
        Connection::open(self.db.path()).unwrap()
    }
    fn add(&mut self, source: usize, rel: &str) -> (i64, PathBuf) {
        let path = self.roots[source].join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"rom bytes").unwrap();
        let archive = Archive::from_path_in_root(&path, &self.roots[source]).unwrap();
        let sid = self
            .db
            .list_source_folders()
            .unwrap()
            .iter()
            .find(|s| s.path == self.roots[source])
            .unwrap()
            .id;
        let id = self
            .db
            .upsert_archive(sid, &self.roots[source], &archive)
            .unwrap()
            .archive_id;
        (id, path)
    }
    fn scan(&mut self) {
        scan_and_persist(
            &mut self.db,
            &Config {
                configured_source_roots: Some(self.roots.clone()),
                source_folders: self.roots.clone(),
                mount_root: self.temp.path().join("mounts"),
                ratarmount_bin: "ratarmount".into(),
                master_rom_root: None,
            },
            "fixture",
        )
        .unwrap();
    }
    fn plan(&self) -> archivefs_core::catalogue_health::ForgetMissingPlan {
        self.db
            .preview_forget_confirmed_missing(&self.roots)
            .unwrap()
    }
    fn class(&self, id: i64) -> Option<C> {
        self.plan()
            .entries
            .iter()
            .find(|e| e.archive_id == id)
            .map(|e| e.classification)
    }
    fn count(&self) -> i64 {
        self.sql()
            .query_row("SELECT count(*) FROM archives", [], |r| r.get(0))
            .unwrap()
    }
    /// One source, scanned, then `gone.zip` deleted and scanned again: confirmed missing.
    fn confirmed() -> (Self, i64, i64, PathBuf) {
        let mut f = Self::new(&["games"]);
        let (gone, gp) = f.add(0, "gone.zip");
        let (kept, _) = f.add(0, "kept.zip");
        f.scan();
        fs::remove_file(&gp).unwrap();
        f.scan();
        (f, gone, kept, gp)
    }
    fn files(&self) -> Vec<PathBuf> {
        fn walk(p: &Path, out: &mut Vec<PathBuf>) {
            for e in fs::read_dir(p).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.push(p);
                }
            }
        }
        let mut out = Vec::new();
        for r in self.roots.iter().filter(|r| r.is_dir()) {
            walk(r, &mut out);
        }
        out.sort();
        out
    }
    fn receipts(&self) -> Vec<PathBuf> {
        fs::read_dir(self.temp.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().contains("forget-missing"))
            .collect()
    }
}

#[test]
fn healthy_scan_and_absent_file_is_eligible_only_for_the_missing_one() {
    let (f, gone, kept, _) = F::confirmed();
    let plan = f.plan();
    assert_eq!(plan.counts.confirmed_missing, 1);
    assert_eq!(f.class(gone), Some(C::ConfirmedMissing));
    assert_eq!(f.class(kept), None); // NotMissing rows are counted, not listed
    let e = &plan.entries[0];
    assert!(e.evidence.is_some() && e.undo_restorable);
    assert!(e.removes.scan_observations >= 1);
}

#[test]
fn rediscovered_file_is_not_eligible() {
    let (mut f, gone, _, gp) = F::confirmed();
    fs::write(&gp, b"rom bytes").unwrap();
    assert_eq!(f.class(gone), None);
    f.scan();
    assert_eq!(f.plan().counts.confirmed_missing, 0);
}

#[test]
fn unavailable_source_refuses() {
    let (f, gone, _, _) = F::confirmed();
    fs::rename(&f.roots[0], f.temp.path().join("offline")).unwrap();
    assert_eq!(f.class(gone), Some(C::SourceUnavailable));
    assert_eq!(f.plan().counts.confirmed_missing, 0);
}

#[test]
fn disabled_source_refuses_and_reenable_without_scan_still_refuses() {
    let (mut f, gone, _, _) = F::confirmed();
    f.db.sync_source_enablement(&[(f.roots[0].clone(), false)])
        .unwrap();
    assert_eq!(f.class(gone), Some(C::SourceUnavailable));
    f.db.sync_source_enablement(&[(f.roots[0].clone(), true)])
        .unwrap();
    assert_eq!(f.class(gone), Some(C::ScanIncomplete));
    f.scan();
    assert_eq!(f.class(gone), Some(C::ConfirmedMissing));
}

#[test]
fn partial_and_aborted_scans_refuse() {
    let (mut f, gone, _, _) = F::confirmed();
    let offline = f.temp.path().join("offline");
    fs::rename(&f.roots[0], &offline).unwrap();
    f.scan(); // source unreachable: partial
    fs::rename(&offline, &f.roots[0]).unwrap();
    assert_eq!(f.class(gone), Some(C::ScanIncomplete));
    // aborted: the root is replaced by a file while scanning
    fs::rename(&f.roots[0], &offline).unwrap();
    fs::write(&f.roots[0], b"not a dir").unwrap();
    f.scan();
    fs::remove_file(&f.roots[0]).unwrap();
    fs::rename(&offline, &f.roots[0]).unwrap();
    assert_eq!(f.class(gone), Some(C::ScanIncomplete));
}

#[test]
fn never_scanned_source_refuses() {
    let mut f = F::new(&["games"]);
    let (id, p) = f.add(0, "game.zip");
    fs::remove_file(p).unwrap();
    assert_ne!(f.class(id), Some(C::ConfirmedMissing));
    assert_eq!(f.plan().counts.confirmed_missing, 0);
}

#[test]
fn possible_move_is_never_forgotten() {
    let (mut f, gone, _, _) = F::confirmed();
    fs::create_dir_all(f.roots[0].join("sub")).unwrap();
    fs::write(f.roots[0].join("sub/gone.zip"), b"rom bytes").unwrap();
    f.scan();
    assert_eq!(f.class(gone), Some(C::PossiblyMoved));
    let plan = f.plan();
    let before = f.count();
    assert_eq!(
        f.db.apply_forget_confirmed_missing(&plan)
            .unwrap()
            .forgotten,
        0
    );
    assert_eq!(f.count(), before);
}

#[test]
fn stale_plans_are_refused_and_change_nothing() {
    // after a new scan
    let (mut f, _, _, _) = F::confirmed();
    let plan = f.plan();
    f.scan();
    let err =
        f.db.apply_forget_confirmed_missing(&plan)
            .unwrap_err()
            .to_string();
    assert!(err.contains(FORGET_PLAN_STALE), "{err}");
    // after a source state change (enablement is not covered by the epoch)
    let plan = f.plan();
    f.db.sync_source_enablement(&[(f.roots[0].clone(), false)])
        .unwrap();
    assert!(
        f.db.apply_forget_confirmed_missing(&plan)
            .unwrap_err()
            .to_string()
            .contains(FORGET_PLAN_STALE)
    );
    f.db.sync_source_enablement(&[(f.roots[0].clone(), true)])
        .unwrap();
    f.scan();
    // after the game is rediscovered
    let plan = f.plan();
    assert_eq!(plan.counts.confirmed_missing, 1);
    fs::write(f.roots[0].join("gone.zip"), b"rom bytes").unwrap();
    assert!(
        f.db.apply_forget_confirmed_missing(&plan)
            .unwrap_err()
            .to_string()
            .contains(FORGET_PLAN_STALE)
    );
    assert_eq!(f.count(), 2);
    assert!(f.receipts().is_empty());
}

#[test]
fn bulk_forgets_only_confirmed_rows_and_never_touches_files() {
    let mut f = F::new(&["a", "b"]);
    let mut gone = Vec::new();
    for n in 0..3 {
        let (id, p) = f.add(0, &format!("g{n}.zip"));
        gone.push((id, p));
    }
    let (moved, mp) = f.add(0, "moved.zip");
    let (offline, op) = f.add(1, "offline.zip");
    let (kept, _) = f.add(0, "kept.zip");
    fs::create_dir_all(f.roots[0].join("saves")).unwrap();
    for extra in ["saves/g0.sav", "g0.pdf", "g0.png"] {
        fs::write(f.roots[0].join(extra), b"keep me").unwrap();
    }
    f.scan();
    for (_, p) in &gone {
        fs::remove_file(p).unwrap();
    }
    fs::rename(&mp, f.roots[0].join("saves/moved.zip")).unwrap();
    fs::remove_file(op).unwrap();
    f.scan();
    fs::rename(&f.roots[1], f.temp.path().join("offline")).unwrap();
    let plan = f.plan();
    assert_eq!(plan.counts.confirmed_missing, 3);
    assert_eq!(plan.counts.possibly_moved, 1);
    assert_eq!(plan.counts.source_unavailable, 1);
    assert_eq!(f.class(moved), Some(C::PossiblyMoved));
    assert_eq!(f.class(offline), Some(C::SourceUnavailable));
    let files = f.files();
    let result = f.db.apply_forget_confirmed_missing(&plan).unwrap();
    assert_eq!(result.forgotten, 3);
    assert_eq!(f.files(), files);
    let ids: Vec<i64> = f.db.load_archives().unwrap().iter().map(|a| a.id).collect();
    assert!(gone.iter().all(|(id, _)| !ids.contains(id)));
    assert!(ids.contains(&moved) && ids.contains(&offline) && ids.contains(&kept));
    for extra in ["saves/g0.sav", "g0.pdf", "g0.png", "kept.zip"] {
        assert!(f.roots[0].join(extra).exists());
    }
}

#[test]
fn failed_transaction_rolls_back_everything() {
    let (mut f, gone, _, _) = F::confirmed();
    let plan = f.plan();
    let before = f.db.load_archives().unwrap();
    let obs: i64 = f
        .sql()
        .query_row("SELECT count(*) FROM archive_scan_observations", [], |r| {
            r.get(0)
        })
        .unwrap();
    f.sql()
        .execute_batch(
            "CREATE TRIGGER boom BEFORE DELETE ON archives BEGIN SELECT RAISE(ABORT,'boom'); END;",
        )
        .unwrap();
    assert!(f.db.apply_forget_confirmed_missing(&plan).is_err());
    assert_eq!(f.db.load_archives().unwrap(), before);
    let after: i64 = f
        .sql()
        .query_row("SELECT count(*) FROM archive_scan_observations", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(after, obs);
    assert!(f.receipts().is_empty());
    f.sql().execute_batch("DROP TRIGGER boom").unwrap();
    assert_eq!(f.class(gone), Some(C::ConfirmedMissing));
}

#[test]
fn undo_restores_exactly_and_repeat_undo_is_refused() {
    let (mut f, gone, _, _) = F::confirmed();
    let before = f.db.load_archives().unwrap();
    let rows = |f: &F| -> Vec<i64> {
        ["archive_scan_observations", "platform_assignments"]
            .iter()
            .map(|t| {
                f.sql()
                    .query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0))
                    .unwrap()
            })
            .collect()
    };
    let child_before = rows(&f);
    let result = f.db.apply_forget_confirmed_missing(&f.plan()).unwrap();
    assert_eq!(f.class(gone), None);
    let receipt = result.receipt_path.unwrap();
    assert_eq!(f.db.undo_forget_missing(&receipt).unwrap(), 1);
    assert_eq!(f.db.load_archives().unwrap(), before);
    assert_eq!(rows(&f), child_before);
    assert!(
        f.db.undo_forget_missing(&receipt)
            .unwrap_err()
            .to_string()
            .contains("already undone")
    );
    assert_eq!(f.count(), 2);
}

#[test]
fn undo_refuses_when_state_changed_and_restores_nothing() {
    let (mut f, gone, _, gp) = F::confirmed();
    let receipt =
        f.db.apply_forget_confirmed_missing(&f.plan())
            .unwrap()
            .receipt_path
            .unwrap();
    // the path is catalogued again by a new scan
    fs::write(&gp, b"rom bytes").unwrap();
    f.scan();
    let count = f.count();
    let err = f.db.undo_forget_missing(&receipt).unwrap_err().to_string();
    assert!(err.contains("occupied"), "{err}");
    assert_eq!(f.count(), count);
    assert!(
        f.db.load_archives()
            .unwrap()
            .iter()
            .filter(|a| a.id == gone)
            .all(|a| a.last_verified_missing_at.is_none())
    );
}

#[test]
fn interrupted_forget_is_recoverable_from_the_receipt() {
    let (mut f, _, _, _) = F::confirmed();
    let before = f.db.load_archives().unwrap();
    let receipt =
        f.db.apply_forget_confirmed_missing(&f.plan())
            .unwrap()
            .receipt_path
            .unwrap();
    // crash after commit but before the receipt was marked: still "pending"
    let text = fs::read_to_string(&receipt)
        .unwrap()
        .replace("\"applied\"", "\"pending\"");
    fs::write(&receipt, text).unwrap();
    assert_eq!(f.db.undo_forget_missing(&receipt).unwrap(), 1);
    assert_eq!(f.db.load_archives().unwrap(), before);
    // crash before the delete: pending receipt, rows still present -> nothing to restore
    let text = fs::read_to_string(&receipt)
        .unwrap()
        .replace("\"undone\"", "\"pending\"");
    fs::write(&receipt, text).unwrap();
    assert!(f.db.undo_forget_missing(&receipt).is_err());
    assert_eq!(f.db.load_archives().unwrap(), before);
}

#[test]
fn preview_performs_no_writes() {
    let (f, _, _, _) = F::confirmed();
    let bytes = fs::read(f.db.path()).unwrap();
    let dir = |f: &F| -> Vec<_> {
        let mut v: Vec<_> = fs::read_dir(f.temp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        v.sort();
        v
    };
    let listing = dir(&f);
    let a = f.plan();
    let ro = Database::open_catalogue_health_read_only(f.db.path()).unwrap();
    let mut b = ro.preview_forget_confirmed_missing(&f.roots).unwrap();
    assert_eq!(a.token(), b.token());
    // checked_at is display-only wall-clock time (excluded from the token);
    // the two previews may straddle a second boundary. Everything else must match.
    b.checked_at = a.checked_at.clone();
    assert_eq!(a, b);
    assert_eq!(fs::read(f.db.path()).unwrap(), bytes);
    assert_eq!(dir(&f), listing);
}

#[test]
fn preview_separates_historical_missing_from_current_source_availability() {
    use archivefs_core::catalogue_health::SourceHealthState;
    let (f, gone, _, _) = F::confirmed();
    let archives = f.db.load_archives().unwrap();
    let historical = archives.iter().find(|a| a.id == gone).unwrap();
    fs::rename(&f.roots[0], f.temp.path().join("offline")).unwrap();
    let before = fs::read(f.db.path()).unwrap();
    let readonly = Database::open_catalogue_health_read_only(f.db.path()).unwrap();
    let plan = readonly.preview_forget_confirmed_missing(&f.roots).unwrap();
    assert!(!plan.checked_at.is_empty());
    assert_eq!(plan.counts.confirmed_missing, 0);
    let entry = plan.entries.iter().find(|e| e.archive_id == gone).unwrap();
    assert_eq!(entry.classification, C::SourceUnavailable);
    assert_eq!(
        entry.source_health,
        Some(SourceHealthState::SourceUnavailable)
    );
    assert_eq!(entry.last_seen_at, historical.last_seen_at);
    assert_eq!(
        entry.historical_missing_at,
        historical.last_verified_missing_at
    );
    assert!(
        entry.evidence.is_none(),
        "offline history is not current removal evidence"
    );
    assert_eq!(fs::read(f.db.path()).unwrap(), before);
    assert_eq!(f.db.load_archives().unwrap(), archives);
}

#[test]
fn preview_refresh_time_is_not_part_of_the_reviewed_selection_token() {
    let (f, _, _, _) = F::confirmed();
    let mut plan = f.plan();
    let token = plan.token();
    plan.checked_at = "another display timestamp".into();
    assert_eq!(plan.token(), token);
}

#[test]
fn incomplete_scan_retains_history_without_claiming_fresh_missing_evidence() {
    let (mut f, gone, _, _) = F::confirmed();
    let recorded =
        f.db.load_archives()
            .unwrap()
            .into_iter()
            .find(|a| a.id == gone)
            .unwrap()
            .last_verified_missing_at;
    let offline = f.temp.path().join("offline");
    fs::rename(&f.roots[0], &offline).unwrap();
    f.scan();
    fs::rename(&offline, &f.roots[0]).unwrap();
    let before = f.db.load_archives().unwrap();
    let database = Database::open_catalogue_health_read_only(f.db.path()).unwrap();
    let plan = database.preview_forget_confirmed_missing(&f.roots).unwrap();
    let entry = plan.entries.iter().find(|e| e.archive_id == gone).unwrap();
    assert_eq!(entry.classification, C::ScanIncomplete);
    assert_eq!(entry.historical_missing_at, recorded);
    assert!(entry.evidence.is_none());
    assert_eq!(plan.counts.confirmed_missing, 0);
    assert_eq!(f.db.load_archives().unwrap(), before);
}

/// D6: a flagged row whose file another row lists now, moved within the source.
fn moved() -> (F, i64, i64) {
    let (mut f, gone, _, _) = F::confirmed();
    fs::create_dir_all(f.roots[0].join("sub")).unwrap();
    fs::write(f.roots[0].join("sub/gone.zip"), b"rom bytes").unwrap();
    f.scan();
    let now =
        f.db.load_archives()
            .unwrap()
            .into_iter()
            .find(|a| a.relative_path == Path::new("sub/gone.zip"))
            .unwrap()
            .id;
    (f, gone, now)
}

fn proof(gone: i64, now: i64) -> std::collections::BTreeMap<i64, DuplicateProof> {
    std::collections::BTreeMap::from([(
        gone,
        DuplicateProof {
            replaced_by: now,
            proof: "same_file_object".into(),
        },
    )])
}

#[test]
fn a_proven_duplicate_is_forgotten_with_its_receipt_and_undo_restores_it() {
    let (mut f, gone, now) = moved();
    // Without proof it stays a possible move, as before.
    assert_eq!(f.class(gone), Some(C::PossiblyMoved));
    let before = f.db.load_archives().unwrap();
    let plan =
        f.db.preview_forget_missing_with_proven_duplicates(&f.roots, proof(gone, now))
            .unwrap();
    assert_eq!(plan.counts.proven_duplicate, 1);
    let entry = plan.entries.iter().find(|e| e.archive_id == gone).unwrap();
    assert_eq!(entry.classification, C::ProvenDuplicate);
    assert_eq!(entry.replaced_by.as_ref().unwrap().archive_id, now);
    assert!(entry.evidence.is_some() && entry.undo_restorable);

    let files = f.files();
    let result = f.db.apply_forget_confirmed_missing(&plan).unwrap();
    assert_eq!(result.archive_ids, vec![gone]);
    let after = f.db.load_archives().unwrap();
    assert!(after.iter().all(|a| a.id != gone));
    // The game it was an old location of, and every file, are untouched.
    assert_eq!(
        after.iter().find(|a| a.id == now),
        before.iter().find(|a| a.id == now)
    );
    assert_eq!(f.files(), files);

    assert_eq!(
        f.db.undo_forget_missing(&result.receipt_path.unwrap())
            .unwrap(),
        1
    );
    assert_eq!(f.db.load_archives().unwrap(), before);
}

#[test]
fn a_proven_duplicate_carrying_a_manual_choice_is_kept_for_review() {
    let (f, gone, now) = moved();
    // The fixture's zip has no detected system, so it may carry no assignment
    // row: make the manual choice exist either way.
    let changed = f
        .sql()
        .execute(
            "UPDATE platform_assignments SET source='manual' WHERE archive_id=?1",
            [gone],
        )
        .unwrap();
    if changed == 0 {
        f.sql()
            .execute(
                "INSERT INTO platform_assignments(archive_id, platform, source, is_current, assigned_at) \
                 VALUES (?1, 'snes', 'manual', 1, '2026-12-04T00:00:00Z')",
                [gone],
            )
            .unwrap();
    }
    let plan =
        f.db.preview_forget_missing_with_proven_duplicates(&f.roots, proof(gone, now))
            .unwrap();
    let entry = plan.entries.iter().find(|e| e.archive_id == gone).unwrap();
    assert_eq!(entry.classification, C::ReviewRequired, "{}", entry.reason);
    assert!(
        entry.reason.contains("manual system choice"),
        "{}",
        entry.reason
    );
    assert_eq!(plan.removable().count(), 0);
}

#[test]
fn a_proof_naming_a_row_that_is_not_present_is_not_accepted() {
    let (f, gone, _) = moved();
    // The "replacement" is the other flagged row itself / a missing row.
    let plan =
        f.db.preview_forget_missing_with_proven_duplicates(&f.roots, proof(gone, gone))
            .unwrap();
    let entry = plan.entries.iter().find(|e| e.archive_id == gone).unwrap();
    assert_eq!(entry.classification, C::PossiblyMoved);
    assert_eq!(plan.removable().count(), 0);
}

#[test]
fn apply_refuses_when_the_replacement_file_is_gone_and_changes_nothing() {
    let (mut f, gone, now) = moved();
    let plan =
        f.db.preview_forget_missing_with_proven_duplicates(&f.roots, proof(gone, now))
            .unwrap();
    assert_eq!(plan.removable().count(), 1);
    let before = f.db.load_archives().unwrap();
    fs::remove_file(f.roots[0].join("sub/gone.zip")).unwrap();
    let error = f.db.apply_forget_confirmed_missing(&plan).unwrap_err();
    assert!(error.to_string().contains(FORGET_PLAN_STALE), "{error}");
    assert_eq!(f.db.load_archives().unwrap(), before);
    assert!(f.receipts().is_empty());
}

/// Two sources; `old` is then removed from the library, leaving its absent
/// rows as records of a removed source. Returns the fixture and those ids.
fn removed_source_with_absent_rows() -> (F, Vec<i64>, i64) {
    let mut f = F::new(&["old", "games"]);
    let mut gone = Vec::new();
    for n in 0..3 {
        let (id, p) = f.add(0, &format!("g{n}.zip"));
        gone.push((id, p));
    }
    let (kept, _) = f.add(1, "kept.zip");
    f.scan();
    for (_, p) in &gone {
        fs::remove_file(p).unwrap();
    }
    let games = f.roots[1..].to_vec();
    f.db.register_source_folders(&games).unwrap();
    f.roots = games;
    (f, gone.into_iter().map(|(id, _)| id).collect(), kept)
}

#[test]
fn a_selected_plan_forgets_only_the_chosen_rows_with_receipt_and_undo() {
    let (mut f, gone, kept) = removed_source_with_absent_rows();
    let everything =
        f.db.preview_forget_missing_for_cleanup(&f.roots, None, true)
            .unwrap();
    assert_eq!(everything.removable().count(), 3, "all three are eligible");
    let plan = f
        .db
        .preview_forget_missing_selected(&f.roots, None, true, &[gone[0], gone[2], kept, 999_999])
        .unwrap();
    let chosen: Vec<i64> = plan.removable().map(|e| e.archive_id).collect();
    assert_eq!(chosen, vec![gone[0], gone[2]]);
    assert_ne!(
        plan.token(),
        everything.token(),
        "the token names the selection"
    );
    let kept_reasons = plan.selected_but_not_removable();
    assert_eq!(kept_reasons.len(), 2, "{kept_reasons:?}");
    assert!(
        kept_reasons.contains(&(kept, None)),
        "a listed file is not a missing entry"
    );
    assert!(
        kept_reasons.contains(&(999_999, None)),
        "an unknown id is named, not ignored"
    );
    let files = f.files();
    let result = f.db.apply_forget_confirmed_missing(&plan).unwrap();
    assert_eq!(result.forgotten, 2);
    assert_eq!(f.files(), files, "no file is touched");
    let ids: Vec<i64> = f.db.load_archives().unwrap().iter().map(|a| a.id).collect();
    assert!(!ids.contains(&gone[0]) && !ids.contains(&gone[2]));
    assert!(ids.contains(&gone[1]), "the row that was not chosen stays");
    assert!(ids.contains(&kept));
    let receipt = result.receipt_path.expect("a receipt is written");
    assert_eq!(f.db.undo_forget_missing(&receipt).unwrap(), 2);
    let ids: Vec<i64> = f.db.load_archives().unwrap().iter().map(|a| a.id).collect();
    assert!(
        ids.contains(&gone[0]) && ids.contains(&gone[2]),
        "undo restores the chosen rows"
    );
}

#[test]
fn a_selection_that_names_no_eligible_row_forgets_nothing() {
    let (mut f, gone, kept) = removed_source_with_absent_rows();
    // Without removed-source records requested, the rows are not eligible at all.
    let plan =
        f.db.preview_forget_missing_selected(&f.roots, None, false, &[gone[0], kept])
            .unwrap();
    assert_eq!(plan.removable().count(), 0);
    let before = f.count();
    let result = f.db.apply_forget_confirmed_missing(&plan).unwrap();
    assert_eq!(result.forgotten, 0);
    assert!(result.receipt_path.is_none());
    assert_eq!(f.count(), before);
}

#[test]
fn a_selected_plan_goes_stale_when_the_library_changes() {
    let (mut f, gone, _) = removed_source_with_absent_rows();
    let plan =
        f.db.preview_forget_missing_selected(&f.roots, None, true, &[gone[0]])
            .unwrap();
    // The library changes after the preview: the reviewed selection must be refused.
    let revived = f.roots[0].join("revived.zip");
    fs::create_dir_all(&f.roots[0]).unwrap();
    fs::write(&revived, b"rom bytes").unwrap();
    f.db.register_source_folders(&f.roots).unwrap();
    f.scan();
    let before = f.count();
    let error =
        f.db.apply_forget_confirmed_missing(&plan)
            .unwrap_err()
            .to_string();
    assert!(
        error.contains(FORGET_PLAN_STALE) || error.contains("changed"),
        "{error}"
    );
    assert_eq!(f.count(), before, "a stale selection changes nothing");
}

/// One source whose set folder was first scanned as loose files, then as an
/// arcade romset: the folder becomes one game and the member file's own row
/// is left flagged missing although its file never moved (as the library
/// scan of a real collection left 30 rows).
fn listed_twice() -> (F, i64, i64, PathBuf) {
    let mut f = F::new(&["arcade"]);
    let (member, mp) = f.add(0, "hotrod/disk.img");
    // A set folder is one game only with two or more files in it. This one
    // is a ROM chip, which the library never lists on its own.
    fs::write(f.roots[0].join("hotrod/hotrod.u1"), b"chip").unwrap();
    f.scan();
    f.db.set_source_role(&f.roots[0], archivefs_core::SourceRole::ArcadeRomset)
        .unwrap();
    f.scan();
    let set =
        f.db.load_archives()
            .unwrap()
            .into_iter()
            .find(|a| a.archive_kind == "arcade_set_directory")
            .expect("the set folder is one game")
            .id;
    // The historical mark, whether or not this scan wrote it.
    f.sql()
        .execute(
            "UPDATE archives SET last_verified_missing_at='2026-09-22T16:18:04Z' WHERE id=?1",
            [member],
        )
        .unwrap();
    (f, member, set, mp)
}

fn with_sets(f: &F) -> archivefs_core::catalogue_health::ForgetMissingPlan {
    f.db.preview_forget_missing_with_set_members(&f.roots, None, false, None)
        .unwrap()
}

fn rows_at(f: &F, path: &Path) -> i64 {
    f.sql()
        .query_row(
            "SELECT count(*) FROM archives WHERE absolute_path_cached=?1",
            [path.as_os_str().as_encoded_bytes()],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn a_file_listed_twice_inside_a_set_folder_is_offered_only_when_asked_and_named() {
    let (f, member, set, _) = listed_twice();
    // The ordinary preview never offers a row whose file is there.
    assert_eq!(f.class(member), None);
    let plan = with_sets(&f);
    let entry = plan
        .entries
        .iter()
        .find(|e| e.archive_id == member)
        .expect("offered");
    assert_eq!(entry.classification, C::SubsumedBySet);
    assert_eq!(plan.counts.subsumed_by_set, 1);
    assert_eq!(entry.replaced_by.as_ref().unwrap().archive_id, set);
    assert!(entry.reason.starts_with("listed twice"), "{}", entry.reason);
    assert!(!entry.reason.contains("verified"), "{}", entry.reason);
    assert!(entry.undo_restorable);
}

#[test]
fn a_file_listed_twice_goes_with_receipt_and_a_rescan_never_brings_it_back() {
    let (mut f, member, set, mp) = listed_twice();
    let files = f.files();
    let bytes = fs::read(&mp).unwrap();
    let result = f.db.apply_forget_confirmed_missing(&with_sets(&f)).unwrap();
    assert_eq!(result.archive_ids, vec![member]);
    assert!(result.receipt_path.is_some());
    assert_eq!(f.files(), files, "no file is touched");
    assert_eq!(fs::read(&mp).unwrap(), bytes);
    assert_eq!(rows_at(&f, &mp), 0);
    let before = f.count();
    f.scan();
    f.scan();
    assert_eq!(
        rows_at(&f, &mp),
        0,
        "a rescan does not list the member again"
    );
    assert_eq!(f.count(), before, "nothing new, nothing missing");
    assert!(
        f.db.load_archives()
            .unwrap()
            .iter()
            .any(|a| a.id == set && a.last_verified_missing_at.is_none())
    );
    assert_eq!(with_sets(&f).counts.subsumed_by_set, 0);
}

#[test]
fn undo_brings_a_row_listed_twice_back_exactly() {
    let (mut f, member, _, _) = listed_twice();
    let before = f.db.load_archives().unwrap();
    let receipt =
        f.db.apply_forget_confirmed_missing(&with_sets(&f))
            .unwrap()
            .receipt_path
            .unwrap();
    assert_eq!(f.db.undo_forget_missing(&receipt).unwrap(), 1);
    assert_eq!(f.db.load_archives().unwrap(), before);
    assert_eq!(
        with_sets(&f)
            .entries
            .iter()
            .find(|e| e.archive_id == member)
            .map(|e| e.classification),
        Some(C::SubsumedBySet)
    );
}

#[test]
fn a_row_listed_twice_that_keeps_something_is_listed_for_review_with_why() {
    let (f, member, _, _) = listed_twice();
    // Make the manual choice exist whether or not the scan assigned a system.
    let changed = f
        .sql()
        .execute(
            "UPDATE platform_assignments SET source='manual' WHERE archive_id=?1",
            [member],
        )
        .unwrap();
    if changed == 0 {
        f.sql()
            .execute(
                "INSERT INTO platform_assignments(archive_id, platform, source, is_current, assigned_at) \
                 VALUES (?1, 'Arcade', 'manual', 1, '2026-12-27T00:00:00Z')",
                [member],
            )
            .unwrap();
    }
    let plan = with_sets(&f);
    let entry = plan
        .entries
        .iter()
        .find(|e| e.archive_id == member)
        .unwrap();
    assert_eq!(entry.classification, C::ReviewRequired);
    assert!(
        entry.reason.contains("a manual system choice"),
        "{}",
        entry.reason
    );
    assert_eq!(plan.counts.subsumed_by_set, 0);
}

#[test]
fn a_row_listed_twice_with_a_title_the_person_set_is_kept() {
    let (f, member, _, _) = listed_twice();
    f.sql()
        .execute(
            "UPDATE archives SET display_name='Hard Drivin Disk' WHERE id=?1",
            [member],
        )
        .unwrap();
    let entry = with_sets(&f)
        .entries
        .into_iter()
        .find(|e| e.archive_id == member)
        .unwrap();
    assert_eq!(entry.classification, C::ReviewRequired);
    assert!(entry.reason.contains("a title you set"), "{}", entry.reason);
}

#[test]
fn a_row_listed_twice_is_refused_at_apply_when_its_set_folder_went() {
    let (mut f, member, _, mp) = listed_twice();
    let plan = with_sets(&f);
    let set_dir = mp.parent().unwrap().to_path_buf();
    let moved = f.roots[0].join("elsewhere");
    fs::rename(&set_dir, &moved).unwrap();
    let err =
        f.db.apply_forget_confirmed_missing(&plan)
            .unwrap_err()
            .to_string();
    assert!(
        err.contains(archivefs_core::catalogue_health::FORGET_PLAN_STALE),
        "{err}"
    );
    assert!(f.db.load_archives().unwrap().iter().any(|a| a.id == member));
    assert!(
        f.receipts().is_empty(),
        "a refused forget leaves no receipt"
    );
}

#[test]
fn retiring_removed_storage_records_and_undo_leave_cheat_history_byte_identical() {
    let (mut f, gone, _) = removed_source_with_absent_rows();
    // Shared-cheat history kept beside the library names a game of the
    // removed storage by its old path.
    let history = f.temp.path().join("shared-cheat-history");
    fs::create_dir_all(&history).unwrap();
    let note = history.join("shared-example.json");
    let old_path = f.temp.path().join("old").join("g0.zip");
    let text = format!(
        "{{\"game\":{:?},\"cheats\":[\"infinite lives\"]}}",
        old_path
    );
    fs::write(&note, &text).unwrap();
    let plan =
        f.db.preview_forget_missing_for_cleanup(&f.roots, None, true)
            .unwrap();
    assert_eq!(plan.counts.removed_source_absent, gone.len());
    let receipt =
        f.db.apply_forget_confirmed_missing(&plan)
            .unwrap()
            .receipt_path
            .unwrap();
    assert_eq!(fs::read_to_string(&note).unwrap(), text);
    assert_eq!(f.db.undo_forget_missing(&receipt).unwrap(), gone.len());
    assert_eq!(fs::read_to_string(&note).unwrap(), text);
    assert!(
        gone.iter()
            .all(|id| f.db.load_archives().unwrap().iter().any(|a| a.id == *id))
    );
}

/// A missing file whose name EmuWiz itself renamed into a file the library
/// lists may be that file before its rename (a real collection had 74 such
/// entries offered as confirmed missing): it is a possible move, never
/// offered for removal. A rename whose new file is not listed proves nothing.
#[test]
fn a_missing_file_whose_name_emuwiz_renamed_into_a_listed_file_is_possibly_moved() {
    use archivefs_core::dat::rename_apply::journal::{
        RENAME_TRANSACTIONS_DIRECTORY, write_journal,
    };
    use archivefs_core::dat::rename_apply::model::RenameTransaction;
    let (mut f, gone, _kept, _) = F::confirmed();
    assert_eq!(f.class(gone), Some(C::ConfirmedMissing));
    let (_, listed) = f.add(0, "sys/Gone (1988)(Publisher).zip");
    f.scan();
    let journals = f.temp.path().join(RENAME_TRANSACTIONS_DIRECTORY);
    let record = |id: &str, to: &Path| -> RenameTransaction {
        serde_json::from_value(serde_json::json!({
            "transaction_id": id, "plan_generation": 0, "created_at_unix": 1,
            "source_scan_root": f.roots[0], "state": "applied",
            "entries": [{
                "source_path": f.roots[0].join("sys/gone.zip"),
                "destination_path": to,
                "original_basename": "gone.zip", "proposed_basename": "x",
                "identity": {"size_bytes": 1, "modified_unix": 1, "kind": "regular_file"},
                "state": "applied"
            }]
        }))
        .unwrap()
    };

    // Renamed into a file that is not listed: nothing is proven.
    write_journal(
        &journals,
        &record("1-0", &f.roots[0].join("sys/elsewhere.zip")),
    )
    .unwrap();
    assert_eq!(f.class(gone), Some(C::ConfirmedMissing));

    // Renamed into the listed file: a possible move, with why.
    write_journal(&journals, &record("2-0", &listed)).unwrap();
    let plan = f.plan();
    let entry = plan.entries.iter().find(|e| e.archive_id == gone).unwrap();
    assert_eq!(entry.classification, C::PossiblyMoved);
    assert!(entry.reason.contains("EmuWiz renamed"), "{}", entry.reason);
    assert_eq!(plan.counts.confirmed_missing, 0);
    assert_eq!(plan.removable().count(), 0, "nothing offered for removal");

    // The other way to remove a missing record refuses it the same way.
    let refused =
        f.db.remove_missing_archives(&[gone])
            .unwrap_err()
            .to_string();
    assert!(refused.contains("may have moved"), "{refused}");
    assert!(f.db.load_archives().unwrap().iter().any(|a| a.id == gone));
}

/// A file of the same name elsewhere, of another size, is weak evidence: it
/// neither makes the record "moved" nor keeps it from Forget. The record is
/// offered exactly as before (confirmed missing, with Undo), and the reason
/// says the name was seen and why it proves nothing.
#[test]
fn a_same_named_file_of_another_size_is_only_mentioned_and_forget_still_applies() {
    let (mut f, gone, _kept, _) = F::confirmed();
    let other = f.roots[0].join("elsewhere/gone.zip");
    fs::create_dir_all(other.parent().unwrap()).unwrap();
    fs::write(&other, b"a different and longer file").unwrap();
    f.scan();
    let plan = f.plan();
    let entry = plan.entries.iter().find(|e| e.archive_id == gone).unwrap();
    assert_eq!(entry.classification, C::ConfirmedMissing);
    assert!(entry.reason.contains("weak"), "{}", entry.reason);
    assert_eq!(plan.removable().count(), 1, "still offered");
    let result = f.db.apply_forget_confirmed_missing(&plan).unwrap();
    assert_eq!(f.class(gone), None);
    let receipt = result.receipt_path.unwrap();
    assert_eq!(f.db.undo_forget_missing(&receipt).unwrap(), 1);
    assert!(f.db.load_archives().unwrap().iter().any(|a| a.id == gone));
}

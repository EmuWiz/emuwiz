// The independent reviewers' tests further down are kept as they wrote them,
// including a few style points Clippy would rather see written differently.
#![allow(clippy::collapsible_match, clippy::let_and_return)]

use super::*;
use crate::dat::reaudit::{
    ReauditBlock, ReauditLimits, ReauditPlan, ReauditProgress, ReauditReport, ReauditStop,
    plan_reaudit, run_reaudit,
};
use crate::database::SavedDatEvidenceStatus as Status;
use sha1::Sha1;
use std::cell::Cell;

fn body(n: usize) -> Vec<u8> {
    format!("synthetic tape number {n:04}").into_bytes()
}

/// For tests of a set that did not end in time after a stop.
fn give_sets_up_at_once() {
    crate::dat::reaudit::FINISH_SET_FOR_TEST.set(std::time::Duration::ZERO);
}

impl Fixture {
    /// A catalogue listing `games` tapes; game `n` is `body(n)`.
    fn write_games_dat(&self, games: usize, version: &str) {
        let mut xml = format!(
            "<datafile><header><name>Sinclair ZX Spectrum - Games - [TAP]</name><description>Sinclair ZX Spectrum - Games - [TAP]</description><version>{version}</version><author>TOSEC</author></header>"
        );
        for n in 0..games {
            let content = body(n);
            let sha1: String = Sha1::digest(&content)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            xml.push_str(&format!(
                "<game name=\"Game {n:04}\"><rom name=\"Game {n:04}.tap\" size=\"{}\" sha1=\"{sha1}\"/></game>",
                content.len()
            ));
        }
        xml.push_str("</datafile>");
        std::fs::write(&self.dat, xml).unwrap();
    }
    /// `games` library rows (ids 1..=games) whose content matches the
    /// catalogue, verified and then turned into pre-proof legacy rows.
    fn legacy_library(games: usize) -> Self {
        let f = Fixture::new();
        f.write_games_dat(games, "v1");
        for n in 0..games {
            f.add(
                n as i64 + 1,
                &format!("g{n:04}.tap"),
                Some(&body(n)),
                Some("ZX Spectrum"),
            );
        }
        let t = f.run();
        assert_eq!((t.verified, t.saved), (games, games));
        f.strip_proof();
        f.sized();
        f
    }
    fn plan(&self) -> ReauditPlan {
        self.sized();
        plan_reaudit(&self.db, &self.configured()).unwrap()
    }
    fn reaudit_with(
        &self,
        plan: &ReauditPlan,
        per_set: usize,
        cancel: &AtomicBool,
        progress: &dyn Fn(ReauditProgress),
    ) -> Result<ReauditReport, String> {
        run_reaudit(
            &self.db,
            plan,
            &|_| Ok(self.resolved()),
            &TrustedRoots::none(),
            cancel,
            ReauditLimits {
                max_games_per_set: per_set,
                max_bytes_per_set: u64::MAX,
            },
            progress,
        )
    }
    fn reaudit(&self, per_set: usize) -> ReauditReport {
        self.reaudit_with(&self.plan(), per_set, &AtomicBool::new(false), &|_| {})
            .unwrap()
    }
    fn statuses(&self) -> BTreeMap<i64, Status> {
        self.sized();
        Database::open_read_only(&self.db)
            .unwrap()
            .saved_dat_evidence_status(&self.configured())
            .unwrap()
            .into_iter()
            .map(|row| (row.archive_id, row.status))
            .collect()
    }
    fn history(&self) -> Vec<(i64, String, String, serde_json::Value)> {
        let conn = rusqlite::Connection::open(&self.db).unwrap();
        conn.prepare("SELECT archive_id, verification_state, replaced_by_state, facts_json FROM library_dat_identity_history ORDER BY id")
            .unwrap()
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    serde_json::from_slice(&r.get::<_, Vec<u8>>(3)?).unwrap(),
                ))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
    fn notes(&self) -> Vec<crate::database::DatRecheckAttempt> {
        Database::open_read_only(&self.db)
            .unwrap()
            .dat_recheck_attempts()
            .unwrap()
    }
}

#[test]
fn plan_lists_legacy_rows_and_promotes_nothing() {
    let f = Fixture::legacy_library(3);
    let before = f.dat_rows();
    let plan = f.plan();
    assert_eq!((plan.games(), plan.current, plan.saved_rows), (3, 0, 3));
    assert_eq!(plan.by_status().get(&Status::MissingProof), Some(&3));
    assert!(plan.blocked.is_empty());
    // Planning is read-only: rows, history and notes are untouched, and the
    // legacy rows still are not current evidence.
    assert_eq!(f.dat_rows(), before);
    assert!(f.history().is_empty() && f.notes().is_empty());
    assert!(f.evidence().states.is_empty());
}

#[test]
fn a_full_run_gives_current_proof_and_keeps_the_replaced_rows() {
    let f = Fixture::legacy_library(5);
    let legacy = f.facts(1);
    let report = f.reaudit(2);
    assert_eq!(
        (
            report.planned,
            report.verified,
            report.saved,
            report.sets_saved
        ),
        (5, 5, 5, 3)
    );
    assert!(report.stopped.is_none() && report.not_checked.is_empty());
    assert!(report.contradictions.is_empty() && report.not_reached == 0);
    assert!(f.statuses().values().all(|s| *s == Status::Current));
    assert_eq!(f.evidence().exact.len(), 5);
    // Every replaced legacy row is kept byte for byte, and is not proof.
    let history = f.history();
    assert_eq!(history.len(), 5);
    assert_eq!(history[0].3, legacy);
    assert!(history.iter().all(|h| h.3.get("audit_file").is_none()));
    // Nothing left to do; a second run reads nothing and keeps no duplicates.
    let again = f.plan();
    assert_eq!((again.games(), again.current), (0, 5));
    let report = f.reaudit(2);
    assert_eq!((report.saved, report.sets_saved), (0, 0));
    assert_eq!(f.history().len(), 5);
}

#[test]
fn a_stopped_run_keeps_finished_sets_and_resumes_with_the_rest() {
    let f = Fixture::legacy_library(5);
    let cancel = AtomicBool::new(false);
    let report = f
        .reaudit_with(&f.plan(), 2, &cancel, &|p| {
            if matches!(p, ReauditProgress::SetSaved { .. }) {
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .unwrap();
    assert_eq!(report.stopped, Some(ReauditStop::Cancelled));
    assert_eq!(
        (report.verified, report.sets_saved, report.not_reached),
        (2, 1, 3)
    );
    let statuses = f.statuses();
    assert_eq!(
        statuses.values().filter(|s| **s == Status::Current).count(),
        2
    );
    assert_eq!(
        statuses
            .values()
            .filter(|s| **s == Status::MissingProof)
            .count(),
        3
    );
    // "After a restart": a fresh plan from the database alone is the rest.
    let rest = f.plan();
    assert_eq!((rest.games(), rest.current), (3, 2));
    let report = f.reaudit(2);
    assert_eq!((report.verified, report.saved), (3, 3));
    assert!(f.statuses().values().all(|s| *s == Status::Current));
}

#[test]
fn a_stop_during_hashing_saves_nothing_from_that_set() {
    give_sets_up_at_once();
    let f = Fixture::legacy_library(4);
    let before = f.dat_rows();
    let cancel = AtomicBool::new(false);
    let report = f
        .reaudit_with(&f.plan(), 4, &cancel, &|p| {
            if matches!(p, ReauditProgress::Audit(DatAuditProgress::Hashing { .. })) {
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .unwrap();
    assert_eq!(report.stopped, Some(ReauditStop::Cancelled));
    assert_eq!(
        (report.saved, report.sets_saved, report.not_reached),
        (0, 0, 4)
    );
    assert_eq!(f.dat_rows(), before);
    assert!(f.history().is_empty());
}

#[test]
fn content_that_no_longer_matches_is_reported_and_the_old_match_is_kept_for_the_record() {
    let f = Fixture::legacy_library(3);
    std::fs::write(f.root.join("g0001.tap"), b"not the tape it used to be").unwrap();
    let report = f.reaudit(10);
    assert_eq!((report.verified, report.no_match), (2, 1));
    assert_eq!(report.contradictions.len(), 1);
    assert_eq!(report.contradictions[0].archive_id, 2);
    let e = f.evidence();
    assert_eq!(e.states.get(&2), Some(&LibraryDatState::NoMatch));
    assert!(!e.exact.contains_key(&2));
    let kept: Vec<_> = f.history().into_iter().filter(|h| h.0 == 2).collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(
        (kept[0].1.as_str(), kept[0].2.as_str()),
        ("verified_single_match", "no_match")
    );
}

#[test]
fn a_file_replaced_while_it_is_hashed_is_left_out_and_the_rest_is_saved() {
    let f = Fixture::legacy_library(4);
    let swapped = Cell::new(false);
    let target = f.root.join("g0002.tap");
    let report = f
        .reaudit_with(&f.plan(), 10, &AtomicBool::new(false), &|p| {
            if matches!(p, ReauditProgress::Audit(DatAuditProgress::Hashing { .. }))
                && !swapped.replace(true)
            {
                // Same bytes, new object: the content read can no longer be
                // tied to the file that is there now.
                let replacement = target.with_extension("new");
                std::fs::write(&replacement, body(2)).unwrap();
                std::fs::rename(&replacement, &target).unwrap();
            }
        })
        .unwrap();
    assert!(report.stopped.is_none(), "{report:?}");
    assert_eq!((report.verified, report.saved), (3, 3));
    assert_eq!(report.not_checked.len(), 1);
    assert_eq!(report.not_checked[0].archive_id, 3);
    let statuses = f.statuses();
    assert_eq!(statuses[&3], Status::MissingProof);
    assert_eq!(
        statuses.values().filter(|s| **s == Status::Current).count(),
        3
    );
    // The reason survives a restart, and goes once the row is checked.
    let notes = f.notes();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].archive_id, 3);
    assert!(notes[0].reason.contains("changed"), "{notes:?}");
    let report = f.reaudit(10);
    assert_eq!((report.verified, report.saved), (1, 1));
    assert!(f.notes().is_empty());
}

#[test]
fn a_file_changed_after_the_save_is_not_current() {
    let f = Fixture::legacy_library(2);
    f.reaudit(10);
    assert!(f.statuses().values().all(|s| *s == Status::Current));
    std::fs::write(f.root.join("g0000.tap"), b"rewritten after the check!!").unwrap();
    assert_eq!(f.statuses()[&1], Status::FileChanged);
    assert!(!f.evidence().exact.contains_key(&1));
    // Same bytes written back are a new object: still not current.
    std::fs::remove_file(f.root.join("g0001.tap")).unwrap();
    std::fs::write(f.root.join("g0001.tap"), body(1)).unwrap();
    assert_ne!(f.statuses()[&2], Status::Current);
    assert_eq!(f.plan().games(), 2);
}

/// Another object at the same path with the same size and modification time:
/// what a remounted or renumbered FUSE drive shows, unchanged or replaced.
fn renumber(path: &Path, bytes: &[u8]) {
    let before = std::fs::metadata(path).unwrap();
    let staged = path.with_extension("renumbered");
    std::fs::write(&staged, bytes).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&staged)
        .unwrap()
        .set_modified(before.modified().unwrap())
        .unwrap();
    std::fs::rename(&staged, path).unwrap();
    let after = std::fs::metadata(path).unwrap();
    use std::os::unix::fs::MetadataExt;
    assert_ne!(after.ino(), before.ino());
    assert_eq!(
        (after.len(), after.modified().unwrap()),
        (before.len(), before.modified().unwrap())
    );
}

#[test]
fn a_loose_game_with_another_inode_is_verified_again_only_by_its_content() {
    let f = Fixture::legacy_library(3);
    f.reaudit(10);
    assert!(f.statuses().values().all(|s| *s == Status::Current));
    let mut other = body(1);
    other[0] ^= 1;
    renumber(&f.root.join("g0000.tap"), &body(0));
    renumber(&f.root.join("g0001.tap"), &other);
    // Metadata cannot tell the unchanged game from the replaced one: neither
    // is current, neither is recorded as changed content, nothing is lost.
    let statuses = f.statuses();
    assert_eq!(statuses[&1], Status::FileChanged);
    assert_eq!(statuses[&2], Status::FileChanged);
    assert_eq!(statuses[&3], Status::Current);
    let e = f.evidence();
    assert!(!e.exact.contains_key(&1) && !e.exact.contains_key(&2));
    assert!(f.history().iter().all(|h| h.2 == "verified_single_match"));
    // Only those two are read again; content alone decides.
    assert_eq!(f.plan().games(), 2);
    let report = f.reaudit(10);
    assert_eq!((report.verified, report.no_match), (1, 1));
    assert_eq!(f.statuses()[&1], Status::Current);
    let e = f.evidence();
    assert_eq!(e.states.get(&1), Some(&LibraryDatState::Verified));
    assert_eq!(e.states.get(&2), Some(&LibraryDatState::NoMatch));
    assert_eq!(report.contradictions[0].archive_id, 2);
}

/// A match made on storage like a Ratarmount mount: no filesystem
/// identity, inode numbers given in lookup order.
#[test]
fn storage_without_identity_never_settles_a_system_for_play() {
    use crate::recovery::prepared_media::{FILESYSTEM_OVERRIDE, Filesystem};
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            FILESYSTEM_OVERRIDE.with(|hook| *hook.borrow_mut() = None);
        }
    }
    let _reset = Reset;
    let pretend = |id: Option<u64>| {
        FILESYSTEM_OVERRIDE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |path: &Path| {
                path.extension()
                    .is_some_and(|e| e == "tap")
                    .then_some(Filesystem { device: 1, id })
            }));
        });
    };
    let f = Fixture::legacy_library(2);
    f.reaudit(10);
    let system = |id: i64| f.evidence().verified_systems.get(&id).cloned();
    pretend(Some(7));
    let path = f.root.join("g0000.tap");
    let held = system(1).expect("a local match settles it");
    assert_eq!(held.current_for(&path), Some("ZX Spectrum"));
    // The same match on weak storage does not, nor one held from before.
    pretend(None);
    assert!(system(1).is_none());
    assert_eq!(held.current_for(&path), None);
    pretend(Some(7));
    assert!(system(1).is_some());

    // A replaced game whose whole recorded stamp is the one such storage
    // shows (measured on Ratarmount: same inode, size and time, no ctime).
    let mut other = body(1);
    other[0] ^= 1;
    let replaced = f.root.join("g0001.tap");
    renumber(&replaced, &other);
    let now = crate::identity_source::hashing::FileFingerprint::observe(&replaced).unwrap();
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    let bytes: Vec<u8> = conn
        .query_row(
            "SELECT facts_json FROM library_dat_identities WHERE archive_id = 2",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let mut facts: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    facts["audit_file"] = serde_json::to_value(&now).unwrap();
    conn.execute(
        "UPDATE library_dat_identities SET facts_json = ?1 WHERE archive_id = 2",
        [serde_json::to_vec(&facts).unwrap()],
    )
    .unwrap();
    pretend(None);
    assert!(system(2).is_none(), "never launch evidence");
    // Nor is it listed as current: its earlier match is history only, and
    // so is the first game's, whose content did not change.
    use crate::database::WeakStorageOutcome as Outcome;
    let outcome = |id: i64| {
        f.evidence()
            .weak_storage
            .get(&id)
            .map(|found| found.outcome)
    };
    let never_evidence = |id: i64| {
        let evidence = f.evidence();
        assert!(!evidence.exact.contains_key(&id));
        assert!(!evidence.states.contains_key(&id));
        assert!(!evidence.exact_hashes.contains_key(&id));
        assert!(!evidence.current_hashes.contains_key(&id));
        assert!(!evidence.verified_systems.contains_key(&id));
    };
    for id in [1, 2] {
        assert_eq!(f.statuses()[&id], Status::ContentUnconfirmed);
        assert_eq!(outcome(id), Some(Outcome::PreviouslyMatched));
        never_evidence(id);
    }

    // A changed inode (a remount) does not lose that history either.
    renumber(&path, &body(0));
    assert_eq!(outcome(1), Some(Outcome::PreviouslyMatched));
    // A size that differs is a change, whatever the storage.
    let resize = |by: i64| {
        conn.execute(
            "UPDATE archives SET size_bytes = size_bytes + ?1 WHERE id = 1",
            [by],
        )
        .unwrap();
    };
    f.sized();
    resize(1);
    let catalogues = f.configured();
    let status = || {
        Database::open_read_only(&f.db)
            .unwrap()
            .saved_dat_evidence_status_for(&catalogues, 1)
            .unwrap()[0]
            .status
    };
    assert_eq!(status(), Status::FileChanged);
    resize(-1);
    assert_eq!(status(), Status::ContentUnconfirmed);

    // Never read in bulk.
    let plan = f.plan();
    assert_eq!((plan.games(), plan.blocked.len()), (0, 2));
    assert!(
        plan.blocked
            .iter()
            .all(|b| b.block == crate::dat::reaudit::ReauditBlock::RemoteStorage)
    );

    // One game, when asked, is read by content. A match then holds for this
    // session, but is never evidence for anything else.
    let check = |id| {
        let one = crate::dat::reaudit::plan_reaudit_for_game(&f.db, &catalogues, id).unwrap();
        let report = f
            .reaudit_with(&one, 10, &AtomicBool::new(false), &|_| {})
            .unwrap();
        (report.verified, report.no_match)
    };
    // A kernel that cannot tell mounts apart never grants a session.
    let session = if crate::catalogue_health::mount_ids_are_unique() {
        Outcome::VerifiedThisSession
    } else {
        Outcome::PreviouslyMatched
    };
    let forget = || crate::identity_source::hashing::forget_session_reads_under(&f.root);
    assert_eq!(check(1), (1, 0));
    assert_eq!(outcome(1), Some(session));
    never_evidence(1);
    // After a restart it is history again.
    forget();
    assert_eq!(outcome(1), Some(Outcome::PreviouslyMatched));
    // A detectable change ends it for good, even if it goes away again.
    assert_eq!(check(1), (1, 0));
    renumber(&path, &body(0));
    assert_eq!(outcome(1), Some(Outcome::PreviouslyMatched));
    // So does another mount at the same place with the same metadata.
    assert_eq!(check(1), (1, 0));
    assert_eq!(outcome(1), Some(session));
    crate::catalogue_health::test_mounts::simulate(&path);
    assert_eq!(outcome(1), Some(Outcome::PreviouslyMatched));

    // Replaced content is found out, and stays so after a restart.
    assert_eq!(check(2), (0, 1));
    assert_eq!(outcome(2), Some(Outcome::NotMatched));
    never_evidence(2);
    forget();
    assert_eq!(outcome(2), Some(Outcome::NotMatched));
}

#[test]
fn a_catalogue_replaced_during_a_run_never_lends_its_old_identity() {
    let f = Fixture::legacy_library(3);
    let old_sha = f.preview().sha256.clone();
    let swapped = Cell::new(false);
    let report = f
        .reaudit_with(&f.plan(), 10, &AtomicBool::new(false), &|p| {
            if matches!(p, ReauditProgress::Audit(DatAuditProgress::Hashing { .. }))
                && !swapped.replace(true)
            {
                f.write_games_dat(2, "v2");
            }
        })
        .unwrap();
    // The first attempt is refused; the retry is bound to the new bytes,
    // which no longer list the third game.
    assert!(report.stopped.is_none(), "{report:?}");
    assert_eq!((report.verified, report.no_match), (2, 1));
    let new_sha = f.preview().sha256.clone();
    assert_ne!(old_sha, new_sha);
    for id in 1..=3 {
        assert_eq!(f.facts(id)["source"]["catalogue_sha256"], new_sha.as_str());
    }
    assert!(f.statuses().values().all(|s| *s == Status::Current));
}

/// What counts as verified, by the library's evidence and by the counts.
fn verified_now(f: &Fixture) -> usize {
    let states = f.evidence().states;
    let verified = |state: &&LibraryDatState| **state == LibraryDatState::Verified;
    states.values().filter(verified).count()
}

/// A list that got new contents takes no game out of the verified ones: each
/// stands by the older revision, and is planned, until its check is saved.
#[test]
fn a_changed_catalogue_keeps_its_verified_games_until_their_new_check_is_saved() {
    let f = Fixture::legacy_library(3);
    f.reaudit(10);
    // The third game is not in the new revision.
    f.write_games_dat(2, "v2");
    let older = |f: &Fixture| {
        let statuses = f.statuses();
        statuses
            .values()
            .filter(|s| **s == Status::OlderRevision)
            .count()
    };
    assert_eq!((older(&f), verified_now(&f)), (3, 3));
    assert_eq!(f.plan().games(), 0, "no list is asked alone");
    let registry = f.registry();
    let whole = |f: &Fixture| {
        first_matching::plan_with(&f.db, first_matching::inputs_for(&registry, f)).plan
    };
    let plan = whole(&f);
    assert_eq!(plan.by_status().get(&Status::OlderRevision), Some(&3));

    // A stopped check has no answer.
    let stopped = f
        .reaudit_with(&plan, 10, &AtomicBool::new(true), &|_| {})
        .unwrap();
    assert_eq!((stopped.saved, older(&f), verified_now(&f)), (0, 3, 3));
    // Nor has one whose save fails.
    let sql = |text: &str| {
        rusqlite::Connection::open(&f.db)
            .unwrap()
            .execute_batch(text)
            .unwrap();
    };
    sql(
        "CREATE TRIGGER no_save BEFORE UPDATE ON library_dat_identities \
         BEGIN SELECT RAISE(ABORT, 'no space'); END;",
    );
    let failed = f.reaudit_with(&whole(&f), 10, &AtomicBool::new(false), &|_| {});
    assert!(failed.is_err() || failed.unwrap().saved == 0);
    assert_eq!((older(&f), verified_now(&f)), (3, 3));
    sql("DROP TRIGGER no_save;");

    let report = f
        .reaudit_with(&whole(&f), 10, &AtomicBool::new(false), &|_| {})
        .unwrap();
    assert_eq!((report.verified, report.no_match), (2, 1));
    assert!(f.statuses().values().all(|s| *s == Status::Current));
    let states = f.evidence().states;
    assert_eq!(states.get(&3), Some(&LibraryDatState::NoMatch));
    assert_eq!(verified_now(&f), 2);
}

/// A list EmuWiz updates by itself got new contents: what was verified goes on
/// counting; only what was not verified, and arcade sets, which nothing checks
/// again by itself, are marked.
#[test]
fn a_list_that_was_updated_takes_no_verification_away() {
    let f = Fixture::legacy_library(3);
    f.reaudit(10);
    f.add(4, "other.tap", Some(&body(9)), Some("ZX Spectrum"));
    f.run();
    let sql = |text: &str| {
        let connection = rusqlite::Connection::open(&f.db).unwrap();
        connection.execute_batch(text).unwrap();
    };
    for (number, (state, kind)) in [
        ("complete", "no_intro"),
        ("incomplete", "no_intro"),
        ("complete", "m_a_m_e_arcade"),
    ]
    .iter()
    .enumerate()
    {
        sql(&format!(
            "INSERT INTO dat_set_audit_results (archive_id, archive_path, source_id, \
               game_name, set_state_json, dependency_state_json, ecosystem, audited_at, \
               stale, exhaustive) \
             VALUES ({}, X'0{number}', 'synthetic', '{state} {kind}', '\"{state}\"', \
               '\"satisfied\"', '\"{kind}\"', 'now', 0, 1);",
            number + 1
        ));
    }
    f.write_games_dat(2, "v2");
    for _ in 0..2 {
        Database::open_or_create(&f.db)
            .unwrap()
            .mark_results_of_other_content(&[("synthetic".into(), None)], &Default::default())
            .unwrap();
        assert_eq!(verified_now(&f), 3);
        let connection = rusqlite::Connection::open(&f.db).unwrap();
        let marked = |sql: &str| -> String {
            connection
                .query_row(sql, [], |row| row.get(0))
                .unwrap_or_default()
        };
        assert_eq!(
            marked(
                "SELECT group_concat(archive_id) FROM library_dat_identities \
                    WHERE revision_marked_stale"
            ),
            "4"
        );
        assert_eq!(
            marked("SELECT group_concat(game_name) FROM dat_set_audit_results WHERE stale"),
            "incomplete no_intro,complete m_a_m_e_arcade"
        );
    }
}

/// A game's own change, and a list the person took off, end the result as
/// before.
#[test]
fn an_older_revision_says_nothing_about_a_changed_file_or_a_removed_list() {
    let f = Fixture::legacy_library(2);
    f.reaudit(10);
    f.write_games_dat(2, "v2");
    std::fs::write(f.root.join("g0000.tap"), b"rewritten after the check!!").unwrap();
    assert_eq!(f.statuses()[&1], Status::FileChanged);
    assert_eq!(verified_now(&f), 1);
    let without = Database::open_read_only(&f.db)
        .unwrap()
        .current_library_dat_evidence(&Default::default())
        .unwrap();
    assert!(without.states.is_empty());
}

/// An import let a list go that no list in use replaces: its results stand,
/// under an id of their own, until a check finds the game in none of the lists.
#[test]
fn results_of_a_list_an_import_let_go_stand_until_the_next_answer() {
    use crate::dat::reaudit::carry_over_then_mark;
    let f = Fixture::legacy_library(2);
    f.reaudit(10);
    let none = std::collections::HashMap::new();
    let lists = std::collections::HashMap::new();
    let gone = ["synthetic".to_string()];
    for _ in 0..2 {
        carry_over_then_mark(&f.db, &lists, &none, &[], &gone, &Default::default()).unwrap();
    }
    let verified = || {
        Database::open_read_only(&f.db)
            .unwrap()
            .current_library_dat_evidence(&lists)
            .unwrap()
            .exact
            .len()
    };
    assert_eq!(verified(), 2);
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute(
            "INSERT INTO dat_catalogue_set_no_matches \
             VALUES (1, X'00', 'ZX Spectrum', 's', 1, '9999-01-01T00:00:00Z', X'7B7D')",
            [],
        )
        .unwrap();
    assert_eq!(verified(), 1, "the first game has its new answer");

    // The list is back: its results are its own again.
    carry_over_then_mark(
        &f.db,
        &f.configured(),
        &none,
        &gone,
        &[],
        &Default::default(),
    )
    .unwrap();
    assert!(f.statuses().values().all(|s| *s == Status::Current));
}

/// Undo of an import puts an earlier list back: what only the newer one had is
/// not verified by it any more.
#[test]
fn a_list_taken_back_leaves_no_game_verified_by_what_it_was_meanwhile() {
    use crate::dat::reaudit::carry_over_then_mark;
    let f = Fixture::legacy_library(3);
    f.reaudit(10);
    f.write_games_dat(2, "v0");
    let changed = ["synthetic".to_string()];
    let back = std::collections::BTreeSet::from(changed.clone());
    let none = std::collections::HashMap::new();
    carry_over_then_mark(&f.db, &f.configured(), &none, &changed, &[], &back).unwrap();
    assert_eq!(verified_now(&f), 2);
    assert_eq!(f.statuses()[&3], Status::CatalogueChanged);
}

/// A pack numbers its lists anew: the list of these games comes under an id
/// where none was in use, with one entry changed. What that id had before ends;
/// the game of the changed entry, and its second copy, stand by the older
/// revision, also when the step is done again after an interruption.
#[test]
fn a_list_that_comes_back_under_a_new_id_takes_no_verification_away() {
    use crate::dat::reaudit::carry_over_then_mark;
    let f = Fixture::legacy_library(3);
    f.add(4, "copy.tap", Some(&body(2)), Some("ZX Spectrum"));
    f.run();
    f.reaudit(10);
    assert_eq!(verified_now(&f), 4);
    // The third game has other contents in the new revision.
    f.write_games_dat(2, "v2");
    let mut list = f.configured().remove("synthetic").unwrap();
    list.source_id = "new-id".into();
    list.display_name = "TOSEC: Sinclair ZX Spectrum - Games - [TAP]".into();
    let lists = std::collections::HashMap::from([("new-id".to_string(), list)]);
    let verified = || {
        Database::open_read_only(&f.db)
            .unwrap()
            .current_library_dat_evidence(&lists)
            .unwrap()
            .exact
            .len()
    };
    let sql = |sql: &str| {
        let connection = rusqlite::Connection::open(&f.db).unwrap();
        connection.execute_batch(sql).unwrap();
    };
    // Left from a list that was switched off under the same id: this one ends.
    f.add(5, "left.tap", Some(&body(9)), Some("ZX Spectrum"));
    sql(
        "INSERT INTO library_dat_identities (archive_id, dat_source_id, dat_ecosystem, \
           source_revision, verification_state, completeness, audited_at, \
           revision_marked_stale, facts_json, created_at, updated_at) \
         SELECT 5, 'new-id', dat_ecosystem, 'v0', verification_state, completeness, \
           audited_at, 0, CAST(json_set(CAST(facts_json AS TEXT), \
             '$.source.catalogue_sha256', 'other') AS BLOB), created_at, updated_at \
         FROM library_dat_identities WHERE archive_id = 3;",
    );
    let (none, changed, gone) = (
        std::collections::HashMap::new(),
        ["new-id".to_string()],
        ["synthetic".to_string()],
    );
    let back = std::collections::BTreeSet::from(changed.clone());
    // Cut off at each of its steps in turn: no result is ever missing.
    let standing = || -> i64 {
        rusqlite::Connection::open(&f.db)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM library_dat_identities WHERE archive_id < 5 \
                 AND verification_state = 'verified_single_match' \
                 AND revision_marked_stale = 0",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    for step in [
        "dat_source_id ON library_dat_identities WHEN NEW.dat_source_id = 'new-id'",
        "dat_source_id ON library_dat_identities WHEN NEW.dat_source_id LIKE 'kept-list:%'",
        "revision_marked_stale ON library_dat_identities WHEN NEW.revision_marked_stale",
    ] {
        sql(&format!(
            "CREATE TRIGGER stop BEFORE UPDATE OF {step} \
             BEGIN SELECT RAISE(ABORT, 'cut off'); END;"
        ));
        let cut = carry_over_then_mark(&f.db, &lists, &none, &changed, &gone, &back);
        assert!(cut.is_err(), "{step}");
        assert_eq!(standing(), 4, "{step}");
        sql("DROP TRIGGER stop;");
    }
    for _ in 0..2 {
        carry_over_then_mark(&f.db, &lists, &none, &changed, &gone, &back).unwrap();
        assert_eq!(verified(), 4);
        let marked: i64 = rusqlite::Connection::open(&f.db)
            .unwrap()
            .query_row(
                "SELECT SUM(revision_marked_stale * archive_id) FROM library_dat_identities",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(marked, 5, "only what the id had before is marked");
    }
    sql("INSERT INTO dat_catalogue_set_no_matches \
         VALUES (3, X'00', 'ZX Spectrum', 's', 1, '9999-01-01T00:00:00Z', X'7B7D');");
    assert_eq!(verified(), 3, "the third game has its new answer");
}

#[test]
fn a_second_run_on_the_same_library_is_refused_while_one_is_running() {
    let f = Fixture::legacy_library(2);
    let plan = f.plan();
    let refused = Cell::new(None);
    let report = f
        .reaudit_with(&plan, 10, &AtomicBool::new(false), &|p| {
            if matches!(p, ReauditProgress::SetStarted { .. }) {
                refused.set(Some(
                    f.reaudit_with(&plan, 10, &AtomicBool::new(false), &|_| {})
                        .map(|_| ()),
                ));
            }
        })
        .unwrap();
    let refused = refused.take().unwrap().unwrap_err();
    assert!(refused.starts_with("Not started"), "{refused}");
    assert!(
        refused.contains("ZX Spectrum is being checked now"),
        "{refused}"
    );
    assert_eq!(report.verified, 2);
}

#[test]
fn missing_files_symlinks_and_unknown_systems_are_never_checked_or_changed() {
    let f = Fixture::legacy_library(4);
    let before = f.dat_rows();
    // 1: storage gone. 2: swapped for a symlink to another game's file.
    // 3: system no longer known.
    std::fs::remove_file(f.root.join("g0000.tap")).unwrap();
    std::fs::remove_file(f.root.join("g0001.tap")).unwrap();
    std::os::unix::fs::symlink(f.root.join("g0003.tap"), f.root.join("g0001.tap")).unwrap();
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute("DELETE FROM platform_assignments WHERE archive_id = 3", [])
        .unwrap();
    let plan = plan_reaudit(&f.db, &f.configured()).unwrap();
    let blocks: BTreeMap<i64, ReauditBlock> = plan
        .blocked
        .iter()
        .map(|b| (b.archive_id, b.block))
        .collect();
    assert_eq!(blocks.get(&1), Some(&ReauditBlock::FileUnavailable));
    assert_eq!(blocks.get(&3), Some(&ReauditBlock::SystemUnknown));
    assert_eq!(plan.games(), 2);
    let report = f
        .reaudit_with(&plan, 10, &AtomicBool::new(false), &|_| {})
        .unwrap();
    assert_eq!((report.verified, report.saved), (1, 1));
    assert_eq!(report.not_checked.len(), 1);
    assert_eq!(report.not_checked[0].archive_id, 2);
    assert!(report.not_checked[0].reason.contains("symlink"));
    // Rows 1 to 3 are byte for byte what they were.
    let after = f.dat_rows();
    for id in 1..=3 {
        assert_eq!(
            before.iter().find(|r| r.0 == id),
            after.iter().find(|r| r.0 == id)
        );
    }
}

/// A game link to a file elsewhere on this computer is checked through it
/// and its result saved under the link; a link pointed elsewhere after the
/// check was planned is a changed file.
#[test]
fn a_link_to_a_game_file_elsewhere_on_this_computer_is_checked_through_it() {
    let f = Fixture::legacy_library(2);
    let elsewhere = f.dir.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::rename(f.root.join("g0001.tap"), elsewhere.join("g0001.tap")).unwrap();
    std::os::unix::fs::symlink(elsewhere.join("g0001.tap"), f.root.join("g0001.tap")).unwrap();
    let plan = plan_reaudit(&f.db, &f.configured()).unwrap();
    assert_eq!(plan.games(), 2, "{:?}", plan.blocked);
    let report = f
        .reaudit_with(&plan, 10, &AtomicBool::new(false), &|_| {})
        .unwrap();
    assert!(report.not_checked.is_empty(), "{:?}", report.not_checked);
    assert_eq!((report.verified, report.saved), (2, 2));
    assert_eq!(
        f.statuses()
            .values()
            .filter(|s| **s == Status::MissingProof)
            .count(),
        0
    );
}

#[test]
fn an_unavailable_catalogue_blocks_its_rows_instead_of_guessing() {
    let f = Fixture::legacy_library(2);
    let plan = plan_reaudit(&f.db, &Default::default()).unwrap();
    assert_eq!(plan.games(), 0);
    assert!(
        plan.blocked
            .iter()
            .all(|b| b.block == ReauditBlock::CatalogueUnavailable)
    );
    assert_eq!(plan.blocked.len(), 2);
}

#[test]
fn a_run_only_touches_rows_in_its_plan() {
    let f = Fixture::legacy_library(4);
    let plan = f.plan().truncated(1);
    assert_eq!(plan.games(), 1);
    let report = f
        .reaudit_with(&plan, 10, &AtomicBool::new(false), &|_| {})
        .unwrap();
    assert_eq!((report.verified, report.saved), (1, 1));
    assert_eq!(
        f.statuses()
            .values()
            .filter(|s| **s == Status::MissingProof)
            .count(),
        3
    );
}

#[test]
fn a_game_that_leaves_the_library_under_a_set_is_not_saved_and_the_others_are() {
    // Three sets of two games. While the second set is read, its first game
    // leaves the library. Nothing is saved for it, everything else is saved
    // under its own id, and the third set still gets its turn.
    let f = Fixture::legacy_library(6);
    let report = f
        .reaudit_with(&f.plan(), 2, &AtomicBool::new(false), &|p| {
            if matches!(&p, ReauditProgress::Audit(DatAuditProgress::Hashing { file_name, .. }) if file_name.contains("g0002"))
            {
                rusqlite::Connection::open(&f.db)
                    .unwrap()
                    .execute_batch(
                        "DELETE FROM screenscraper_enrichments WHERE archive_id = 3;
                         DELETE FROM library_dat_identities WHERE archive_id = 3;
                         DELETE FROM verified_identity_facts WHERE archive_id = 3;
                         DELETE FROM platform_assignments WHERE archive_id = 3;
                         DELETE FROM archive_scan_observations WHERE archive_id = 3;
                         DELETE FROM archives WHERE id = 3;",
                    )
                    .unwrap();
            }
        })
        .unwrap();
    assert!(report.stopped.is_none(), "{report:?}");
    assert_eq!((report.verified, report.saved), (5, 5), "{report:?}");
    assert!(
        report.not_checked.iter().all(|note| note.archive_id == 3),
        "{report:?}"
    );
    assert!(f.notes().iter().all(|note| note.archive_id == 3));
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    let saved: Vec<(i64, String)> = conn
        .prepare("SELECT archive_id, facts_json FROM library_dat_identities ORDER BY archive_id")
        .unwrap()
        .query_map([], |r| {
            let facts: Vec<u8> = r.get(1)?;
            Ok((r.get(0)?, String::from_utf8(facts).unwrap()))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let ids: Vec<i64> = saved.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, [1, 2, 4, 5, 6]);
    for (id, facts) in &saved {
        for other in 1..=6 {
            let name = format!("Game {:04}", other - 1);
            assert_eq!(facts.contains(&name), other == *id, "{id}: {facts}");
        }
    }
    assert!(f.statuses().values().all(|s| *s != Status::MissingProof));
}

/// Games added to the library outside the set during a run cannot harm what
/// the set saves, so the set is saved as usual.
#[test]
fn games_added_elsewhere_in_the_library_during_a_run_do_not_stop_it() {
    let f = Fixture::legacy_library(2);
    let next = Cell::new(100);
    let report = f
        .reaudit_with(&f.plan(), 10, &AtomicBool::new(false), &|p| {
            if matches!(p, ReauditProgress::Audit(DatAuditProgress::Hashing { .. })) {
                let id = next.replace(next.get() + 1);
                f.add(id, &format!("new{id}.tap"), Some(b"x"), None);
            }
        })
        .unwrap();
    assert!(report.stopped.is_none(), "{report:?}");
    assert_eq!(report.saved, 2, "{report:?}");
}

// ---- Eligible, not applicable, skipped: every saved result counted once ----

impl Fixture {
    /// A game on another system with an old "not in this catalogue" result
    /// from this (Spectrum) catalogue: what a whole-library check against
    /// the wrong system's catalogue used to leave behind.
    fn add_wrong_system_no_match(&self, id: i64, name: &str, platform: Option<&str>) {
        self.add(id, name, Some(b"some other system's game"), platform);
        let mut facts = self.facts(1);
        facts["verification_state"] = serde_json::json!({"state": "no_match"});
        for key in [
            "matched_entries",
            "ambiguous_candidates",
            "candidate_provenance",
        ] {
            facts[key] = serde_json::json!([]);
        }
        facts["canonical"] = serde_json::json!({"canonical_dat_name": null, "canonical_rom_name": null, "region": null, "revision": null});
        facts["hash_evidence"]["matched_algorithm"] = serde_json::Value::Null;
        facts["hash_evidence"]["matched_value"] = serde_json::Value::Null;
        let conn = rusqlite::Connection::open(&self.db).unwrap();
        conn.execute(
            "INSERT INTO library_dat_identities(archive_id,dat_source_id,dat_ecosystem,source_revision,verification_state,completeness,audited_at,facts_json,created_at,updated_at) \
             SELECT ?1, dat_source_id, dat_ecosystem, source_revision, 'no_match', completeness, audited_at, ?2, created_at, updated_at \
             FROM library_dat_identities WHERE archive_id = 1",
            rusqlite::params![id, serde_json::to_vec(&facts).unwrap()],
        )
        .unwrap();
    }
}

#[test]
fn old_no_match_results_from_another_systems_catalogue_are_not_applicable_and_left_alone() {
    let f = Fixture::legacy_library(3);
    // The owner's real case: other systems' files once compared with this
    // catalogue. One has no known system at all.
    f.add_wrong_system_no_match(10, "disk.d88", Some("NEC PC-8801"));
    f.add_wrong_system_no_match(11, "storyware.md", Some("Sega Pico"));
    f.add_wrong_system_no_match(12, "mystery.bin", None);
    let before = f.dat_rows();
    let plan = f.plan();
    let tally = plan.tally();
    assert!(tally.is_consistent(), "{tally:?}");
    assert_eq!(
        (
            tally.saved_results,
            tally.eligible,
            tally.not_applicable,
            tally.skipped,
            tally.current
        ),
        (6, 3, 3, 0, 0)
    );
    assert!(
        plan.blocked.iter().all(
            |b| b.block == ReauditBlock::DoesNotApply && b.status == Some(Status::DoesNotApply)
        )
    );
    let report = f
        .reaudit_with(&plan, 10, &AtomicBool::new(false), &|_| {})
        .unwrap();
    let tally = report.tally(&plan);
    assert!(tally.is_consistent(), "{tally:?}");
    assert_eq!(
        (
            tally.completed,
            tally.verified,
            tally.failed,
            tally.not_reached,
            tally.not_applicable
        ),
        (3, 3, 0, 0, 3)
    );
    // The historical results are kept byte for byte: not rewritten, not
    // deleted, not copied to the replaced-evidence table, no note.
    let after = f.dat_rows();
    for id in 10..=12 {
        assert_eq!(
            before.iter().find(|r| r.0 == id),
            after.iter().find(|r| r.0 == id),
            "row {id}"
        );
    }
    assert!(f.history().iter().all(|h| h.0 < 10));
    assert!(f.notes().is_empty());
    // And they never become evidence of anything.
    let e = f.evidence();
    assert!((10..=12).all(|id| !e.states.contains_key(&id)));
    // Afterwards nothing is eligible; they are still counted, apart.
    let tally = f.plan().tally();
    assert_eq!(
        (tally.eligible, tally.current, tally.not_applicable),
        (0, 3, 3)
    );
}

#[test]
fn a_saved_match_for_a_game_now_on_another_system_is_checked_refused_and_counted_as_failed() {
    let f = Fixture::legacy_library(3);
    // Game 2 was verified against this catalogue; it is now assigned to a
    // system the catalogue is not for. The saved positive is not silently
    // dropped as "not applicable": it is eligible, and the check refuses it.
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    conn.execute(
        "UPDATE platform_assignments SET platform = 'Amstrad CPC' WHERE archive_id = 2",
        [],
    )
    .unwrap();
    let before = f.dat_rows();
    let plan = f.plan();
    assert_eq!(
        (plan.games(), plan.not_applicable(), plan.groups.len()),
        (3, 0, 2)
    );
    let report = f
        .reaudit_with(&plan, 10, &AtomicBool::new(false), &|_| {})
        .unwrap();
    let tally = report.tally(&plan);
    assert!(tally.is_consistent(), "{tally:?}");
    assert_eq!((tally.verified, tally.failed, tally.not_reached), (2, 1, 0));
    assert!(report.stopped.is_none(), "{report:?}");
    assert_eq!(report.not_checked[0].archive_id, 2);
    assert!(
        report.not_checked[0].reason.contains("incompatible"),
        "{:?}",
        report.not_checked
    );
    // Its old row is untouched, it is not current, and the reason is kept.
    assert_eq!(
        before.iter().find(|r| r.0 == 2),
        f.dat_rows().iter().find(|r| r.0 == 2)
    );
    assert_eq!(f.statuses()[&2], Status::MissingProof);
    assert_eq!(
        f.notes().iter().map(|n| n.archive_id).collect::<Vec<_>>(),
        vec![2]
    );
}

#[test]
fn a_catalogue_that_names_several_systems_verifies_nothing_until_a_system_is_chosen() {
    let f = Fixture::legacy_library(2);
    // The same catalogue file is replaced by one whose header names more
    // than one system. Nobody chose which: nothing may be verified from it.
    let entries = std::fs::read_to_string(&f.dat).unwrap();
    std::fs::write(
        &f.dat,
        entries.replace(
            "Sinclair ZX Spectrum - Games - [TAP]",
            "IBM - PC and Compatibles",
        ),
    )
    .unwrap();
    let before = f.dat_rows();
    let plan = f.plan();
    assert_eq!(plan.games(), 2);
    let report = f
        .reaudit_with(&plan, 10, &AtomicBool::new(false), &|_| {})
        .unwrap();
    let tally = report.tally(&plan);
    assert!(tally.is_consistent(), "{tally:?}");
    assert_eq!(
        (tally.completed, tally.failed, tally.not_reached),
        (0, 2, 0)
    );
    assert_eq!(f.dat_rows(), before);
    assert!(f.evidence().states.is_empty());
}

#[test]
fn a_limited_or_stopped_run_still_counts_every_saved_result_once() {
    let f = Fixture::legacy_library(5);
    f.add_wrong_system_no_match(10, "disk.d88", Some("NEC PC-8801"));
    let plan = f.plan().truncated(4);
    let tally = plan.tally();
    assert!(tally.is_consistent(), "{tally:?}");
    assert_eq!(
        (tally.eligible, tally.skipped, tally.not_applicable),
        (4, 1, 1)
    );
    let cancel = AtomicBool::new(false);
    let report = f
        .reaudit_with(&plan, 2, &cancel, &|p| {
            if matches!(p, ReauditProgress::SetSaved { .. }) {
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .unwrap();
    let tally = report.tally(&plan);
    assert!(tally.is_consistent(), "{tally:?}");
    assert_eq!(
        (
            tally.saved_results,
            tally.eligible,
            tally.completed,
            tally.not_reached,
            tally.skipped,
            tally.not_applicable
        ),
        (6, 4, 2, 2, 1, 1)
    );
}

// ---- Process kill and restart -------------------------------------------
//
// A child process runs the re-check and is killed (SIGKILL) at arbitrary
// moments. After every kill the database must hold only two kinds of row:
// the untouched legacy row, or complete current proof that an independent
// re-hash of the file agrees with. Nothing in between may be visible.

const KILL_DIR: &str = "EMUWIZ_TEST_REAUDIT_KILL_DIR";
const KILL_SET: usize = 3;
/// How many sets one child saves before it only waits to be killed, so that no
/// child can finish the whole library however late the kill comes.
const KILL_SETS_PER_CHILD: usize = 2;

/// The child half: only does anything when the parent set [`KILL_DIR`].
#[test]
#[ignore = "child process of the kill tests; does nothing on its own"]
fn kill_child_runs_the_recheck() {
    let Some(dir) = std::env::var_os(KILL_DIR).map(PathBuf::from) else {
        return;
    };
    let f = Fixture {
        dir: tempfile::tempdir().unwrap(),
        db: dir.join("library.sqlite3"),
        dat: dir.join("spectrum.dat"),
        root: dir.join("roms"),
    };
    let plan = plan_reaudit(&f.db, &f.configured()).unwrap();
    std::fs::write(dir.join("child-started"), b"").unwrap();
    let saved = std::cell::Cell::new(0);
    let report = f
        .reaudit_with(&plan, KILL_SET, &AtomicBool::new(false), &|p| {
            if !matches!(p, ReauditProgress::SetSaved { .. }) {
                return;
            }
            saved.set(saved.get() + 1);
            if saved.get() == KILL_SETS_PER_CHILD {
                std::fs::write(dir.join("child-waiting"), b"").unwrap();
                // Bounded, in case the parent is gone.
                std::thread::sleep(std::time::Duration::from_secs(120));
                panic!("the parent never killed this child");
            }
        })
        .unwrap();
    assert!(report.stopped.is_none(), "{report:?}");
    std::fs::write(dir.join("child-finished"), b"").unwrap();
}

fn spawn_kill_child(dir: &Path) -> std::process::Child {
    let _ = std::fs::remove_file(dir.join("child-started"));
    let _ = std::fs::remove_file(dir.join("child-finished"));
    let _ = std::fs::remove_file(dir.join("child-waiting"));
    std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "dat::library_verification::tests::reaudit::kill_child_runs_the_recheck",
            "--ignored",
            "--test-threads=1",
        ])
        .env(KILL_DIR, dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

fn wait_for(path: &Path, child: &mut std::process::Child) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !path.exists() {
        if child.try_wait().unwrap().is_some() || std::time::Instant::now() > deadline {
            return path.exists();
        }
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
    true
}

/// What a killed writer may leave: SQLite's own rollback journal, over which
/// EmuWiz refuses to open the library. The way back is the copy-first
/// recovery: prepare (which must leave the library untouched and still
/// refused), then the explicit apply. Returns whether that was needed.
fn recover_like_the_documented_procedure(f: &Fixture) -> bool {
    if Database::open_read_only(&f.db).is_ok() {
        return false;
    }
    let mut journal = f.db.as_os_str().to_os_string();
    journal.push("-journal");
    let before = (
        std::fs::read(&f.db).unwrap(),
        std::fs::read(&journal).unwrap(),
    );
    let receipt = crate::prepare_journal_recovery(&f.db).unwrap();
    assert_eq!(
        before,
        (
            std::fs::read(&f.db).unwrap(),
            std::fs::read(&journal).unwrap()
        ),
        "preparing a recovery changed the library"
    );
    assert!(Database::open_read_only(&f.db).is_err());
    assert!(receipt.opens_as_current_library, "{receipt:?}");
    crate::apply_journal_recovery(&f.db, &receipt.recovery_dir).unwrap();
    Database::open_read_only(&f.db).expect("the library opens after recovery");
    true
}

/// Every saved row is either the untouched legacy row or complete current
/// proof that an independent re-hash agrees with. Returns the current count.
fn assert_only_whole_states(f: &Fixture, legacy: &BTreeMap<i64, Vec<u8>>) -> usize {
    let catalogue_sha256 = hex(&Sha256::digest(std::fs::read(&f.dat).unwrap()));
    let statuses = f.statuses();
    let rows: BTreeMap<i64, Vec<u8>> = f.dat_rows().into_iter().collect();
    assert_eq!(rows.len(), legacy.len(), "no row may appear or vanish");
    let history = f.history();
    let mut current = 0;
    for (id, bytes) in &rows {
        if bytes == &legacy[id] {
            assert_eq!(statuses[id], Status::MissingProof, "row {id}");
            assert!(
                history.iter().all(|h| h.0 != *id),
                "row {id} is unchanged yet has a replaced copy"
            );
            continue;
        }
        current += 1;
        assert_eq!(statuses[id], Status::Current, "row {id} is a partial state");
        let facts: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        assert_eq!(
            facts["verification_state"]["state"],
            "verified_single_match"
        );
        assert_eq!(
            facts["source"]["catalogue_sha256"],
            catalogue_sha256.as_str()
        );
        let path = PathBuf::from(facts["audit_file"]["path"].as_str().unwrap());
        let content = std::fs::read(&path).unwrap();
        assert_eq!(
            content,
            body(*id as usize - 1),
            "row {id} names another file"
        );
        let sha1: String = Sha1::digest(&content)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(facts["audited_hashes"]["sha1"], sha1.as_str(), "row {id}");
        // Its legacy row was kept exactly once, byte for byte.
        let kept: Vec<_> = history.iter().filter(|h| h.0 == *id).collect();
        assert_eq!(kept.len(), 1, "row {id}");
        assert_eq!(
            kept[0].3,
            serde_json::from_slice::<serde_json::Value>(&legacy[id]).unwrap()
        );
    }
    assert_eq!(history.len(), current);
    // Sets are saved whole: never a part of one.
    assert_eq!(current % KILL_SET, 0, "a set was saved in part");
    assert_eq!(f.evidence().exact.len(), current);
    current
}

#[test]
fn killing_the_process_at_any_moment_leaves_only_whole_sets_and_a_resumable_library() {
    const GAMES: usize = 60;
    let f = Fixture::legacy_library(GAMES);
    let legacy: BTreeMap<i64, Vec<u8>> = f.dat_rows().into_iter().collect();
    let dir = f.dir.path().to_path_buf();

    // How long one uninterrupted run takes here, on a copy.
    let copy = dir.join("calibration.sqlite3");
    std::fs::copy(&f.db, &copy).unwrap();
    let started = std::time::Instant::now();
    Fixture {
        dir: tempfile::tempdir().unwrap(),
        db: copy.clone(),
        dat: f.dat.clone(),
        root: f.root.clone(),
    }
    .reaudit(KILL_SET);
    let full_run = started.elapsed();
    std::fs::remove_file(&copy).unwrap();
    let _ = std::fs::remove_file(dir.join("calibration.sqlite3.recheck.lock"));

    // About two sets' worth of work, so that kills land in hashing, in commits
    // and between sets. Only a first guess: it is halved whenever a child got
    // as far as waiting (the timed run above was slow, say on a busy machine).
    let mut window = full_run.as_micros() as u64 * 2 * KILL_SET as u64 / GAMES as u64;
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let (mut kills, mut waited, mut journals, mut progressed) = (0, 0, 0, 0);
    let mut last = 0;
    for _ in 0..80 {
        if last == GAMES {
            break;
        }
        let mut child = spawn_kill_child(&dir);
        assert!(
            wait_for(&dir.join("child-started"), &mut child) || child.try_wait().unwrap().is_some()
        );
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        std::thread::sleep(std::time::Duration::from_micros(seed % window.max(1)));
        let ended = child.try_wait().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        // Read after its death, so nothing can change any more.
        let finished = dir.join("child-finished").exists();
        assert!(
            ended.is_none() || finished,
            "a child ended by itself without finishing: {ended:?}"
        );
        if dir.join("child-waiting").exists() {
            waited += 1;
            window /= 2;
        } else if !finished {
            // Killed while it was working.
            kills += 1;
        }
        if recover_like_the_documented_procedure(&f) {
            journals += 1;
        }
        let current = assert_only_whole_states(&f, &legacy);
        assert!(current >= last, "saved work was lost: {last} -> {current}");
        if current > last {
            progressed += 1;
        }
        last = current;
    }
    eprintln!(
        "kill test: {kills} kills while working, {waited} while waiting, {journals} left a rollback journal, {progressed} runs saved sets, {last}/{GAMES} current before the final run"
    );
    assert!(kills >= 5, "the test never interrupted a run ({kills})");
    // The lock died with the process; an ordinary run finishes the rest.
    let report = f.reaudit(KILL_SET);
    assert!(report.stopped.is_none(), "{report:?}");
    assert_eq!(report.verified, GAMES - last);
    assert_eq!(assert_only_whole_states(&f, &legacy), GAMES);
    assert!(f.plan().groups.is_empty());
}

// ---- Discovery import Undo ------------------------------------------------

#[test]
fn a_recheck_marks_only_the_discovery_imports_of_the_games_it_rewrote() {
    let f = Fixture::legacy_library(3);
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    // One import record for a re-checked game, one for a game the run never
    // reads, both untouched so far (as hand-built rows; a real import of game
    // 1 would already be marked by the write of its first DAT row).
    conn.execute_batch(
        "INSERT INTO discovery_import_operations VALUES('op','committed','then',NULL,x'7b7d');
         INSERT INTO discovery_import_records VALUES('op',1,1,x'61',x'2f612f61',x'7b7d',0);
         INSERT INTO discovery_import_records VALUES('op',900,1,x'62',x'2f612f62',x'7b7d',0);",
    )
    .unwrap();
    // Before the run, Undo of game 1's import is already refused: its saved
    // DAT row is a protected dependent row.
    let dependents: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM library_dat_identities WHERE archive_id = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dependents, 1);
    let report = f.reaudit(10);
    assert_eq!(report.verified, 3);
    let touched: BTreeMap<i64, i64> = conn
        .prepare("SELECT archive_id, touched FROM discovery_import_records")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(touched[&1], 1, "a rewritten game's import stays protected");
    assert_eq!(touched[&900], 0, "an unrelated import must not be marked");
}

// ---- Independent review tests (engine/recovery review of 8abe9b90), unmodified ----

/// A1. The group-level failure branch (reaudit.rs 605-626) pushes a note for
/// "the rest of the group". Every planned row must be counted exactly once,
/// and rows from the set that was already saved must not be among the notes.
#[test]
fn review_a_catalogue_that_fails_mid_group_accounts_for_every_row_once() {
    let f = Fixture::legacy_library(5);
    let plan = f.plan();
    let calls = Cell::new(0usize);
    // The catalogue goes away once the first set is saved: the sets of a run
    // keep the copy frozen at the start, so it is the file's digest that
    // refuses the next set, and the catalogue is looked up afresh after that.
    let catalogue_file = f.resolved().backing_path;
    let catalogue_bytes = std::fs::read(&catalogue_file).unwrap();
    let report = run_reaudit(
        &f.db,
        &plan,
        &|_| {
            let n = calls.replace(calls.get() + 1);
            if n == 0 {
                Ok(f.resolved())
            } else {
                Err("the catalogue went away".to_string())
            }
        },
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        ReauditLimits {
            max_games_per_set: 2,
            max_bytes_per_set: u64::MAX,
        },
        &|p| {
            if matches!(p, ReauditProgress::SetSaved { .. }) {
                let _ = std::fs::remove_file(&catalogue_file);
            }
        },
    )
    .unwrap();
    // Put the file back: the checks below read the library's saved state
    // against it.
    std::fs::write(&catalogue_file, &catalogue_bytes).unwrap();
    assert_eq!(report.planned, 5);
    assert_eq!(
        (report.verified, report.saved, report.sets_saved),
        (2, 2, 1),
        "{report:?}"
    );
    let mut noted: Vec<i64> = report.not_checked.iter().map(|n| n.archive_id).collect();
    noted.sort();
    assert_eq!(noted, vec![3, 4, 5], "{report:?}");
    assert_eq!(report.not_reached, 0, "{report:?}");
    assert_eq!(
        report.planned,
        report.verified
            + report.no_match
            + report.ambiguous
            + report.not_checked.len()
            + report.not_reached
    );
    let statuses = f.statuses();
    for id in [1, 2] {
        assert_eq!(statuses[&id], Status::Current, "row {id}");
    }
    for id in [3, 4, 5] {
        assert_eq!(statuses[&id], Status::MissingProof, "row {id}");
    }
    assert_eq!(f.evidence().exact.len(), 2);
}

/// A2. The same situation: the reason those three rows were not checked
/// should survive a restart like every other "not checked" reason does.
#[test]
fn review_rows_skipped_with_their_catalogue_keep_a_saved_reason() {
    let f = Fixture::legacy_library(5);
    let plan = f.plan();
    let calls = Cell::new(0usize);
    // The catalogue goes away once the first set is saved: the sets of a run
    // keep the copy frozen at the start, so it is the file's digest that
    // refuses the next set, and the catalogue is looked up afresh after that.
    let catalogue_file = f.resolved().backing_path;
    let catalogue_bytes = std::fs::read(&catalogue_file).unwrap();
    let report = run_reaudit(
        &f.db,
        &plan,
        &|_| {
            let n = calls.replace(calls.get() + 1);
            if n == 0 {
                Ok(f.resolved())
            } else {
                Err("the catalogue went away".to_string())
            }
        },
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        ReauditLimits {
            max_games_per_set: 2,
            max_bytes_per_set: u64::MAX,
        },
        &|p| {
            if matches!(p, ReauditProgress::SetSaved { .. }) {
                let _ = std::fs::remove_file(&catalogue_file);
            }
        },
    )
    .unwrap();
    std::fs::write(&catalogue_file, &catalogue_bytes).unwrap();
    assert_eq!(report.not_checked.len(), 3, "{report:?}");
    let mut saved_reasons: Vec<i64> = f.notes().iter().map(|n| n.archive_id).collect();
    saved_reasons.sort();
    assert_eq!(
        saved_reasons,
        vec![3, 4, 5],
        "the report lists these rows as not checked but no reason was saved for them"
    );
}

/// A3. One more file is replaced on every attempt of the same set. The retry
/// loop must end, every row must be reported once, and nothing may be saved
/// or promoted.
#[test]
fn review_a_different_file_changing_on_every_attempt_terminates() {
    let f = Fixture::legacy_library(4);
    let before = f.dat_rows();
    let armed = Cell::new(false);
    let next = Cell::new(0usize);
    let refusals = Cell::new(0usize);
    let report = f
        .reaudit_with(&f.plan(), 10, &AtomicBool::new(false), &|p| match p {
            ReauditProgress::SetStarted { .. } => armed.set(true),
            ReauditProgress::SetNotSaved { retrying, .. } => {
                refusals.set(refusals.get() + 1);
                armed.set(retrying);
            }
            ReauditProgress::Audit(DatAuditProgress::Hashing { .. }) => {
                if armed.replace(false) {
                    let n = next.replace(next.get() + 1);
                    if n < 4 {
                        let target = f.root.join(format!("g{n:04}.tap"));
                        let replacement = target.with_extension("new");
                        std::fs::write(&replacement, body(n)).unwrap();
                        std::fs::rename(&replacement, &target).unwrap();
                    }
                }
            }
            _ => {}
        })
        .unwrap();
    assert!(refusals.get() <= 5, "{} refusals", refusals.get());
    assert!(report.stopped.is_none(), "{report:?}");
    assert_eq!(
        (report.verified, report.saved, report.sets_saved),
        (0, 0, 0),
        "{report:?}"
    );
    let mut noted: Vec<i64> = report.not_checked.iter().map(|n| n.archive_id).collect();
    noted.sort();
    assert_eq!(noted, vec![1, 2, 3, 4], "{report:?}");
    assert_eq!(report.not_reached, 0, "{report:?}");
    assert_eq!(f.dat_rows(), before, "a refused set changed saved rows");
    assert!(f.history().is_empty());
    assert!(f.statuses().values().all(|s| *s == Status::MissingProof));
    assert!(f.evidence().states.is_empty());
    assert_eq!(f.notes().len(), 4);
}

/// A4. At 756d9740 `current_library_dat_evidence` skipped a row whose
/// catalogue is not configured *before* parsing its saved facts. It now
/// parses first (dat_current.rs 227-230), so one unreadable row belonging to
/// a removed catalogue fails the whole read that patches, trainers and the
/// library view depend on.
#[test]
fn review_an_unreadable_row_of_an_unconfigured_catalogue_is_still_skipped() {
    let f = Fixture::legacy_library(2);
    f.reaudit(10);
    assert_eq!(f.evidence().exact.len(), 2);
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute(
            "INSERT INTO library_dat_identities \
             (archive_id, dat_source_id, dat_ecosystem, source_revision, verification_state, \
              completeness, audited_at, revision_marked_stale, facts_json, created_at, updated_at) \
             VALUES (1, 'a-catalogue-that-was-removed', NULL, NULL, 'verified_single_match', \
                     'exhaustive', '2026-01-01T00:00:00Z', 0, x'7b7d', 'now', 'now')",
            [],
        )
        .unwrap();
    f.sized();
    let evidence = Database::open_read_only(&f.db)
        .unwrap()
        .current_library_dat_evidence(&f.configured());
    let outcome = evidence
        .as_ref()
        .map(|e| e.exact.len())
        .map_err(|e| e.to_string());
    assert_eq!(
        outcome,
        Ok(2),
        "a row of a catalogue that is not configured used to be skipped unread"
    );
}

// ---- Independent review tests (Discovery gate review of 8abe9b90), unmodified ----

fn gate_touched(f: &Fixture) -> BTreeMap<i64, i64> {
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    let mut statement = conn
        .prepare("SELECT archive_id, touched FROM discovery_import_records")
        .unwrap();
    let rows = statement
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|row| row.unwrap())
        .collect::<BTreeMap<i64, i64>>();
    rows
}

/// An untouched import record for a real library row, bound to its real path
/// and source folder so the path-keyed triggers are exercised as well.
fn gate_import_record(f: &Fixture, archive_id: i64, name: &str) {
    let path = f.root.join(name);
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    conn.execute(
        "INSERT INTO discovery_import_operations SELECT 'gate','committed','then',NULL,x'7b7d' WHERE NOT EXISTS(SELECT 1 FROM discovery_import_operations WHERE operation_id='gate')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO discovery_import_records VALUES('gate',?1,1,?2,?3,x'7b7d',0)",
        rusqlite::params![
            archive_id,
            name.as_bytes(),
            std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str())
        ],
    )
    .unwrap();
}

fn gate_dependents(f: &Fixture, archive_id: i64) -> i64 {
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    [
        "archive_scan_observations",
        "library_dat_identities",
        "library_dat_identity_history",
        "dat_recheck_attempts",
        "verified_identity_facts",
        "screenscraper_enrichments",
        "dat_set_audit_results",
    ]
    .iter()
    .map(|table| {
        conn.query_row(
            &format!("SELECT count(*) FROM {table} WHERE archive_id=?1"),
            [archive_id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    })
    .sum()
}

#[test]
fn gate_a_bulk_recheck_and_its_disc_order_refresh_leave_an_unrelated_real_import_alone() {
    let f = Fixture::legacy_library(3);
    // A real library game on the same system and source folder that has
    // never been checked, so it is in no plan.
    f.add(
        50,
        "other.tap",
        Some(b"an unrelated game nobody checked"),
        Some("ZX Spectrum"),
    );
    f.sized();
    gate_import_record(&f, 50, "other.tap");
    let plan = f.plan();
    assert_eq!(plan.games(), 3);
    assert_eq!(gate_touched(&f)[&50], 0, "planning must be read-only");
    let report = f.reaudit(2);
    assert_eq!((report.verified, report.saved), (3, 3));
    assert!(
        matches!(report.disc_order, Some(Ok(_))),
        "{:?}",
        report.disc_order
    );
    assert_eq!(gate_touched(&f)[&50], 0, "an unrelated import was marked");
    assert_eq!(gate_dependents(&f, 50), 0);
    // A second run has nothing to do and still marks nothing.
    let again = f.reaudit(2);
    assert_eq!((again.saved, again.sets_saved), (0, 0));
    assert_eq!(gate_touched(&f)[&50], 0);
    assert_eq!(gate_dependents(&f, 50), 0);
}

/// The whole-platform path. An import is marked exactly when the check saved
/// a row for that game (existing design: a first DAT row is a protected
/// dependent). A game on another system is never read, written or marked.
#[test]
fn gate_a_whole_platform_check_marks_an_import_only_when_it_saves_a_row_for_that_game() {
    let f = Fixture::legacy_library(2);
    f.add(
        50,
        "other.tap",
        Some(b"an unrelated game nobody checked"),
        Some("ZX Spectrum"),
    );
    f.add(
        51,
        "elsewhere.gb",
        Some(b"another system"),
        Some("Game Boy"),
    );
    f.sized();
    gate_import_record(&f, 50, "other.tap");
    gate_import_record(&f, 51, "elsewhere.gb");
    let _totals = f.run();
    let touched = gate_touched(&f);
    eprintln!(
        "GATE-INFO whole-platform check: same-system import touched={} dependents={}",
        touched[&50],
        gate_dependents(&f, 50)
    );
    assert_eq!(
        touched[&50] == 1,
        gate_dependents(&f, 50) > 0,
        "marked without a saved row, or a saved row without the mark"
    );
    assert_eq!(touched[&51], 0, "a game on another system was marked");
    assert_eq!(gate_dependents(&f, 51), 0);
}

#[test]
fn gate_a_recheck_stopped_while_hashing_marks_no_import_at_all() {
    give_sets_up_at_once();
    let f = Fixture::legacy_library(3);
    f.add(
        50,
        "other.tap",
        Some(b"an unrelated game nobody checked"),
        Some("ZX Spectrum"),
    );
    f.sized();
    gate_import_record(&f, 50, "other.tap");
    let cancel = AtomicBool::new(false);
    let report = f
        .reaudit_with(&f.plan(), 10, &cancel, &|p| {
            if matches!(p, ReauditProgress::Audit(_)) {
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .unwrap();
    assert_eq!(report.saved, 0);
    assert_eq!(gate_touched(&f)[&50], 0);
    assert_eq!(gate_dependents(&f, 50), 0);
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    for table in ["library_dat_identity_history", "dat_recheck_attempts"] {
        let count: i64 = conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0, "{table}");
    }
}

/// EXPECTED TO FAIL on 8abe9b90 (finding F2 in REVIEW.md).
///
/// A plan names game 2. Before the run reaches it, game 2 is forgotten and a
/// different game is given the free id 2 (as a Discovery import would be).
/// The run then writes a "not checked" note under id 2, which marks the new
/// game's import as modified and leaves it a dependent row, although the run
/// never read or wrote anything about the new game.
#[test]
fn f2_a_stale_plan_never_marks_or_annotates_a_newer_game_that_was_given_the_same_id() {
    let f = Fixture::legacy_library(2);
    let plan = f.plan();
    assert_eq!(plan.games(), 2);
    // Forget game 2 the way forget_missing / missing_cleanup do.
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    conn.execute_batch(
        "DELETE FROM screenscraper_enrichments WHERE archive_id=2;
         DELETE FROM library_dat_identities WHERE archive_id=2;
         DELETE FROM verified_identity_facts WHERE archive_id=2;
         DELETE FROM platform_assignments WHERE archive_id=2;
         DELETE FROM archive_scan_observations WHERE archive_id=2;
         DELETE FROM archives WHERE id=2;",
    )
    .unwrap();
    drop(conn);
    std::fs::remove_file(f.root.join("g0001.tap")).unwrap();
    // A different game arrives and is given id 2.
    f.add(
        2,
        "fresh.tap",
        Some(b"a brand new game, never checked"),
        Some("ZX Spectrum"),
    );
    f.sized();
    gate_import_record(&f, 2, "fresh.tap");
    assert_eq!(gate_touched(&f)[&2], 0);
    let report = f
        .reaudit_with(&plan, 10, &AtomicBool::new(false), &|_| {})
        .unwrap();
    eprintln!(
        "GATE-INFO stale plan run: verified={} saved={} not_checked={:?} stopped={:?}",
        report.verified, report.saved, report.not_checked, report.stopped
    );
    assert_eq!(
        gate_dependents(&f, 2),
        0,
        "the run left a row under the new game's id"
    );
    assert_eq!(
        gate_touched(&f)[&2],
        0,
        "the run marked an import it never read or wrote"
    );
}

/// S3: first-time matching of games that have no saved DAT result, planned
/// per system with the Check Games catalogue rule and run by `run_reaudit`.
mod first_matching {
    use super::*;
    use crate::dat::reaudit::{FirstMatchPlan, FirstMatchWait, plan_first_matching};

    const GB_DAT: &str = "<datafile><header><name>Nintendo - Game Boy</name><description>Nintendo - Game Boy</description><version>1</version><author>No-Intro</author><homepage>No-Intro</homepage><url>https://www.no-intro.org</url></header><game name=\"X\"><rom name=\"x.gb\" size=\"1\" sha1=\"0000000000000000000000000000000000000001\"/></game></datafile>";

    /// Checked as the DAT page does: single-catalogue use needs it.
    pub(super) fn validated(entry: &mut DatSourceEntry) {
        let (report, _) =
            crate::dat::sources::validation::validate_dat_source(entry, DatLimits::default());
        entry.health = report.to_health(&entry.path, entry.kind);
    }

    impl Fixture {
        /// The person's catalogues: the Spectrum list (system chosen), two
        /// Game Boy lists, nothing for the NES.
        pub(super) fn registry(&self) -> DatSourceRegistry {
            let mut registry = DatSourceRegistry::default();
            let mut spectrum = DatSourceEntry::new(
                "synthetic".into(),
                "Synthetic TOSEC".into(),
                self.dat.clone(),
                DatSourceKind::File,
            );
            spectrum.set_platform_by_person(Some("ZX Spectrum".into()));
            validated(&mut spectrum);
            registry.add(spectrum).unwrap();
            for id in ["gb-one", "gb-two"] {
                let path = self.dir.path().join(format!("{id}.dat"));
                std::fs::write(
                    &path,
                    GB_DAT.replace("<version>1", &format!("<version>{id}")),
                )
                .unwrap();
                let mut entry =
                    DatSourceEntry::new(id.into(), id.into(), path, DatSourceKind::File);
                entry.set_platform_by_person(Some("Game Boy".into()));
                validated(&mut entry);
                registry.add(entry).unwrap();
            }
            registry
        }

        /// The configured digest of the Spectrum catalogue.
        pub(super) fn spectrum_sha(&self) -> String {
            let registry = self.registry();
            let inputs = CatalogueInventoryInputs {
                local_registry: &registry,
                managed_sources: &Default::default(),
                managed_root: self.dir.path(),
                limits: DatLimits::default(),
            };
            crate::dat::configured_catalogues::configured_catalogues(inputs)["synthetic"]
                .sha256
                .clone()
                .unwrap()
        }

        /// A note that an earlier run tried `archive_id` against the Spectrum
        /// catalogue with these bytes just now, after the file was written,
        /// and saved nothing.
        pub(super) fn tried_before(&self, archive_id: i64, sha: &str) {
            self.tried_before_because(archive_id, sha, "format not represented");
        }

        /// [`Self::tried_before`], with the reason the check gave.
        pub(super) fn tried_before_because(&self, archive_id: i64, sha: &str, reason: &str) {
            let conn = rusqlite::Connection::open(&self.db).unwrap();
            let written = conn
                .execute(
                    "INSERT INTO dat_recheck_attempts \
                     (archive_id, dat_source_id, archive_path, attempted_at, reason, catalogue_sha256) \
                     SELECT id, 'synthetic', absolute_path_cached, \
                            strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), ?3, ?2 \
                     FROM archives WHERE id = ?1",
                    rusqlite::params![archive_id, sha, reason],
                )
                .unwrap();
            assert_eq!(written, 1);
        }

        fn first_plan(&self) -> FirstMatchPlan {
            self.sized();
            let registry = self.registry();
            let inputs = CatalogueInventoryInputs {
                local_registry: &registry,
                managed_sources: &Default::default(),
                managed_root: self.dir.path(),
                limits: DatLimits::default(),
            };
            plan_with(&self.db, inputs)
        }

        /// A first-time run with the real resolver over this registry.
        fn first_run(
            &self,
            plan: &ReauditPlan,
            per_set: usize,
            cancel: &AtomicBool,
            progress: &dyn Fn(ReauditProgress),
        ) -> ReauditReport {
            let registry = self.registry();
            run_with(
                &self.db,
                inputs_for(&registry, self),
                plan,
                per_set,
                cancel,
                progress,
            )
        }

        fn saved_rows(&self) -> Vec<(i64, String, String)> {
            let conn = rusqlite::Connection::open(&self.db).unwrap();
            conn.prepare("SELECT archive_id, dat_source_id, verification_state FROM library_dat_identities ORDER BY archive_id, dat_source_id")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        }
    }

    pub(super) fn inputs_for<'a>(
        registry: &'a DatSourceRegistry,
        f: &'a Fixture,
    ) -> CatalogueInventoryInputs<'a> {
        CatalogueInventoryInputs {
            local_registry: registry,
            managed_sources: no_managed(),
            managed_root: f.dir.path(),
            limits: DatLimits::default(),
        }
    }

    pub(super) fn no_managed() -> &'static crate::dat::managed_sources::ManagedDatSources {
        static NONE: std::sync::OnceLock<crate::dat::managed_sources::ManagedDatSources> =
            std::sync::OnceLock::new();
        NONE.get_or_init(Default::default)
    }

    pub(super) fn plan_with(db: &Path, inputs: CatalogueInventoryInputs<'_>) -> FirstMatchPlan {
        let configured = crate::dat::configured_catalogues::configured_catalogues(inputs);
        plan_first_matching(
            db,
            &configured,
            &|platform| {
                crate::dat::catalogue_selection::resolve_catalogue_for_platform(platform, inputs)
            },
            &|id| crate::dat::configured_catalogues::resolve_configured_catalogue(id, inputs),
        )
        .unwrap()
    }

    pub(super) fn run_with(
        db: &Path,
        inputs: CatalogueInventoryInputs<'_>,
        plan: &ReauditPlan,
        per_set: usize,
        cancel: &AtomicBool,
        progress: &dyn Fn(ReauditProgress),
    ) -> ReauditReport {
        run_reaudit(
            db,
            plan,
            &|id| crate::dat::configured_catalogues::resolve_configured_catalogue(id, inputs),
            &TrustedRoots::none(),
            cancel,
            ReauditLimits {
                max_games_per_set: per_set,
                max_bytes_per_set: u64::MAX,
            },
            progress,
        )
        .unwrap()
    }

    fn group<'a>(
        plan: &'a FirstMatchPlan,
        source_id: &str,
    ) -> &'a crate::dat::reaudit::ReauditGroup {
        plan.plan
            .groups
            .iter()
            .find(|g| g.source_id == source_id)
            .unwrap_or_else(|| panic!("no group {source_id}: {:#?}", plan.plan.groups))
    }

    fn ids(group: &crate::dat::reaudit::ReauditGroup) -> Vec<i64> {
        group.items.iter().map(|item| item.archive_id).collect()
    }

    /// Spectrum games 1-3 (two match the catalogue), a Game Boy game, an NES
    /// game, a game with no system, a missing Spectrum file, and game 9,
    /// which already has a saved result.
    fn library() -> Fixture {
        let f = Fixture::new();
        f.write_games_dat(4, "v1");
        f.add(9, "g0003.tap", Some(&body(3)), Some("ZX Spectrum"));
        let t = f.run();
        assert_eq!(t.saved, 1);
        f.add(1, "g0000.tap", Some(&body(0)), Some("ZX Spectrum"));
        f.add(2, "g0001.tap", Some(&body(1)), Some("ZX Spectrum"));
        f.add(
            3,
            "other.tap",
            Some(b"not in the catalogue"),
            Some("ZX Spectrum"),
        );
        f.add(4, "game.gb", Some(b"gb"), Some("Game Boy"));
        f.add(5, "game.nes", Some(b"nes"), Some("NES"));
        f.add(6, "mystery.bin", Some(b"?"), None);
        f.add(7, "gone.tap", None, Some("ZX Spectrum"));
        f
    }

    /// Undo of a chosen system: the check with that list would be refused, so
    /// its games are not planned again and again. Another list takes them.
    #[test]
    fn games_of_a_list_that_lost_its_system_wait_unless_another_list_can_check_them() {
        let f = Fixture::new();
        f.write_games_dat(2, "v1");
        let ordinary = std::fs::read_to_string(&f.dat).unwrap();
        let name = "Sinclair ZX Spectrum - Games - [TAP]";
        std::fs::write(&f.dat, ordinary.replace(name, "Tapes of a friend")).unwrap();
        for n in 0..2 {
            let file = format!("g{n:04}.tap");
            f.add(n + 1, &file, Some(&body(n as usize)), Some("ZX Spectrum"));
        }
        f.sized();
        let list = |system: Option<&str>| {
            let mut entry = DatSourceEntry::new(
                "friend".into(),
                "Tapes of a friend".into(),
                f.dat.clone(),
                DatSourceKind::File,
            );
            entry.set_platform_by_person(system.map(str::to_string));
            validated(&mut entry);
            let mut registry = DatSourceRegistry::default();
            registry.add(entry).unwrap();
            registry
        };
        let chosen = list(Some("ZX Spectrum"));
        let report = read_all(&f, inputs_for(&chosen, &f));
        assert_eq!(report.verified, 2);
        let conn = rusqlite::Connection::open(&f.db).unwrap();
        conn.execute(
            "UPDATE library_dat_identities SET revision_marked_stale = 1",
            [],
        )
        .unwrap();

        let recheck = |registry: &DatSourceRegistry| {
            let inputs = inputs_for(registry, &f);
            let configured = crate::dat::configured_catalogues::configured_catalogues(inputs);
            plan_reaudit(&f.db, &configured).unwrap()
        };
        assert_eq!(recheck(&chosen).games(), 2, "with its system");
        let mut undone = list(None);
        let plan = recheck(&undone);
        assert_eq!(plan.games(), 0);
        assert_eq!(plan.blocked.len(), 2);
        let waits = ReauditBlock::CatalogueUnavailable;
        assert!(plan.blocked.iter().all(|blocked| blocked.block == waits));
        assert_eq!(plan_with(&f.db, inputs_for(&undone, &f)).plan.games(), 0);

        let path = f.dir.path().join("ordinary.dat");
        std::fs::write(&path, ordinary).unwrap();
        let mut other =
            DatSourceEntry::new("other".into(), "Other".into(), path, DatSourceKind::File);
        validated(&mut other);
        // Without a system it is no list for these games either.
        let mut without = undone.clone();
        without.add(other.clone()).unwrap();
        assert_eq!(recheck(&without).games(), 0);
        assert_eq!(plan_with(&f.db, inputs_for(&without, &f)).plan.games(), 0);

        // EmuWiz sets it by itself from the list's own header, once the list
        // is added and checked; the list nobody can tell stays without one.
        undone.add(other).unwrap();
        let config = f.dir.path().join("dat_sources.toml");
        crate::dat::sources::save_dat_sources_config_to(&config, &undone.to_config()).unwrap();
        let set =
            crate::dat::sources::recognition::apply_automatic_matches(&config, &|| true).unwrap();
        let undone = set.expect("the header names the system").registry;
        let system = |id: &str| undone.get(id).unwrap().platform.clone();
        assert_eq!(system("friend"), None);
        assert_eq!(system("other").as_deref(), Some("ZX Spectrum"));
        assert_eq!(recheck(&undone).games(), 0);
        let planned = plan_with(&f.db, inputs_for(&undone, &f));
        assert_eq!(planned.plan.games(), 2, "{planned:#?}");
        let report = read_all(&f, inputs_for(&undone, &f));
        assert_eq!(report.verified, 2, "{report:#?}");
    }

    // ---- X68000 answers from before raw disks were compared with DIM images.

    /// `lists` catalogues of X68000 games; none lists what [`old_library`] has.
    fn x68000_lists(f: &Fixture, lists: usize) -> DatSourceRegistry {
        let mut registry = DatSourceRegistry::default();
        for n in 0..lists {
            let id = format!("x68k-{n}");
            let path = f.dir.path().join(format!("{id}.dat"));
            let dat = std::fs::read_to_string(&f.dat).unwrap();
            std::fs::write(&path, dat.replace("synthetic-1", &format!("synthetic-{n}"))).unwrap();
            let mut entry = DatSourceEntry::new(id.clone(), id, path, DatSourceKind::File);
            entry.set_platform_by_person(Some("Sharp X68000".into()));
            validated(&mut entry);
            registry.add(entry).unwrap();
        }
        registry
    }

    /// What a start does by itself: the games it would read.
    fn automatic_games(f: &Fixture, inputs: CatalogueInventoryInputs<'_>) -> usize {
        let mut plan = plan_with(&f.db, inputs);
        plan.for_automatic_run();
        plan.plan.games()
    }

    fn read_all(f: &Fixture, inputs: CatalogueInventoryInputs<'_>) -> ReauditReport {
        let plan = plan_with(&f.db, inputs);
        run_with(
            &f.db,
            inputs,
            &plan.plan,
            10,
            &AtomicBool::new(false),
            &|_| {},
        )
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        use sha2::Digest;
        sha2::Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// Building the list opens every installed catalogue. Once per catalogue
    /// looked up made the first count of a large set take minutes.
    #[test]
    fn a_count_lists_the_catalogues_no_more_often_when_there_are_more() {
        use crate::dat::configured_catalogues::LISTS_BUILT;
        let f = Fixture::x68000(&[as_dim(ONE_DISK, &raw_disk(3))]);
        f.add(1, "game.hdm", Some(&raw_disk(9)), Some("Sharp X68000"));
        f.sized();
        let mut registry = x68000_lists(&f, 5);
        // An extras list and its main list are both looked up as well.
        let path = f.dir.path().join("extras.dat");
        std::fs::copy(f.dir.path().join("x68k-0.dat"), &path).unwrap();
        let mut extras = DatSourceEntry::new(
            "extras".into(),
            "x68k-0 (Video)".into(),
            path,
            DatSourceKind::File,
        );
        validated(&mut extras);
        registry.add(extras).unwrap();
        let before = LISTS_BUILT.with(|built| built.get());
        let counts =
            crate::dat::collection_counts::collection_counts(&f.db, inputs_for(&registry, &f))
                .unwrap();
        assert_eq!(counts.ready_to_check, 1, "{counts:?}");
        // One to count with, one to see that no update arrived meanwhile.
        assert_eq!(LISTS_BUILT.with(|built| built.get()) - before, 2);
    }

    /// Rewrites one catalogue as an update would.
    fn update_list(f: &Fixture, id: &str, version: usize) {
        let path = f.dir.path().join(format!("{id}.dat"));
        let text = std::fs::read_to_string(&path).unwrap();
        let end = format!("<!-- update {version} --></datafile>");
        std::fs::write(&path, text.replace("</datafile>", &end)).unwrap();
    }

    #[test]
    fn a_catalogue_updated_after_the_list_was_built_is_read_as_it_is_now() {
        use crate::dat::configured_catalogues::{
            configured_catalogues, resolve_configured_catalogue_in, same_catalogues,
        };
        let f = Fixture::x68000(&[as_dim(ONE_DISK, &raw_disk(3))]);
        let registry = x68000_lists(&f, 2);
        let inputs = inputs_for(&registry, &f);
        let configured = configured_catalogues(inputs);
        assert!(same_catalogues(&configured, &configured_catalogues(inputs)));
        update_list(&f, "x68k-0", 1);
        for id in ["x68k-0", "x68k-1"] {
            assert!(resolve_configured_catalogue_in(&configured, id, inputs).is_ok());
        }
        assert!(!same_catalogues(
            &configured,
            &configured_catalogues(inputs)
        ));
    }

    /// Nobody has to ask again: a list that arrives while the games are
    /// counted is used by the same count.
    #[test]
    fn a_catalogue_updated_during_a_count_is_used_by_the_same_count() {
        use crate::dat::collection_counts::{collection_counts, collection_counts_while};
        let f = Fixture::x68000(&[as_dim(ONE_DISK, &raw_disk(3))]);
        f.add(1, "game.hdm", Some(&raw_disk(9)), Some("Sharp X68000"));
        f.add(2, "x.nes", Some(b"nes game"), Some("NES"));
        f.sized();
        // A list is used only as it was when it was validated. Until the
        // validated one arrives, another content is in its place.
        let registry = x68000_lists(&f, 1);
        let inputs = inputs_for(&registry, &f);
        let path = f.dir.path().join("x68k-0.dat");
        let validated_at = std::fs::metadata(&path).unwrap().modified().unwrap();
        let validated = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, validated.replace(".dim\"", ".adf\"")).unwrap();
        let arrives = || {
            std::fs::write(&path, &validated).unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(validated_at).unwrap();
        };
        let before = collection_counts(&f.db, inputs).unwrap();
        assert_eq!((before.ready_to_check, before.waiting_total()), (0, 2));
        let mut listed = 0;
        let counted = collection_counts_while(&f.db, inputs, &mut || {
            listed += 1;
            if listed == 1 {
                arrives();
            }
        })
        .unwrap();
        assert_eq!(listed, 2, "looked again once, without being asked");
        assert!(!counted.catalogues_changed);
        assert_eq!(counted, collection_counts(&f.db, inputs).unwrap());
        assert_eq!((counted.ready_to_check, counted.waiting_total()), (1, 1));

        // Updates that keep coming neither hold the count up nor fail it. It
        // says so instead, and the application counts again.
        let mut version = 1;
        let counted = collection_counts_while(&f.db, inputs, &mut || {
            version += 1;
            update_list(&f, "x68k-0", version);
        })
        .unwrap();
        assert!(counted.catalogues_changed && counted.is_consistent());
    }

    #[test]
    fn an_older_undecided_x68000_answer_is_read_once_more() {
        let disk = raw_disk(3);
        for lists in [1, 2] {
            let f = Fixture::x68000(&[as_dim(ONE_DISK, &disk)]);
            f.add(1, "game.zip", Some(b"placeholder"), Some("Sharp X68000"));
            f.zip_members("game.zip", &[("Game.hdm", &raw_disk(9))]);
            f.sized();
            let registry = x68000_lists(&f, lists);
            let inputs = inputs_for(&registry, &f);
            assert_eq!(automatic_games(&f, inputs), 1);
            let report = read_all(&f, inputs);
            assert_eq!(report.not_checked.len(), 1, "{report:#?}");
            assert_eq!(automatic_games(&f, inputs), 0, "answered, {lists} list(s)");

            // The digests earlier versions kept with their answer: from
            // before the DIM comparison, and from its first version.
            let shas: Vec<(String, String)> = (0..lists)
                .map(|n| {
                    let id = format!("x68k-{n}");
                    let path = f.dir.path().join(format!("{id}.dat"));
                    (id, digest(&path).unwrap())
                })
                .collect();
            let first = &shas[0].1;
            let mut set = serde_json::json!({"platform": "Sharp X68000", "catalogues": shas});
            let olds = if lists == 1 {
                let dim = sha256_hex(format!("raw disks as DIM\n{first}").as_bytes());
                [first.clone(), dim]
            } else {
                let before = sha256_hex(&serde_json::to_vec(&set).unwrap());
                set["raw_disks_as_dim"] = true.into();
                [before, sha256_hex(&serde_json::to_vec(&set).unwrap())]
            };
            for old in olds {
                let conn = rusqlite::Connection::open(&f.db).unwrap();
                let changed = conn
                    .execute(
                        "UPDATE dat_recheck_attempts SET catalogue_sha256 = ?1",
                        [old],
                    )
                    .unwrap();
                assert_eq!(changed, 1);
                drop(conn);
                assert_eq!(automatic_games(&f, inputs), 1, "{lists} list(s)");
                read_all(&f, inputs);
                assert_eq!(
                    automatic_games(&f, inputs),
                    0,
                    "second start, {lists} list(s)"
                );
            }
        }
    }

    #[test]
    fn an_older_saved_x68000_no_match_is_read_once_more() {
        let disk = raw_disk(3);
        // The list also has raw images, so "not listed" was a saved result.
        let raw = ("Raw (1990)(Maker)", "hdm", 5, 1, sha1_hex(b"raw"));
        let f = Fixture::x68000(&[raw, as_dim(ONE_DISK, &disk)]);
        f.add(1, "Unknown.hdm", Some(&raw_disk(9)), Some("Sharp X68000"));
        f.sized();
        let registry = x68000_lists(&f, 1);
        let inputs = inputs_for(&registry, &f);
        assert_eq!(read_all(&f, inputs).no_match, 1);
        assert_eq!(automatic_games(&f, inputs), 0);

        let conn = rusqlite::Connection::open(&f.db).unwrap();
        let changed = conn
            .execute(
                "UPDATE library_dat_identities SET facts_json = \
                 CAST(json_remove(CAST(facts_json AS TEXT), '$.raw_disks_as_dim') AS BLOB)",
                [],
            )
            .unwrap();
        assert_eq!(changed, 1);
        drop(conn);
        assert_eq!(automatic_games(&f, inputs), 1);
        assert_eq!(read_all(&f, inputs).no_match, 1);
        assert_eq!(automatic_games(&f, inputs), 0, "second start");
    }

    #[test]
    fn an_x68000_disk_that_could_not_be_read_again_is_tried_later() {
        let disk = raw_disk(3);
        for lists in [1, 2] {
            let f = Fixture::x68000(&[as_dim(ONE_DISK, &disk)]);
            zip_with_a_disk_that_cannot_be_read_again(&f, &disk);
            f.sized();
            let registry = x68000_lists(&f, lists);
            let inputs = inputs_for(&registry, &f);
            let report = read_all(&f, inputs);
            assert_eq!(report.not_checked.len(), 1, "{report:#?}");
            let plan = plan_with(&f.db, inputs);
            assert!(plan.settled_before.is_empty(), "{lists} list(s)");
            assert!(plan.retry_later.contains(&1), "{lists} list(s)");
        }
    }

    /// Owner report 2026-11-26: one catalogue of a system's set that lists
    /// none of the library's formats (Amiga "Bitstream" lists only .raw)
    /// stopped the whole first-time run. It is now read as "not listed in
    /// this format" and the run goes on; nothing is saved from it.
    #[test]
    fn a_catalogue_listing_none_of_the_files_formats_never_stops_the_run() {
        let f = Fixture::new();
        f.add(4, "game.gb", Some(b"gb"), Some("Game Boy"));
        f.add(5, "tape.tap", Some(b"tape"), Some("ZX Spectrum"));
        f.sized();
        let sha = |content: &[u8]| -> String {
            Sha1::digest(content)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        };
        let header = |name: &str| {
            format!(
                "<header><name>{name}</name><description>{name}</description><version>1</version><author>No-Intro</author><homepage>No-Intro</homepage><url>https://www.no-intro.org</url></header>"
            )
        };
        let mut registry = DatSourceRegistry::default();
        for (id, name, rom) in [
            (
                "gb-other",
                "Nintendo - Game Boy",
                format!("<rom name=\"x.sgb\" size=\"3\" sha1=\"{}\"/>", sha(b"sgb")),
            ),
            (
                "gb-match",
                "Nintendo - Game Boy",
                format!("<rom name=\"Game.gb\" size=\"2\" sha1=\"{}\"/>", sha(b"gb")),
            ),
            (
                "spectrum-other",
                "Sinclair ZX Spectrum - Games - [TZX]",
                format!("<rom name=\"x.tzx\" size=\"3\" sha1=\"{}\"/>", sha(b"tzx")),
            ),
        ] {
            let path = f.dir.path().join(format!("{id}.dat"));
            std::fs::write(
                &path,
                format!(
                    "<datafile>{}<game name=\"G\">{rom}</game></datafile>",
                    header(name)
                ),
            )
            .unwrap();
            let mut entry = DatSourceEntry::new(id.into(), id.into(), path, DatSourceKind::File);
            let platform = if id.starts_with("gb") {
                "Game Boy"
            } else {
                "ZX Spectrum"
            };
            entry.set_platform_by_person(Some(platform.into()));
            validated(&mut entry);
            registry.add(entry).unwrap();
        }
        let inputs = inputs_for(&registry, &f);
        let plan = plan_with(&f.db, inputs);
        let set = group(&plan, "catalogue-set:Game Boy");
        assert_eq!(set.pool.len(), 2);
        let report = run_with(
            &f.db,
            inputs,
            &plan.plan,
            10,
            &AtomicBool::new(false),
            &|_| {},
        );
        assert!(report.stopped.is_none(), "{:?}", report.stopped);
        assert_eq!(report.not_reached, 0);
        assert_eq!(report.verified, 1, "{:#?}", report.not_checked);
        assert!(
            f.saved_rows()
                .contains(&(4, "gb-match".into(), "verified_single_match".into())),
            "{:?}",
            f.saved_rows()
        );
        // The Spectrum tape is in no installed catalogue's format: reported,
        // nothing saved, and the run still finished.
        assert!(f.saved_rows().iter().all(|(id, _, _)| *id != 5));
        assert!(
            report.not_checked.iter().any(|note| note.archive_id == 5),
            "{:#?}",
            report.not_checked
        );
    }

    #[test]
    fn plans_only_unchecked_games_on_a_system_with_exactly_one_catalogue() {
        let f = library();
        let before = f.saved_rows();
        let plan = f.first_plan();
        assert_eq!(plan.already_checked, 1);
        assert_eq!(plan.plan.groups.len(), 2, "{:#?}", plan.waiting);
        // Two Game Boy lists: the game is matched against both, never one
        // picked.
        let set = group(&plan, "catalogue-set:Game Boy");
        assert_eq!(ids(set), vec![4]);
        let pool: Vec<&str> = set.pool.iter().map(|c| c.source_id.as_str()).collect();
        assert_eq!(pool, vec!["gb-one", "gb-two"]);
        let group = group(&plan, "synthetic");
        assert_eq!(
            (group.source_id.as_str(), group.platform.as_str()),
            ("synthetic", "ZX Spectrum")
        );
        let ids: Vec<i64> = group.items.iter().map(|item| item.archive_id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
        assert!(
            group
                .items
                .iter()
                .all(|item| item.status.is_none() && item.saved_verdict.is_empty())
        );
        let waits: Vec<(Option<&str>, &FirstMatchWait, usize)> = plan
            .waiting
            .iter()
            .map(|w| (w.platform.as_deref(), &w.wait, w.games))
            .collect();
        assert_eq!(
            waits,
            vec![
                (None, &FirstMatchWait::SystemUnknown, 1),
                (Some("NES"), &FirstMatchWait::NoCatalogue, 1),
                (Some("ZX Spectrum"), &FirstMatchWait::FileUnavailable, 1),
            ]
        );
        assert_eq!(
            plan.plan.games() + plan.waiting_games() + plan.already_checked,
            8
        );
        // Planning reads nothing and writes nothing.
        assert_eq!(f.saved_rows(), before);
    }

    /// Field 2026-12-04: 30,957 games were "waiting: file unavailable", but
    /// most were rows the Library does not list at all (old copies a present
    /// game replaces, and the absent rows of a source removed in August).
    /// Those are counted apart, never planned and never waiting; a configured
    /// source's absent file still waits.
    #[test]
    fn rows_the_library_does_not_list_are_neither_planned_nor_waiting() {
        let f = library();
        f.sized();
        let conn = rusqlite::Connection::open(&f.db).unwrap();
        // An old location of game 1 that the last scan found gone.
        let old = f.root.join("old").join("g0000.tap");
        conn.execute("INSERT INTO archives(id,source_folder_id,relative_path,absolute_path_cached,file_name_cached,archive_kind,display_name,normalized_name,size_bytes,first_seen_at,last_seen_at,last_verified_missing_at,created_at,updated_at) VALUES(10,1,CAST('old/g0000.tap' AS BLOB),?1,CAST('g0000.tap' AS BLOB),'direct_game_image','g0000','g0000',(SELECT size_bytes FROM archives WHERE id=1),'then','then','now','then','now')", [old.as_os_str().as_bytes()]).unwrap();
        // A source removed from the configuration, its file gone.
        let removed = f.dir.path().join("old-source");
        conn.execute("INSERT INTO source_folders(id,path,first_seen_at,last_seen_in_config_at,removed_from_config_at) VALUES(2,?1,'then','then','now')", [removed.as_os_str().as_bytes()]).unwrap();
        let lost = removed.join("lost.tap");
        conn.execute("INSERT INTO archives(id,source_folder_id,relative_path,absolute_path_cached,file_name_cached,archive_kind,display_name,normalized_name,size_bytes,first_seen_at,last_seen_at,created_at,updated_at) VALUES(11,2,CAST('lost.tap' AS BLOB),?1,CAST('lost.tap' AS BLOB),'direct_game_image','lost','lost',5,'then','then','then','now')", [lost.as_os_str().as_bytes()]).unwrap();
        for id in [10, 11] {
            conn.execute("INSERT INTO platform_assignments(archive_id,platform,source,is_current,assigned_at) VALUES(?1,'ZX Spectrum','manual',1,'now')", [id]).unwrap();
        }

        let plan = f.first_plan();
        assert_eq!(plan.old_locations, 2);
        let planned: Vec<i64> = plan
            .plan
            .groups
            .iter()
            .flat_map(|g| g.items.iter().map(|i| i.archive_id))
            .collect();
        assert!(
            !planned.contains(&10) && !planned.contains(&11),
            "{planned:?}"
        );
        let waits: Vec<(Option<&str>, &FirstMatchWait, usize)> = plan
            .waiting
            .iter()
            .map(|w| (w.platform.as_deref(), &w.wait, w.games))
            .collect();
        assert_eq!(
            waits,
            vec![
                (None, &FirstMatchWait::SystemUnknown, 1),
                (Some("NES"), &FirstMatchWait::NoCatalogue, 1),
                // gone.tap: its source is configured, so a scan decides.
                (Some("ZX Spectrum"), &FirstMatchWait::FileUnavailable, 1),
            ]
        );
    }

    /// ORACLE I1: `--platform` plans one system alone. Every other system,
    /// and games with no known system, are neither planned nor counted, and
    /// no filter is exactly the unfiltered plan.
    #[test]
    fn a_platform_filter_plans_that_system_alone_and_none_changes_nothing() {
        let f = library();
        // Taken first: `registry()` rewrites the Game Boy catalogue files, so
        // a registry built before another `first_plan()` would read them as
        // changed since validation.
        let unfiltered = f.first_plan();
        let registry = f.registry();
        let inputs = inputs_for(&registry, &f);
        let configured = crate::dat::configured_catalogues::configured_catalogues(inputs);
        let plan_for = |only: Option<&str>| {
            crate::dat::reaudit::plan_first_matching_for(
                &f.db,
                &configured,
                &|platform| {
                    crate::dat::catalogue_selection::resolve_catalogue_for_platform(
                        platform, inputs,
                    )
                },
                &|id| crate::dat::configured_catalogues::resolve_configured_catalogue(id, inputs),
                only,
            )
            .unwrap()
        };
        let summary = |plan: &FirstMatchPlan| {
            let groups: Vec<(String, Vec<i64>)> = plan
                .plan
                .groups
                .iter()
                .map(|g| {
                    (
                        g.source_id.clone(),
                        g.items.iter().map(|i| i.archive_id).collect(),
                    )
                })
                .collect();
            let waits: Vec<(Option<String>, FirstMatchWait, usize)> = plan
                .waiting
                .iter()
                .map(|w| (w.platform.clone(), w.wait.clone(), w.games))
                .collect();
            (groups, waits, plan.already_checked)
        };

        assert_eq!(summary(&plan_for(None)), summary(&unfiltered));

        let spectrum = plan_for(Some("ZX Spectrum"));
        assert_eq!(
            summary(&spectrum),
            (
                vec![("synthetic".to_string(), vec![1, 2, 3])],
                vec![(
                    Some("ZX Spectrum".to_string()),
                    FirstMatchWait::FileUnavailable,
                    1
                )],
                // Game 9, the one game with a saved result, is a Spectrum game.
                1
            )
        );
        let game_boy = plan_for(Some("Game Boy"));
        assert_eq!(
            summary(&game_boy),
            (
                vec![("catalogue-set:Game Boy".to_string(), vec![4])],
                vec![],
                0
            )
        );
        // A system with no games planned leaves an empty plan, not a wider one.
        let nes = plan_for(Some("NES"));
        assert!(nes.plan.groups.is_empty());
        assert_eq!(nes.waiting_games(), 1);
    }

    #[test]
    fn a_run_saves_results_for_the_planned_games_only_and_then_has_nothing_left() {
        let f = library();
        let plan = f.first_plan();
        let report = f.first_run(&plan.plan, 2, &AtomicBool::new(false), &|_| {});
        // Spectrum: two verified, one not in the catalogue. Game Boy: listed in
        // neither list, saved once as such (not as a catalogue result).
        assert_eq!((report.verified, report.no_match, report.saved), (2, 2, 4));
        assert!(report.contradictions.is_empty());
        let rows = f.saved_rows();
        let ids: Vec<i64> = rows.iter().map(|row| row.0).collect();
        assert_eq!(ids, vec![1, 2, 3, 9], "nothing outside the plan is written");
        assert!(
            rows.iter().all(|row| row.1 == "synthetic"),
            "saved against the resolved catalogue: {rows:?}"
        );
        assert_eq!(rows[0].2, "verified_single_match");
        assert_eq!(rows[2].2, "no_match");
        // Saved results are current proof, so the re-check leaves them alone.
        assert!(f.statuses().values().all(|s| *s == Status::Current));
        let again = f.first_plan();
        assert_eq!(again.plan.games(), 0);
        assert_eq!(again.already_checked, 4);
        assert_eq!(again.not_listed, 1);
        assert_eq!(again.waiting_games(), 3);
    }

    #[test]
    fn a_stopped_run_keeps_finished_sets_and_the_next_plan_lists_the_rest() {
        let f = library();
        let plan = f.first_plan();
        let cancel = AtomicBool::new(false);
        let sets = Cell::new(0);
        // The Game Boy set goes first; stop after the first Spectrum set.
        let report = f.first_run(&plan.plan, 1, &cancel, &|progress| {
            if let ReauditProgress::SetSaved { .. } = progress {
                sets.set(sets.get() + 1);
                if sets.get() == 2 {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
        });
        assert_eq!(report.saved, 2);
        assert!(matches!(report.stopped, Some(ReauditStop::Cancelled)));
        let next = f.first_plan();
        assert_eq!(ids(group(&next, "synthetic")), vec![2, 3]);
        assert_eq!((next.already_checked, next.not_listed), (2, 1));
    }

    #[test]
    fn a_limit_leaves_the_rest_for_a_later_run() {
        let f = library();
        let plan = f.first_plan().truncated(3);
        assert_eq!(plan.plan.games(), 3);
        assert_eq!(plan.plan.blocked.len(), 1);
        assert_eq!(plan.plan.blocked[0].block, ReauditBlock::LeftOutOfThisRun);
        assert_eq!(plan.plan.blocked[0].status, None);
    }

    /// A game whose only saved result is from another catalogue (another
    /// system's, or one since removed) is neither re-checked (that result
    /// does not apply) nor left as "already checked": it is matched against
    /// its own system's catalogue, and the other result is kept as it is.
    #[test]
    fn a_result_from_another_catalogue_does_not_count_as_checked_and_is_kept() {
        let f = library();
        let conn = rusqlite::Connection::open(&f.db).unwrap();
        conn.execute_batch(
            "CREATE TEMP TABLE other AS SELECT * FROM library_dat_identities WHERE archive_id = 9;
             UPDATE other SET id = NULL, archive_id = 1, dat_source_id = 'removed-catalogue';
             INSERT INTO library_dat_identities SELECT * FROM other;",
        )
        .unwrap();
        drop(conn);
        let before: Vec<_> = f.saved_rows().into_iter().filter(|r| r.0 == 1).collect();
        assert_eq!(before.len(), 1);
        let plan = f.first_plan();
        assert_eq!((plan.already_checked, plan.checked_elsewhere), (1, 1));
        assert_eq!(ids(group(&plan, "synthetic")), vec![1, 2, 3]);
        f.first_run(&plan.plan, 10, &AtomicBool::new(false), &|_| {});
        let after: Vec<_> = f.saved_rows().into_iter().filter(|r| r.0 == 1).collect();
        assert_eq!(
            after,
            vec![
                before[0].clone(),
                (1, "synthetic".into(), "verified_single_match".into())
            ],
            "the other catalogue's result is kept; the new one is added beside it"
        );
        // A result from the catalogue that would be used is the re-check's job.
        assert_eq!(f.first_plan().plan.games(), 0);
    }

    /// Games an earlier run tried against the same catalogue bytes without
    /// saving anything go last under a limit, so repeating a limited run
    /// moves on; with new catalogue bytes they count as never tried.
    #[test]
    fn a_limited_run_reaches_games_never_tried_before_retrying() {
        let f = library();
        let sha = f.spectrum_sha();
        f.tried_before(1, &sha);
        let plan = f.first_plan();
        assert_eq!(plan.retry.iter().copied().collect::<Vec<_>>(), vec![1]);
        let limited = plan.clone().truncated(3);
        assert_eq!(
            ids(group(&limited, "synthetic")),
            vec![2, 3],
            "never-tried games first"
        );
        assert_eq!(limited.left_out(), 1);
        assert!(limited.retry.is_empty());
        // With room, the tried game is still checked, in plan order.
        let all = plan.truncated(4);
        assert_eq!(all.plan.games(), 4);
        assert_eq!(group(&all, "synthetic").items[0].archive_id, 1);
        // A note against other catalogue bytes is not a retry.
        let g = library();
        g.tried_before(1, "0".repeat(64).as_str());
        assert!(g.first_plan().retry.is_empty());
    }

    /// A game noted under a rule that holds no more did not fail: it takes its
    /// turn in the order of the games never tried, not behind all of them. One
    /// whose check failed still goes last, and once the earlier answer is
    /// asked again its new note settles it.
    #[test]
    fn a_game_answered_under_an_earlier_rule_is_not_put_behind_the_never_tried() {
        for wording in [
            "The catalogues disagree: A says x; B says y",
            "The catalogues name it differently: A says x; B says y",
            "Catalogues of the system name it differently: A says x; B says y",
        ] {
            let f = library();
            let sha = f.spectrum_sha();
            f.tried_before_because(1, &sha, wording);
            f.tried_before(2, &sha);
            // Two days later, when both are due again.
            crate::dat::reaudit::PLANNED_LATER_BY.set(2 * 24 * 3600);
            let mut plan = f.first_plan();
            assert_eq!(
                plan.retry.iter().copied().collect::<Vec<_>>(),
                vec![2],
                "{wording}: only the one that failed"
            );
            plan.for_automatic_run();
            assert_eq!(
                ids(group(&plan, "synthetic"))[0],
                1,
                "{wording}: its own turn, by the usual order"
            );
            assert_eq!(
                plan.plan.groups.last().unwrap().items[0].archive_id,
                2,
                "{wording}: the failed one last"
            );
            crate::dat::reaudit::PLANNED_LATER_BY.set(0);
        }
    }

    /// A change EmuWiz met for the first time after a game was checked brings
    /// that game up again at once, in the usual order; one it does not affect
    /// stays settled, and so does an answer given after the change.
    #[test]
    fn a_new_rule_brings_up_the_games_it_affects_once() {
        let doubt = "Synthetic (Aftermarket) lists it more than once, or only in part";
        let f = library();
        let sha = f.spectrum_sha();
        f.tried_before_because(1, &sha, doubt);
        f.tried_before_because(2, &sha, "Only a CRC match; not verified");
        let dates = f.db.with_extension("rule-dates.json");
        let first_run = |at: &str| {
            let known = format!(r#"{{"official-match-before-unofficial-doubts":"{at}"}}"#);
            std::fs::write(&dates, known).unwrap();
        };
        first_run("2999-01-01T00:00:00Z");
        let mut plan = f.first_plan();
        assert!(plan.checked_before_catalogues_changed.contains(&1));
        assert_eq!(
            plan.settled_before.iter().copied().collect::<Vec<_>>(),
            vec![2],
            "not affected"
        );
        plan.for_automatic_run();
        assert_eq!(ids(group(&plan, "synthetic"))[0], 1, "asked again");
        assert!(!ids(group(&plan, "synthetic")).contains(&2));
        // The change came before the check: its answer stands.
        first_run("2020-01-01T00:00:00Z");
        let plan = f.first_plan();
        assert_eq!(
            plan.settled_before.iter().copied().collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    /// A PlayStation package is matched with the lists of packages of every
    /// PlayStation: the list gives its title, its folder keeps the system.
    mod playstation_packages {
        use super::*;

        const PS3_LIST: &str = "Sony - PlayStation 3 (PSN) (Content)";
        const PSP_LIST: &str = "Sony - PlayStation Portable (PSN) (Encrypted)";

        /// A registered list: its name, its system and its (title, kind of
        /// file, content) entries.
        type List<'a> = (&'a str, Option<&'a str>, &'a [(&'a str, &'a str, &'a [u8])]);

        fn registry(f: &Fixture, lists: &[List<'_>]) -> DatSourceRegistry {
            let mut registry = DatSourceRegistry::default();
            for (index, (name, system, games)) in lists.iter().enumerate() {
                let mut xml = format!(
                    "<datafile><header><name>{name}</name><description>{name}</description><version>1</version><author>No-Intro</author><homepage>No-Intro</homepage><url>https://www.no-intro.org</url></header>"
                );
                for (title, kind, content) in *games {
                    let sha1: String = Sha1::digest(content)
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect();
                    xml.push_str(&format!(
                        "<game name=\"{title}\"><rom name=\"{title}.{kind}\" size=\"{}\" sha1=\"{sha1}\"/></game>",
                        content.len()
                    ));
                }
                xml.push_str("</datafile>");
                let path = f.dir.path().join(format!("list-{index}.dat"));
                std::fs::write(&path, xml).unwrap();
                let mut entry = DatSourceEntry::new(
                    format!("list-{index}"),
                    format!("No-Intro: {name}"),
                    path,
                    DatSourceKind::File,
                );
                if let Some(system) = system {
                    entry.set_platform_by_person(Some((*system).into()));
                }
                validated(&mut entry);
                registry.add(entry).unwrap();
            }
            registry
        }

        fn check(f: &Fixture, registry: &DatSourceRegistry) -> FirstMatchPlan {
            f.sized();
            let inputs = inputs_for(registry, f);
            let plan = plan_with(&f.db, inputs);
            run_with(
                &f.db,
                inputs,
                &plan.plan,
                10,
                &AtomicBool::new(false),
                &|_| {},
            );
            plan
        }

        /// (game, list, state, title) of every saved result.
        fn results(f: &Fixture) -> Vec<(i64, String, String, String)> {
            let conn = rusqlite::Connection::open(&f.db).unwrap();
            conn.prepare("SELECT archive_id, dat_source_id, verification_state, facts_json FROM library_dat_identities ORDER BY archive_id, dat_source_id")
                .unwrap()
                .query_map([], |r| {
                    let facts: serde_json::Value =
                        serde_json::from_slice(&r.get::<_, Vec<u8>>(3)?).unwrap();
                    let title = &facts["canonical"]["canonical_dat_name"];
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        title.as_str().unwrap_or_default().to_string(),
                    ))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect()
        }

        fn not_listed(f: &Fixture) -> Vec<(i64, i64)> {
            let conn = rusqlite::Connection::open(&f.db).unwrap();
            conn.prepare("SELECT archive_id, catalogue_count FROM dat_catalogue_set_no_matches ORDER BY archive_id")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        }

        /// A game listed in none of the lists there were, and one never read,
        /// after another list arrived: the first was checked before and says
        /// what was found, only the second awaits its first check. A match
        /// whose list is gone says which list verified it.
        #[test]
        fn a_game_in_no_list_before_a_new_list_is_checked_before_and_never_awaits_its_first() {
            use crate::dat::rom_organisation::name_sources::{self as names, NO_VERIFIED_NAME};
            let f = Fixture::new();
            let own: &[u8] = b"a PS3 package";
            let first: List<'_> = (PS3_LIST, Some("PS3"), &[("Own Title (Europe)", "pkg", own)]);
            let second: List<'_> = (
                PSP_LIST,
                Some("PSP"),
                &[("Fighter, The (Europe)", "pkg", b"a PSP package")],
            );
            let third: List<'_> = (
                "Sony - PlayStation Vita (PSN) (Content)",
                Some("PS Vita"),
                &[("Another (Europe)", "pkg", b"a Vita package")],
            );
            f.add(3, "unlisted.pkg", Some(b"in no list"), Some("PS3"));
            f.add(4, "own.pkg", Some(own), Some("PS3"));
            check(&f, &registry(&f, &[first, second]));
            assert_eq!(not_listed(&f), [(3, 2)]);

            f.add(5, "never.pkg", Some(b"never read"), Some("PS3"));
            f.sized();
            let lists = registry(&f, &[first, second, third]);
            let inputs = inputs_for(&lists, &f);
            let plan = plan_with(&f.db, inputs);
            assert!(plan.checked_before_catalogues_changed.contains(&3));
            assert!(!plan.checked_before_catalogues_changed.contains(&5));

            let db = Database::open_or_create(&f.db).unwrap();
            let rows = |configured: &HashMap<
                String,
                crate::dat::configured_catalogues::ConfiguredCatalogue,
            >| {
                let games: Vec<names::RuleGame> = ["unlisted.pkg", "own.pkg", "never.pkg"]
                    .iter()
                    .map(|name| names::RuleGame {
                        path: f.root.join(name),
                        title: "title".into(),
                        platform: "PS3".into(),
                    })
                    .collect();
                names::preview_by_rule(
                    &db,
                    &games,
                    &names::NameSource::Catalogue,
                    &Default::default(),
                    configured,
                    1,
                    &Default::default(),
                    false,
                )
                .into_iter()
                .map(|row| row.preview.err().unwrap_or_default())
                .collect::<Vec<_>>()
            };
            let mut configured = crate::dat::configured_catalogues::configured_catalogues(inputs);
            let now = rows(&configured);
            assert!(names::is_checked_before(&now[0]), "{now:?}");
            assert!(now[0].contains("none of the lists had it"), "{now:?}");
            assert_eq!(now[2], NO_VERIFIED_NAME);
            configured.remove("list-0");
            let gone = rows(&configured);
            assert!(names::is_checked_before_verified(&gone[1]), "{gone:?}");
            assert!(gone[1].contains(PS3_LIST), "{gone:?}");
            assert_eq!(gone[2], NO_VERIFIED_NAME);
        }

        /// Only one list was asked and did not have the game; then another one
        /// arrives, or the first goes: checked before, in the count and in
        /// the rename list alike. An answer from another system's list says
        /// nothing, so that game still awaits its first check.
        #[test]
        fn one_lists_no_before_another_list_arrives_is_checked_before_but_not_from_another_system()
        {
            use crate::dat::collection_counts::collection_counts_since_change;
            use crate::dat::rom_organisation::name_sources::{self as names, NO_VERIFIED_NAME};
            let f = Fixture::new();
            let first: List<'_> = (
                PS3_LIST,
                Some("PS3"),
                &[("Own Title (Europe)", "pkg", b"a PS3 package")],
            );
            let second: List<'_> = (
                PSP_LIST,
                Some("PSP"),
                &[("Fighter, The (Europe)", "pkg", b"a PSP package")],
            );
            f.add(3, "unlisted.pkg", Some(b"in no list"), Some("PS3"));
            f.add(6, "moved.pkg", Some(b"of another system"), Some("PS3"));
            check(&f, &registry(&f, &[first]));
            let states: Vec<_> = results(&f).into_iter().map(|row| (row.0, row.2)).collect();
            assert_eq!(
                states,
                [(3, "no_match".to_string()), (6, "no_match".to_string())]
            );
            let mut db = Database::open_or_create(&f.db).unwrap();
            db.set_manual_platform(6, "PSP").unwrap();

            let lists = registry(&f, &[first, second]);
            let inputs = inputs_for(&lists, &f);
            let (counts, _) = collection_counts_since_change(
                &f.db,
                inputs,
                &AtomicBool::new(false),
                &f.dir.path().join("note"),
                &f.dir.path().join("outdated"),
            )
            .unwrap();
            assert_eq!(
                (counts.all.needs_checking_again, counts.all.ready_to_check),
                (1, 1)
            );
            let mut configured = crate::dat::configured_catalogues::configured_catalogues(inputs);
            for with_the_first in [true, false] {
                if !with_the_first {
                    configured.remove("list-0");
                }
                let reason = |name: &str, platform: &str| {
                    let game = names::RuleGame {
                        path: f.root.join(name),
                        title: "title".into(),
                        platform: platform.into(),
                    };
                    names::preview_by_rule(
                        &db,
                        &[game],
                        &names::NameSource::Catalogue,
                        &Default::default(),
                        &configured,
                        1,
                        &Default::default(),
                        false,
                    )
                    .remove(0)
                    .preview
                    .unwrap_err()
                };
                let before = reason("unlisted.pkg", "PS3");
                // Which lists the system uses is the installation's, not the
                // fixture's: with the first list there, its own answer stands.
                if with_the_first {
                    assert!(before.contains("(checked "), "{before}");
                } else {
                    assert!(names::is_checked_before(&before), "{before}");
                }
                assert_eq!(reason("moved.pkg", "PSP"), NO_VERIFIED_NAME);
            }
        }

        #[test]
        fn a_package_takes_its_title_from_another_playstations_list_and_keeps_its_system() {
            let f = Fixture::new();
            let (classic, disc, own) = (b"a PSP package", b"a PSP disc", b"a PS3 package");
            let lists = registry(
                &f,
                &[
                    (
                        PS3_LIST,
                        Some("PS3"),
                        &[
                            ("Own Title (Europe)", "pkg", own),
                            ("Some Disc (Europe)", "iso", b"never here"),
                        ],
                    ),
                    (
                        PSP_LIST,
                        Some("PSP"),
                        &[
                            ("Fighter, The (Europe)", "pkg", classic),
                            ("Other Name (Europe)", "pkg", own),
                            ("Portable Disc (Europe)", "iso", disc),
                        ],
                    ),
                ],
            );
            f.add(1, "EP0000-NPEH00000.pkg", Some(classic), Some("PS3"));
            f.add(2, "Portable Disc.iso", Some(disc), Some("PS3"));
            f.add(3, "unlisted.pkg", Some(b"in no list"), Some("PS3"));
            f.add(4, "own.pkg", Some(own), Some("PS3"));
            check(&f, &lists);

            let named = |id, list: &str, title: &str| {
                (
                    id,
                    list.to_string(),
                    "verified_single_match".to_string(),
                    title.to_string(),
                )
            };
            assert_eq!(
                results(&f),
                [
                    named(1, "list-1", "Fighter, The (Europe)"),
                    // A disc is compared with its own system's list only.
                    (
                        2,
                        "list-0".to_string(),
                        "no_match".to_string(),
                        String::new()
                    ),
                    // The system's own list decides where it names the game.
                    named(4, "list-0", "Own Title (Europe)"),
                ]
            );
            // What no list names is settled for the whole set and not read
            // again.
            assert_eq!(not_listed(&f), [(3, 2)]);
            let again = plan_with(&f.db, inputs_for(&lists, &f));
            assert!(again.plan.groups.is_empty(), "{:?}", again.plan.groups);
            let conn = rusqlite::Connection::open(&f.db).unwrap();
            let moved: i64 = conn
                .query_row(
                    "SELECT count(*) FROM platform_assignments WHERE platform <> 'PS3'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(moved, 0, "the system stays the folder's");
            // The saved match counts as one, and says where the game is from
            // for its pictures; it is no evidence of the package's system.
            let evidence = Database::open_read_only(&f.db)
                .unwrap()
                .current_library_dat_evidence(
                    &crate::dat::configured_catalogues::configured_catalogues(inputs_for(
                        &lists, &f,
                    )),
                )
                .unwrap();
            assert!(evidence.exact.contains_key(&1));
            assert_eq!(evidence.made_for.get(&1), Some(&"PSP"));
            assert_eq!(evidence.made_for.get(&4), None);
            assert!(!evidence.verified_systems.contains_key(&1));
        }

        /// What [`titles_without_read`] gives, as (game, title, made for),
        /// with how many files were read for it.
        fn known(f: &Fixture, lists: &DatSourceRegistry) -> (Vec<(i64, String, String)>, usize) {
            use crate::dat::configured_catalogues as configured;
            let inputs = inputs_for(lists, f);
            let rows = configured::configured_catalogues(inputs);
            let resolve =
                |source: &str| configured::resolve_configured_catalogue_in(&rows, source, inputs);
            crate::identity_source::hashing::FILES_HASHED.with_borrow_mut(Vec::clear);
            let mut found: Vec<_> = crate::dat::title_without_read::titles_without_read(
                &Database::open_read_only(&f.db).unwrap(),
                &rows,
                &resolve,
                &Default::default(),
            )
            .unwrap()
            .into_iter()
            .map(|(id, known)| {
                let made_for = known.made_for.unwrap_or_default();
                (id, known.title, made_for.to_string())
            })
            .collect();
            found.sort();
            let read = crate::identity_source::hashing::FILES_HASHED.with_borrow(Vec::len);
            (found, read)
        }

        /// Owner: "Resolve the 53 proven package titles without rereading
        /// their files." The title is known at once, as no more than a title,
        /// until the one dated read.
        #[test]
        fn an_undated_checksum_gives_a_package_its_title_and_nothing_else() {
            use crate::dat::sources::archive_reads::let_files_settle;
            use crate::identity_source::hashing::FILESYSTEM_TYPE;
            FILESYSTEM_TYPE.set(Some(0xef53));
            let f = Fixture::new();
            let (classic, changed, dated) = (b"a PSP package", b"a second one", b"a third one");
            let two_names = b"two names for it";
            f.add(1, "EP0000-NPEH00000.pkg", Some(classic), Some("PS3"));
            f.add(2, "changed.pkg", Some(changed), Some("PS3"));
            f.add(3, "dated.pkg", Some(dated), Some("PS3"));
            f.add(4, "two.pkg", Some(two_names), Some("PS3"));
            f.add(5, "no package.iso", Some(b"a disc image"), Some("PS3"));
            f.add(6, "unlisted.pkg", Some(b"in no list"), Some("PS3"));
            let_files_settle();
            let own: List<'_> = (
                PS3_LIST,
                Some("PS3"),
                &[
                    ("Something Else (Europe)", "pkg", b"never here"),
                    // Discs are only looked at when a list holds any.
                    ("Another Disc (Europe)", "iso", b"no such disc"),
                ],
            );
            // Listed in none is saved as such when several lists were asked.
            let second: List<'_> = (
                PSP_LIST,
                Some("PSP"),
                &[("One More (Europe)", "pkg", b"nor here")],
            );
            check(&f, &registry(&f, &[own, second]));
            let conn = rusqlite::Connection::open(&f.db).unwrap();
            let undated = conn
                .execute(
                    "UPDATE dat_catalogue_set_no_matches SET facts_json = \
                     CAST(json_set(CAST(facts_json AS TEXT), '$.audited_at', 'preview') AS BLOB) \
                     WHERE archive_id <> 3",
                    [],
                )
                .unwrap();
            assert_eq!(undated, 4, "all five packages were listed in none");
            let lists = registry(
                &f,
                &[
                    own,
                    (
                        PSP_LIST,
                        Some("PSP"),
                        &[
                            ("Fighter, The (Europe)", "pkg", classic),
                            ("Changed (Europe)", "pkg", changed),
                            ("Dated (Europe)", "pkg", dated),
                            ("One Game (Europe)", "pkg", two_names),
                            ("Another Game (Europe)", "pkg", two_names),
                            ("A Disc (Europe)", "iso", b"a disc image"),
                        ],
                    ),
                ],
            );
            // The same size, another content.
            std::fs::write(f.root.join("changed.pkg"), b"A SECOND ONE").unwrap();
            let saved = results(&f);
            let (titles, read) = known(&f, &lists);
            assert_eq!(
                titles,
                [(1, "Fighter, The (Europe)".to_string(), "PSP".to_string())],
                "not a changed file, a dated record, a doubtful name or a disc"
            );
            assert_eq!(read, 0, "no file is read for a title");
            assert_eq!(results(&f), saved, "nothing is saved");
            let evidence = Database::open_read_only(&f.db)
                .unwrap()
                .current_library_dat_evidence(
                    &crate::dat::configured_catalogues::configured_catalogues(inputs_for(
                        &lists, &f,
                    )),
                )
                .unwrap();
            assert!(!evidence.exact.contains_key(&1), "never verified by it");
            // The normal check reads it once; then it has a result of its own.
            check(&f, &lists);
            assert!(results(&f).contains(&(
                1,
                "list-1".to_string(),
                "verified_single_match".to_string(),
                "Fighter, The (Europe)".to_string(),
            )));
            assert!(known(&f, &lists).0.iter().all(|(id, ..)| *id != 1));
            FILESYSTEM_TYPE.set(None);
        }

        /// Owner: "recheck only on relevant catalogue change".
        #[test]
        fn a_new_package_list_has_packages_checked_again_and_no_disc() {
            let f = Fixture::new();
            let classic: &[u8] = b"a PS3 package";
            let first = [("Classic, The (Europe)", "pkg", classic)];
            let renewed = [("Classic, The (World)", "pkg", classic)];
            // A package is only looked at when a list holds any.
            const GAMES: &[(&str, &str, &[u8])] = &[
                ("Other (Europe)", "iso", b"other"),
                ("Package (Europe)", "pkg", b"another package"),
            ];
            let of = |name, system| -> List<'_> { (name, Some(system), GAMES) };
            // One system with a single list, others with a set.
            let mut lists = vec![
                of("Sony - PlayStation", "PSX"),
                of("Sony - PlayStation 2", "PS2"),
                of("Sony - PlayStation 2 (Second List)", "PS2"),
                of("Sony - PlayStation Portable", "PSP"),
                of("Sony - PlayStation Portable (Second List)", "PSP"),
            ];
            f.add(1, "one.iso", Some(b"disc one"), Some("PSX"));
            f.add(2, "two.iso", Some(b"disc two"), Some("PS2"));
            f.add(3, "three.iso", Some(b"disc three"), Some("PSP"));
            f.add(4, "four.pkg", Some(classic), Some("PS2"));
            f.add(5, "five.pkg", Some(classic), Some("PS3"));
            let planned = |lists: &[List<'_>]| {
                let plan = plan_with(&f.db, inputs_for(&registry(&f, lists), &f));
                let items = plan.plan.groups.iter().flat_map(|group| &group.items);
                let mut ids: Vec<i64> = items.map(|item| item.archive_id).collect();
                ids.sort();
                ids
            };
            check(&f, &registry(&f, &lists));
            assert_eq!(not_listed(&f), [(2, 2), (3, 2), (4, 2)]);
            assert!(planned(&lists).is_empty(), "every answer stands");

            lists.push((PS3_LIST, Some("PS3"), &first));
            assert_eq!(planned(&lists), [4, 5], "the packages, and no disc");
            check(&f, &registry(&f, &lists));
            let named: Vec<i64> = results(&f)
                .into_iter()
                .filter(|(.., title)| title == "Classic, The (Europe)")
                .map(|(id, ..)| id)
                .collect();
            assert_eq!(named, [4, 5]);
            assert!(planned(&lists).is_empty());

            // A renewed package list: still no disc.
            lists.pop();
            lists.push((PS3_LIST, Some("PS3"), &renewed));
            assert!(planned(&lists).iter().all(|id| *id > 3));
        }

        #[test]
        fn a_playstation_with_no_list_of_its_own_still_has_its_packages_named() {
            let f = Fixture::new();
            let classic = b"a PSP package";
            let lists = registry(
                &f,
                &[(
                    PSP_LIST,
                    Some("PSP"),
                    &[("Fighter, The (Europe)", "pkg", classic)],
                )],
            );
            f.add(1, "one.pkg", Some(classic), Some("PlayStation Vita"));
            f.add(2, "two.vpk", Some(b"no package"), Some("PlayStation Vita"));
            f.add(3, "three.pkg", Some(classic), Some("SNES"));
            let plan = check(&f, &lists);
            let checked: Vec<i64> = results(&f).into_iter().map(|row| row.0).collect();
            assert_eq!(checked, [1]);
            let (system, why) = &plan.waiting_games[&2];
            assert_eq!(system.as_deref(), Some("PlayStation Vita"));
            assert_eq!(*why, FirstMatchWait::NoCatalogue);
            assert!(plan.waiting_games.contains_key(&3), "not a PlayStation");
        }
    }

    /// Several trusted TOSEC lists for one system (synthetic Commodore 64
    /// genre lists): every game is read against all of them, and only one
    /// identity they agree on is saved.
    mod catalogue_sets {
        use super::*;

        const C64: &str = "Commodore 64";

        fn sha1(bytes: &[u8]) -> String {
            Sha1::digest(bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        }

        /// The synthetic C64 library and its catalogues.
        struct C64Library {
            f: Fixture,
            /// (source id, header, [(game name, content)]), as registered.
            dats: Vec<SyntheticDat>,
        }

        type SyntheticDat = (String, String, Vec<(String, Vec<u8>)>);

        fn tape(name: &str) -> Vec<u8> {
            format!("synthetic C64 tape: {name}").into_bytes()
        }

        impl C64Library {
            fn write(&self) {
                for (id, header, games) in &self.dats {
                    let mut xml = format!(
                        "<datafile><header><name>{header}</name><description>{header}</description><version>2025-03-13</version><author>TOSEC</author></header>"
                    );
                    for (game, content) in games {
                        // A packed one is listed as it is.
                        let packed = [".rar", ".7z", ".zip"].iter().any(|k| game.ends_with(k));
                        let kind = if packed { "" } else { ".tap" };
                        xml.push_str(&format!(
                            "<game name=\"{game}\"><rom name=\"{game}{kind}\" size=\"{}\" sha1=\"{}\"/></game>",
                            content.len(),
                            sha1(content)
                        ));
                    }
                    xml.push_str("</datafile>");
                    std::fs::write(self.f.dir.path().join(format!("{id}.dat")), xml).unwrap();
                }
            }

            fn registry(&self) -> DatSourceRegistry {
                let mut registry = DatSourceRegistry::default();
                for (id, _, _) in &self.dats {
                    let mut entry = DatSourceEntry::new(
                        id.clone(),
                        id.clone(),
                        self.f.dir.path().join(format!("{id}.dat")),
                        DatSourceKind::File,
                    );
                    entry.set_platform_by_person(Some(C64.into()));
                    validated(&mut entry);
                    registry.add(entry).unwrap();
                }
                registry
            }

            fn plan(&self) -> FirstMatchPlan {
                self.f.sized();
                let registry = self.registry();
                plan_with(&self.f.db, inputs_for(&registry, &self.f))
            }

            fn run(
                &self,
                plan: &ReauditPlan,
                cancel: &AtomicBool,
                progress: &dyn Fn(ReauditProgress),
            ) -> ReauditReport {
                let registry = self.registry();
                run_with(
                    &self.f.db,
                    inputs_for(&registry, &self.f),
                    plan,
                    10,
                    cancel,
                    progress,
                )
            }

            fn not_listed_rows(&self) -> Vec<(i64, String, i64)> {
                let conn = rusqlite::Connection::open(&self.f.db).unwrap();
                conn.prepare("SELECT archive_id, platform, catalogue_count FROM dat_catalogue_set_no_matches ORDER BY archive_id")
                    .unwrap()
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .unwrap()
                    .map(Result::unwrap)
                    .collect()
            }

            fn sets(&self) -> usize {
                let conn = rusqlite::Connection::open(&self.f.db).unwrap();
                conn.query_row("SELECT count(*) FROM dat_catalogue_sets", [], |r| {
                    r.get::<_, i64>(0)
                })
                .map(|n| n as usize)
                .unwrap()
            }

            /// (archive, source, state, catalogue digest saved in the row).
            fn identity_rows(&self) -> Vec<(i64, String, String, String)> {
                let conn = rusqlite::Connection::open(&self.f.db).unwrap();
                conn.prepare("SELECT archive_id, dat_source_id, verification_state, facts_json FROM library_dat_identities ORDER BY archive_id, dat_source_id")
                    .unwrap()
                    .query_map([], |r| {
                        let facts: serde_json::Value =
                            serde_json::from_slice(&r.get::<_, Vec<u8>>(3)?).unwrap();
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            facts["source"]["catalogue_sha256"].as_str().unwrap_or("").to_string(),
                        ))
                    })
                    .unwrap()
                    .map(Result::unwrap)
                    .collect()
            }

            fn digest(&self, id: &str) -> String {
                hex(&Sha256::digest(
                    std::fs::read(self.f.dir.path().join(format!("{id}.dat"))).unwrap(),
                ))
            }
        }

        /// Four C64 genre lists plus one mislabelled list (a Spectrum list
        /// the person assigned to the C64), and these games:
        /// 1 only in Adventure; 2 in Adventure and Arcade under the same
        /// name; 3 in Sports and Misc under different names; 4 listed twice
        /// in Misc; 5 in none; 6 a disk image no list covers.
        fn c64() -> C64Library {
            let f = Fixture::new();
            let entries = |games: &[&str]| -> Vec<(String, Vec<u8>)> {
                games.iter().map(|g| (g.to_string(), tape(g))).collect()
            };
            let mut misc = entries(&["Clash (Misc name)"]);
            misc[0].1 = tape("Clash");
            misc.push(("Twice A".into(), tape("Twice")));
            misc.push(("Twice B".into(), tape("Twice")));
            let mut sports = entries(&["Clash"]);
            sports.push(("Sports Only".into(), tape("Sports Only")));
            let library = C64Library {
                f,
                dats: vec![
                    (
                        "c64-adventure".into(),
                        "Commodore C64 - Games - Adventure - [TAP]".into(),
                        entries(&["Only Here", "Shared"]),
                    ),
                    (
                        "c64-arcade".into(),
                        "Commodore C64 - Games - Arcade - [TAP]".into(),
                        entries(&["Shared", "Arcade Only"]),
                    ),
                    (
                        "c64-misc".into(),
                        "Commodore C64 - Games - Misc - [TAP]".into(),
                        misc,
                    ),
                    (
                        "c64-sports".into(),
                        "Commodore C64 - Games - Sports - [TAP]".into(),
                        sports,
                    ),
                    (
                        "mislabelled".into(),
                        "Sinclair ZX Spectrum - Games - [TAP]".into(),
                        entries(&["Spectrum Game"]),
                    ),
                ],
            };
            library.write();
            let f = &library.f;
            f.add(1, "only.tap", Some(&tape("Only Here")), Some(C64));
            f.add(2, "shared.tap", Some(&tape("Shared")), Some(C64));
            f.add(3, "clash.tap", Some(&tape("Clash")), Some(C64));
            f.add(4, "twice.tap", Some(&tape("Twice")), Some(C64));
            f.add(5, "unlisted.tap", Some(&tape("Nobody lists me")), Some(C64));
            f.add(6, "disk.d64", Some(b"a disk image"), Some(C64));
            library
        }

        #[test]
        fn a_system_with_several_catalogues_is_planned_against_all_eligible_ones() {
            let c = c64();
            let plan = c.plan();
            assert!(
                plan.waiting.is_empty(),
                "nothing waits for a choice: {:#?}",
                plan.waiting
            );
            let set = group(&plan, "catalogue-set:Commodore 64");
            assert_eq!(ids(set), vec![1, 2, 3, 4, 5, 6]);
            let pool: Vec<(&str, String)> = set
                .pool
                .iter()
                .map(|p| (p.source_id.as_str(), p.sha256.clone()))
                .collect();
            assert_eq!(
                pool,
                ["c64-adventure", "c64-arcade", "c64-misc", "c64-sports"]
                    .map(|id| (id, c.digest(id)))
                    .to_vec(),
                "every eligible list, with its exact bytes"
            );
            assert_eq!(plan.not_eligible.len(), 1);
            assert_eq!(plan.not_eligible[0].1, "mislabelled");
            // Planning writes nothing.
            assert!(c.identity_rows().is_empty() && c.not_listed_rows().is_empty());
        }

        #[test]
        fn only_a_single_agreed_identity_is_saved_with_each_catalogues_provenance() {
            let c = c64();
            let plan = c.plan();
            let report = c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            assert_eq!(
                (
                    report.verified,
                    report.ambiguous,
                    report.no_match,
                    report.not_checked.len()
                ),
                (2, 2, 1, 1),
                "{report:#?}"
            );
            assert!(report.stopped.is_none());
            // Game 1 from Adventure only; game 2 corroborated, saved for each
            // list that verified it, under its own id and bytes.
            assert_eq!(
                c.identity_rows(),
                vec![
                    (
                        1,
                        "c64-adventure".into(),
                        "verified_single_match".into(),
                        c.digest("c64-adventure")
                    ),
                    (
                        2,
                        "c64-adventure".into(),
                        "verified_single_match".into(),
                        c.digest("c64-adventure")
                    ),
                    (
                        2,
                        "c64-arcade".into(),
                        "verified_single_match".into(),
                        c.digest("c64-arcade")
                    ),
                ]
            );
            // Conflicting names (3) and a list with two entries (4): nothing
            // saved, the reason kept.
            let notes: BTreeMap<i64, String> =
                c.f.notes()
                    .into_iter()
                    .map(|n| (n.archive_id, n.reason))
                    .collect();
            assert!(
                notes[&3].contains("name it differently") && notes[&3].contains("Clash"),
                "{notes:?}"
            );
            assert!(notes[&4].contains("more than once"), "{notes:?}");
            // A disk image where every list names tapes only: said to be that.
            assert_eq!(
                notes[&6],
                crate::dat::reaudit::NO_LIST_NAMES_FORMAT,
                "{notes:?}"
            );
            // Nothing is migrated for this: the library is at the schema it
            // had, and the table exists only because a check saved names.
            assert_eq!(
                crate::database::Database::open_read_only(&c.f.db)
                    .unwrap()
                    .schema_version()
                    .unwrap(),
                *crate::database::migration_versions_for_tests()
                    .last()
                    .unwrap()
            );
            // The names the lists gave game 3 are saved with their list and
            // what was read, so a page can offer them without a read; no
            // other game has any.
            {
                use crate::dat::name_preference::{NameCandidate, OwnerChoice};
                let mut db = crate::database::Database::open_existing(&c.f.db).unwrap();
                let all = db.all_name_candidates().unwrap();
                assert_eq!(
                    all.iter().map(|one| one.archive_id).collect::<Vec<_>>(),
                    vec![3],
                    "{all:#?}"
                );
                let saved = db.name_candidates(3).unwrap().expect("names saved");
                let mut names: Vec<&str> = saved
                    .candidates
                    .iter()
                    .map(|one| one.entry_name.as_str())
                    .collect();
                names.sort_unstable();
                assert_eq!(names, ["Clash", "Clash (Misc name)"], "{saved:#?}");
                assert!(
                    saved
                        .candidates
                        .iter()
                        .all(|one| !one.catalogue.is_empty() && one.size.is_some()),
                    "{saved:#?}"
                );
                assert_eq!(
                    Some(saved.file.clone()),
                    crate::dat::name_candidates::file_key(&saved.path)
                );
                assert!(saved.standing_decision().is_none());
                // The person's decision is remembered for these names...
                assert!(db.set_name_decision(3, OwnerChoice::KeepCurrent).unwrap());
                assert!(!db.set_name_decision(99, OwnerChoice::Deferred).unwrap());
                let decided = db.name_candidates(3).unwrap().unwrap();
                assert_eq!(
                    decided.standing_decision().map(|d| &d.choice),
                    Some(&OwnerChoice::KeepCurrent)
                );
                assert!(decided.chosen().is_none(), "keeping the name proposes none");
                let first = saved.candidates[0].clone();
                assert!(
                    db.set_name_decision(3, OwnerChoice::Use(first.key()))
                        .unwrap()
                );
                let using = db.name_candidates(3).unwrap().unwrap();
                assert_eq!(using.chosen(), Some(&first));
                // The rename list proposes the chosen name, as the person's
                // word and not as a verified one; any other answer, or
                // another file in its place, proposes none.
                {
                    use crate::dat::rom_organisation::name_sources as names;
                    let proposed = |db: &Database| {
                        crate::dat::name_candidates::LOOKED_AT.take();
                        let game = names::RuleGame {
                            path: saved.path.clone(),
                            title: "Any".into(),
                            platform: C64.to_string(),
                        };
                        let row = names::preview_by_rule(
                            db,
                            &[game],
                            &names::NameSource::Catalogue,
                            &Default::default(),
                            &Default::default(),
                            1,
                            &Default::default(),
                            false,
                        )
                        .remove(0);
                        assert!(row.agreed.is_none(), "a choice is no proof: {row:#?}");
                        assert!(
                            crate::dat::name_candidates::LOOKED_AT
                                .take()
                                .iter()
                                .all(|looked| *looked == saved.path),
                            "only this game's file is looked at for its name"
                        );
                        row.proposed.map(|one| {
                            assert!(one.audited.is_none());
                            one.stem
                        })
                    };
                    let wanted = saved
                        .candidates
                        .iter()
                        .find(|one| {
                            Some(one.entry_name.as_str())
                                != saved.path.file_stem().and_then(|stem| stem.to_str())
                        })
                        .unwrap()
                        .clone();
                    db.set_name_decision(3, OwnerChoice::Use(wanted.key()))
                        .unwrap();
                    assert_eq!(proposed(&db), Some(wanted.entry_name.clone()));
                    for other in [OwnerChoice::KeepCurrent, OwnerChoice::Deferred] {
                        db.set_name_decision(3, other).unwrap();
                        assert_eq!(proposed(&db), None);
                    }
                }
                assert!(db.set_name_decision(3, OwnerChoice::KeepCurrent).unwrap());
                // ...also when the same names are found again...
                let again = (
                    3,
                    saved.path.clone(),
                    saved.file.clone(),
                    saved.candidates.clone(),
                );
                db.save_name_candidates(&[again]).unwrap();
                assert!(
                    db.name_candidates(3)
                        .unwrap()
                        .unwrap()
                        .standing_decision()
                        .is_some()
                );
                // ...and a name the person never saw asks once more.
                let mut more = saved.candidates.clone();
                more.push(NameCandidate {
                    entry_name: "Clash (Another)".into(),
                    ..more[0].clone()
                });
                db.save_name_candidates(&[(3, saved.path.clone(), saved.file.clone(), more)])
                    .unwrap();
                let reopened = db.name_candidates(3).unwrap().unwrap();
                assert!(reopened.decision.is_some() && reopened.standing_decision().is_none());
                assert!(db.clear_name_decision(3).unwrap());
            }
            // Listed in none: one record, not one per catalogue.
            assert_eq!(c.not_listed_rows(), vec![(5, C64.to_string(), 4)]);
            assert_eq!(c.sets(), 1);
            // Saved rows are current evidence; nothing replaced.
            assert!(c.f.history().is_empty());
            let registry = c.registry();
            let configured = crate::dat::configured_catalogues::configured_catalogues(inputs_for(
                &registry, &c.f,
            ));
            let statuses = Database::open_read_only(&c.f.db)
                .unwrap()
                .saved_dat_evidence_status(&configured)
                .unwrap();
            assert_eq!(statuses.len(), 3);
            assert!(
                statuses.iter().all(|row| row.status == Status::Current),
                "{statuses:#?}"
            );
            // The person's verified names: only the agreed ones.
            let names = Database::open_read_only(&c.f.db)
                .unwrap()
                .current_library_dat_evidence(&configured)
                .unwrap();
            assert!(names.exact.contains_key(&1) && names.exact.contains_key(&2));
            assert!(!names.exact.contains_key(&3) && !names.exact.contains_key(&4));

            // Next plan: matched games are done, 5 is not read again; the
            // unsettled ones are tried again, after never-tried games.
            let next = c.plan();
            assert_eq!((next.already_checked, next.not_listed), (2, 1));
            assert_eq!(
                ids(group(&next, "catalogue-set:Commodore 64")),
                vec![3, 4, 6]
            );
            assert_eq!(
                next.retry.iter().copied().collect::<Vec<_>>(),
                vec![3, 4, 6]
            );
        }

        /// A hard-disk image on a system whose lists name tapes only is not
        /// read: it waits as 'no catalogue available'. A tape and a disk image
        /// of the same system are still planned.
        #[test]
        fn a_kind_no_installed_list_covers_is_not_read() {
            let c = c64();
            c.f.add(51, "install.hdf", Some(b"hard disk image"), Some(C64));
            let plan = c.plan();
            let set = group(&plan, "catalogue-set:Commodore 64");
            assert_eq!(ids(set), vec![1, 2, 3, 4, 5, 6]);
            assert!(matches!(
                plan.waiting_games.get(&51),
                Some((_, FirstMatchWait::KindNotListed))
            ));
        }

        /// A zip is opened by one plan only while it stays the same; the plan
        /// says the same thing without opening it, and a file put in its place
        /// is planned at once.
        #[test]
        fn planning_again_opens_no_unchanged_zip_and_sees_a_replaced_one() {
            use std::sync::atomic::Ordering;
            let c = c64();
            let zip = |member: &str| crate::synthetic_media::stored_zip(&[(member, b"disk")]);
            c.f.add(51, "game.zip", Some(&zip("game.dim")), Some(C64));
            let notes = crate::dat::zip_kinds::ZipKinds::beside(&c.f.db);
            for _ in 0..2 {
                assert!(matches!(
                    c.plan().waiting_games.get(&51),
                    Some((_, FirstMatchWait::KindNotListed))
                ));
                assert_eq!(notes.opened.load(Ordering::Relaxed), 1);
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
            std::fs::write(c.f.root.join("game.zip"), zip("game.tap")).unwrap();
            assert!(!c.plan().waiting_games.contains_key(&51));
            assert_eq!(notes.opened.load(Ordering::Relaxed), 2);
        }

        /// Four lists of one system, one unpacking: a zip none of them lists is
        /// opened once, and one that a list names once more, for the save.
        #[test]
        fn an_archive_is_unpacked_once_for_all_catalogues_of_its_system() {
            use crate::dat::rename_apply::identity::full_reads;
            use crate::dat::sources::archive_reads::{UNPACKED, let_files_settle};
            let c = c64();
            let zip = |name: &str| {
                crate::synthetic_media::stored_zip(&[("game.tap", tape(name).as_slice())])
            };
            c.f.add(51, "unlisted.zip", Some(&zip("In no list")), Some(C64));
            c.f.add(52, "listed.zip", Some(&zip("Arcade Only")), Some(C64));
            c.f.add(53, "shared.zip", Some(&zip("Shared")), Some(C64));
            let_files_settle();
            let unpacked = |ids: &[i64]| {
                let mut plan = c.plan().plan;
                for group in &mut plan.groups {
                    group.items.retain(|item| ids.contains(&item.archive_id));
                }
                plan.groups.retain(|group| !group.items.is_empty());
                assert_eq!(plan.games(), ids.len());
                let before = UNPACKED.with(std::cell::Cell::get);
                let report = c.run(&plan, &AtomicBool::new(false), &|_| {});
                let count = UNPACKED.with(std::cell::Cell::get) - before;
                (count, report.verified, report.no_match)
            };
            let reads = full_reads();
            assert_eq!(unpacked(&[51]), (1, 0, 1));
            assert_eq!(full_reads() - reads, 1, "one proof for all four lists");
            // The save takes the checksum the screen just read from inside
            // the unchanged zip (its size, times and place are the same):
            // not unpacked a second time.
            assert_eq!(unpacked(&[52]), (1, 1, 0));
            // Every list judged the kept hashes for itself.
            let verified = |list: &str| (list.to_string(), "verified_single_match".to_string());
            assert_eq!(rows_of(&c, 52), vec![verified("c64-arcade")]);
            assert_eq!(unpacked(&[53]), (1, 1, 0));
            let mut both = rows_of(&c, 53);
            both.sort();
            assert_eq!(
                both,
                vec![verified("c64-adventure"), verified("c64-arcade")]
            );
        }

        /// A check of one game against one list reads the file. When it holds
        /// something else than another list's saved match says, that match is
        /// no longer proof, though size and times show no change.
        #[test]
        fn a_read_that_finds_other_content_withdraws_what_other_lists_proved() {
            let c = c64();
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            let proven = |source: &str| -> bool {
                rusqlite::Connection::open(&c.f.db)
                    .unwrap()
                    .query_row(
                        "SELECT json_extract(CAST(facts_json AS TEXT), '$.audit_file') IS NOT NULL \
                         FROM library_dat_identities WHERE archive_id = 2 AND dat_source_id = ?1",
                        [source],
                        |r| r.get(0),
                    )
                    .unwrap()
            };
            let check_arcade = || {
                let registry = c.registry();
                let arcade = crate::dat::configured_catalogues::resolve_configured_catalogue(
                    "c64-arcade",
                    inputs_for(&registry, &c.f),
                )
                .unwrap();
                let path = c.f.root.join("shared.tap");
                preview_game_verification(arcade, c.f.db.clone(), C64.into(), 2, path)
                    .unwrap()
                    .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
                    .unwrap()
                    .verified
            };
            assert!(proven("c64-adventure"));
            assert_eq!(check_arcade(), 1);
            assert!(proven("c64-adventure"), "the same content");
            // As if the other list's result came from other content.
            let conn = rusqlite::Connection::open(&c.f.db).unwrap();
            let facts: Vec<u8> = conn
                .query_row(
                    "SELECT facts_json FROM library_dat_identities \
                     WHERE archive_id = 2 AND dat_source_id = 'c64-adventure'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let mut facts: serde_json::Value = serde_json::from_slice(&facts).unwrap();
            facts["audited_hashes"]["sha1"] = sha1(&tape("Something else")).into();
            conn.execute(
                "UPDATE library_dat_identities SET facts_json = ?1 \
                 WHERE archive_id = 2 AND dat_source_id = 'c64-adventure'",
                [serde_json::to_vec(&facts).unwrap()],
            )
            .unwrap();
            drop(conn);
            assert_eq!(check_arcade(), 1);
            assert!(!proven("c64-adventure"), "it says something else");
            assert!(proven("c64-arcade"));
        }

        /// Whether a drive or the zip is at fault is found out by reading the
        /// file once for all lists, and only for a zip that looks damaged:
        /// never for a locked one or one a list knows.
        #[test]
        fn only_a_damaged_archive_is_read_through_and_once_for_all_catalogues() {
            use crate::dat::sources::archive_reads::{READ_THROUGH, let_files_settle};
            let c = c64();
            let zip = |name: &str| {
                crate::synthetic_media::stored_zip(&[("game.tap", tape(name).as_slice())])
            };
            let mut damaged = zip("Damaged");
            let body = tape("Damaged");
            let at = damaged
                .windows(body.len())
                .position(|part| part == body)
                .unwrap();
            damaged[at] ^= 1;
            let mut locked = zip("Locked");
            for (header, flags) in [(b"PK\x03\x04", 6), (b"PK\x01\x02", 8)] {
                let at = locked.windows(4).position(|part| part == header).unwrap();
                locked[at + flags] |= 1;
            }
            c.f.add(51, "damaged.zip", Some(&damaged), Some(C64));
            c.f.add(52, "locked.zip", Some(&locked), Some(C64));
            c.f.add(53, "listed.zip", Some(&zip("Arcade Only")), Some(C64));
            let_files_settle();
            let read_through = |id: i64| {
                let mut plan = c.plan().plan;
                for group in &mut plan.groups {
                    group.items.retain(|item| item.archive_id == id);
                }
                plan.groups.retain(|group| !group.items.is_empty());
                assert_eq!(plan.games(), 1);
                let before = READ_THROUGH.with(std::cell::Cell::get);
                c.run(&plan, &AtomicBool::new(false), &|_| {});
                READ_THROUGH.with(std::cell::Cell::get) - before
            };
            assert_eq!(read_through(51), 1, "four lists, one read");
            assert_eq!(read_through(52), 0, "locked");
            assert_eq!(read_through(53), 0, "listed");
        }

        /// While alive, unpacking an archive whose name starts with "slow"
        /// takes too long.
        struct SlowArchives;

        impl SlowArchives {
            fn begin() -> Self {
                use crate::dat::archive::{ArchiveMemberSourceError, rar::RarError};
                crate::dat::sources::archive_reads::PRETEND.with_borrow_mut(|pretend| {
                    *pretend = Some(Box::new(|path| {
                        let name = path.file_name()?.to_str()?;
                        name.starts_with("slow").then(|| {
                            Err(ArchiveMemberSourceError::Open {
                                detail: RarError::Timeout.to_string(),
                            })
                        })
                    }));
                });
                Self
            }
        }

        impl Drop for SlowArchives {
            fn drop(&mut self) {
                crate::dat::sources::archive_reads::PRETEND
                    .with_borrow_mut(|pretend| *pretend = None);
            }
        }

        fn note_of(c: &C64Library, id: i64) -> Option<crate::database::DatRecheckAttempt> {
            c.f.notes().into_iter().find(|note| note.archive_id == id)
        }

        fn only(plan: &mut FirstMatchPlan, ids: &[i64]) {
            for group in &mut plan.plan.groups {
                group.items.retain(|item| ids.contains(&item.archive_id));
            }
            plan.plan.groups.retain(|group| !group.items.is_empty());
        }

        /// The same size and time, but other contents: the proof goes for every
        /// other list, together with the new answer. Where that save fails,
        /// nothing at all is changed, and the game can be asked again.
        #[test]
        fn other_contents_end_every_lists_proof_only_with_the_new_answer_saved() {
            use crate::dat::library_identity_summary::DiscFileState;
            let mut c = c64();
            c.dats[2].2.push(("Shared".into(), tape("Shared")));
            c.dats[1].2.push(("Sharex".into(), tape("Sharex")));
            c.write();
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            let lists = ["c64-adventure", "c64-arcade", "c64-misc"];
            let path = c.f.root.join("shared.tap");
            let saved = || {
                let database = Database::open_read_only(&c.f.db).unwrap();
                lists.map(|list| {
                    let row = database.library_dat_identity_for_item(2, list).unwrap();
                    row.unwrap_or_else(|| panic!("{list}"))
                })
            };
            let before = saved();
            assert!(before.iter().all(|row| row.audit_file.is_some()));
            let time = std::fs::metadata(&path).unwrap().modified().unwrap();
            std::fs::write(&path, tape("Sharex")).unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(time).unwrap();

            let check_arcade = || {
                let registry = c.registry();
                let arcade = crate::dat::configured_catalogues::resolve_configured_catalogue(
                    "c64-arcade",
                    inputs_for(&registry, &c.f),
                )
                .unwrap();
                preview_game_verification(arcade, c.f.db.clone(), C64.into(), 2, path.clone())
                    .unwrap()
                    .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
                    .is_ok_and(|done| done.verified == 1)
            };
            let sql = |text: &str| {
                let conn = rusqlite::Connection::open(&c.f.db).unwrap();
                conn.execute_batch(text).unwrap();
            };
            // Cut off at the last withdrawal, after the new answer was written.
            sql(
                "CREATE TRIGGER stop BEFORE UPDATE ON library_dat_identities \
                 WHEN NEW.dat_source_id = 'c64-misc' \
                 BEGIN SELECT RAISE(ABORT, 'cut off'); END;",
            );
            assert!(!check_arcade());
            assert_eq!(saved(), before, "neither saved nor withdrawn");
            for row in saved() {
                let state = row.file_state_for_path(&path);
                assert_ne!(state, DiscFileState::Unchanged, "asked again");
            }
            sql("DROP TRIGGER stop;");

            assert!(check_arcade());
            let [adventure, arcade, misc] = saved();
            assert!(arcade.audit_file.is_some() && arcade != before[1]);
            for (mut was, now) in [(before[0].clone(), adventure), (before[2].clone(), misc)] {
                was.audit_file = None;
                assert_eq!(now, was, "only the proof went");
            }
        }

        /// Storage that ends a file too early: nothing is saved for that game,
        /// the next one is checked, and it is tried again later. What lists
        /// had saved for it stays when a check of it ends the same way.
        #[test]
        fn a_file_ended_early_saves_and_withdraws_nothing_and_the_run_goes_on() {
            use crate::identity_source::hashing::{ENDS_AFTER, HASH_CHUNK_BYTES};
            let mut c = c64();
            let big = vec![7_u8; HASH_CHUNK_BYTES + 10];
            for list in [0, 1] {
                c.dats[list].2.push(("Big".into(), big.clone()));
            }
            c.write();
            c.f.add(56, "big.tap", Some(&big), Some(C64));
            c.f.add(57, "next.tap", Some(&tape("Arcade Only")), Some(C64));
            let pass = |c: &C64Library| {
                let mut plan = c.plan();
                only(&mut plan, &[56, 57]);
                plan.for_automatic_run();
                c.run(&plan.plan, &AtomicBool::new(false), &|_| {}).verified
            };
            ENDS_AFTER.set(HASH_CHUNK_BYTES as u64);
            let verified = pass(&c);
            ENDS_AFTER.set(u64::MAX);
            assert_eq!(verified, 1, "the next game has its result");
            assert!(rows_of(&c, 56).is_empty());
            if let Some(note) = note_of(&c, 56) {
                let final_answer = crate::dat::reaudit::reason_is_definitive(&note.reason);
                assert!(!final_answer, "{}", note.reason);
            }
            crate::dat::reaudit::PLANNED_LATER_BY.set(2 * 24 * 3600);
            assert_eq!(pass(&c), 1, "tried again later");
            crate::dat::reaudit::PLANNED_LATER_BY.set(0);
            assert_eq!(rows_of(&c, 56).len(), 2, "both lists have it");

            let saved = || -> Vec<(String, Vec<u8>)> {
                let conn = rusqlite::Connection::open(&c.f.db).unwrap();
                let mut rows = conn
                    .prepare(
                        "SELECT dat_source_id, facts_json FROM library_dat_identities \
                         WHERE archive_id = 56 AND revision_marked_stale = 0 ORDER BY 1",
                    )
                    .unwrap();
                let rows = rows.query_map([], |r| Ok((r.get(0)?, r.get(1)?)));
                rows.unwrap().map(Result::unwrap).collect()
            };
            let before = saved();
            let registry = c.registry();
            let arcade = crate::dat::configured_catalogues::resolve_configured_catalogue(
                "c64-arcade",
                inputs_for(&registry, &c.f),
            )
            .unwrap();
            let path = c.f.root.join("big.tap");
            let check =
                preview_game_verification(arcade, c.f.db.clone(), C64.into(), 56, path).unwrap();
            ENDS_AFTER.set(HASH_CHUNK_BYTES as u64);
            let asked = check.execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {});
            ENDS_AFTER.set(u64::MAX);
            assert!(asked.is_err() || asked.unwrap().verified == 0);
            assert_eq!(saved(), before, "nothing was withdrawn");
        }

        /// Four lists, and an archive whose own list of contents says that the
        /// game in it is above the limit: answered once for all of them with
        /// nothing read, and left alone until a version allows more.
        #[test]
        fn a_game_too_large_to_unpack_is_refused_unread_and_only_once() {
            use crate::dat::collection_counts::plain_unsettled_reason;
            use crate::dat::library_verification::tests::SIZES_INSIDE;
            use crate::dat::library_verification::tests::reaudit::linked_folders::sevenz;
            use crate::dat::rename_apply::identity::full_reads;
            use crate::identity_source::hashing::FILES_HASHED;
            let mut c = c64();
            let (large, small) = (tape("Arcade Only"), tape("Shared"));
            let (large, small) = (large.as_slice(), small.as_slice());
            let limit = large.len() as u64 - 1;
            let zip = crate::synthetic_media::stored_zip;
            let text: &[u8] = b"a note";
            let alone = zip(&[("game.tap", large), ("read me.txt", text)]);
            let with_a_small_one = zip(&[("game.tap", large), ("other.tap", b"x")]);
            c.f.add(51, "large.zip", Some(&alone), Some(C64));
            c.f.add(52, "both.zip", Some(&with_a_small_one), Some(C64));
            c.f.add(53, "small.zip", Some(&zip(&[("a.tap", small)])), Some(C64));
            sevenz(&c.f.root.join("large.7z"), "game.tap", large);
            c.f.add(54, "large.7z", None, Some(C64));
            fn run_of(c: &C64Library, id: i64) -> (usize, usize, usize) {
                let mut plan = c.plan();
                only(&mut plan, &[id]);
                plan.for_automatic_run();
                let games = plan.plan.games();
                FILES_HASHED.with_borrow_mut(Vec::clear);
                let before = full_reads();
                let report = c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
                let read = FILES_HASHED.with_borrow(Vec::len) + full_reads() - before;
                (games, report.verified, read)
            }

            SIZES_INSIDE.set(Some((0, limit)));
            assert_eq!(run_of(&c, 51), (1, 0, 0), "nothing of it is read");
            let note = note_of(&c, 51).unwrap().reason;
            assert!(
                note.starts_with("The game inside this archive is"),
                "{note}"
            );
            assert!(note.contains("the limit is"), "{note}");
            assert!(plain_unsettled_reason(&note).contains("larger than EmuWiz can check"));
            assert!(rows_of(&c, 51).is_empty());
            assert_eq!(run_of(&c, 51).0, 0, "the next pass leaves it alone");
            assert!(run_of(&c, 52).2 > 0, "one game in it can be read");
            assert_eq!(run_of(&c, 54), (1, 0, 0), "a 7z answers the same");
            assert!(note_of(&c, 54).unwrap().reason.contains("the limit is"));

            // A later version with a higher limit asks it again.
            SIZES_INSIDE.set(Some((0, 2_000_000_000)));
            let waits = c.plan();
            assert!(!waits.settled_before.contains(&51), "not for good");
            SIZES_INSIDE.set(None);
            crate::dat::reaudit::PLANNED_LATER_BY.set(2 * 24 * 3600);
            let again = run_of(&c, 51);
            crate::dat::reaudit::PLANNED_LATER_BY.set(0);
            assert_eq!((again.0, again.1), (1, 1));
            assert_eq!(run_of(&c, 53).1, 1);

            // One list names the archive itself: its match stands.
            c.f.add(55, "listed.zip", Some(&alone), Some(C64));
            c.dats[0].2.push(("Listed.zip".into(), alone.clone()));
            c.write();
            SIZES_INSIDE.set(Some((0, limit)));
            let mut plan = c.plan();
            only(&mut plan, &[55]);
            let report = c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            SIZES_INSIDE.set(None);
            assert_eq!(report.verified, 1, "{report:?}");
            let by: Vec<String> = rows_of(&c, 55).into_iter().map(|row| row.0).collect();
            assert_eq!(by, ["c64-adventure"]);
        }

        /// [`c64`], whose lists have an entry packed as .rar: only then is such a
        /// file unpacked for them.
        fn c64_with_rar() -> C64Library {
            let mut c = c64();
            for (_, _, games) in &mut c.dats[..4] {
                games.push(("Packed.rar".into(), b"a listed archive".to_vec()));
            }
            c.write();
            c
        }

        /// Four lists, one wait. The other game of its set gets its result.
        #[test]
        fn an_archive_that_takes_too_long_is_waited_for_once_for_all_lists() {
            use crate::dat::sources::archive_reads::{UNPACKED, let_files_settle};
            let c = c64_with_rar();
            let zip = |name: &str| {
                crate::synthetic_media::stored_zip(&[("game.tap", tape(name).as_slice())])
            };
            c.f.add(51, "slow.rar", Some(b"never read"), Some(C64));
            c.f.add(52, "listed.zip", Some(&zip("Arcade Only")), Some(C64));
            let_files_settle();
            let _slow = SlowArchives::begin();
            let mut plan = c.plan();
            only(&mut plan, &[51]);
            let before = UNPACKED.with(std::cell::Cell::get);
            c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            assert_eq!(UNPACKED.with(std::cell::Cell::get) - before, 1);
            assert!(note_of(&c, 51).unwrap().reason.ends_with("took too long"));

            // Held back for a day by an automatic run, and counted as that.
            let mut plan = c.plan();
            assert_eq!(plan.for_automatic_run().1, 1);
            only(&mut plan, &[51, 52]);
            assert_eq!(plan.plan.games(), 1);
            let report = c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            assert_eq!(report.verified, 1, "the others are not held back");
            // Together in one set, the other one is saved as well.
            let mut plan = c.plan();
            only(&mut plan, &[51, 2]);
            assert_eq!(plan.plan.games(), 2);
            let report = c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            assert_eq!((report.verified, report.not_checked.len()), (1, 1));
            assert!(rows_of(&c, 51).is_empty());
        }

        /// A .rar whose files were all read has its answer from them: the
        /// file itself is not read once more to find out what went wrong.
        #[test]
        fn a_rar_that_was_read_is_not_asked_why_it_was_not() {
            use crate::dat::archive::{
                ArchiveMemberEvidence, ArchiveMemberHashes, ArchiveMemberStatus,
                ArchivePassCompletion, ArchivePassOutcome,
            };
            use crate::dat::sources::archive_reads::{PRETEND, READ_THROUGH};
            let c = c64_with_rar();
            c.f.add(61, "read.rar", Some(b"a stand-in"), Some(C64));
            c.f.add(62, "damaged.rar", Some(b"a stand-in too"), Some(C64));
            PRETEND.with_borrow_mut(|pretend| {
                *pretend = Some(Box::new(|path| {
                    let whole = match path.file_name()?.to_str()? {
                        "read.rar" => true,
                        "damaged.rar" => false,
                        _ => return None,
                    };
                    let content = tape("Arcade Only");
                    let member = ArchiveMemberEvidence {
                        archive_path: path.to_path_buf(),
                        member_name_raw: b"game.tap".to_vec(),
                        member_name_display: "game.tap".into(),
                        index: 0,
                        logical_size: content.len() as u64,
                        is_nested_archive: false,
                        status: if whole {
                            ArchiveMemberStatus::HashComplete
                        } else {
                            ArchiveMemberStatus::Corrupt {
                                detail: "checksum".into(),
                            }
                        },
                        hashes: whole.then(|| ArchiveMemberHashes {
                            crc32: String::new(),
                            md5: String::new(),
                            sha1: sha1(&content),
                            sha256: String::new(),
                        }),
                    };
                    Some(Ok(ArchivePassOutcome {
                        members: vec![member],
                        total_members: 1,
                        completion: ArchivePassCompletion::Complete,
                    }))
                }));
            });
            let read_through = |id: i64| {
                let mut plan = c.plan();
                only(&mut plan, &[id]);
                assert_eq!(plan.plan.games(), 1);
                let before = READ_THROUGH.with(std::cell::Cell::get);
                let report = c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
                let asked = READ_THROUGH.with(std::cell::Cell::get) - before;
                (report.verified, asked)
            };
            let (read, damaged) = (read_through(61), read_through(62));
            PRETEND.with_borrow_mut(|pretend| *pretend = None);
            assert_eq!(read, (1, 0), "answered by what is in it");
            assert_eq!(damaged, (0, 1), "asked once for four lists");
        }

        #[test]
        fn the_third_timeout_of_the_same_file_waits_a_week() {
            use crate::dat::reaudit::{PriorAttempt, prior_attempt};
            let c = c64_with_rar();
            c.f.add(51, "slow.rar", Some(b"never read"), Some(C64));
            let _slow = SlowArchives::begin();
            let mut reasons = Vec::new();
            for _ in 0..4 {
                let mut plan = c.plan();
                only(&mut plan, &[51]);
                c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
                reasons.push(note_of(&c, 51).unwrap());
            }
            let said: Vec<bool> = [2, 3, 4]
                .iter()
                .zip(&reasons[1..])
                .map(|(n, note)| note.reason.ends_with(&format!("(tried {n} times)")))
                .collect();
            assert_eq!(said, [true; 3], "{reasons:?}");
            let now = crate::retroachievements::now_unix_seconds();
            let after = |note: &crate::database::DatRecheckAttempt, hours: i64| {
                let digest = note.catalogue_sha256.as_deref();
                prior_attempt(note, digest, &note.path, now + hours * 3600)
            };
            use PriorAttempt::{RetryDue, RetryLater};
            assert_eq!(after(&reasons[0], 23), Some(RetryLater));
            assert_eq!(after(&reasons[1], 25), Some(RetryDue));
            assert_eq!(after(&reasons[2], 25), Some(RetryLater));
            assert_eq!(after(&reasons[2], 6 * 24), Some(RetryLater));
            assert_eq!(after(&reasons[3], 7 * 24 + 1), Some(RetryDue));

            // Another file in its place starts over, and at once.
            std::thread::sleep(std::time::Duration::from_millis(1_100));
            std::fs::write(c.f.root.join("slow.rar"), b"another one").unwrap();
            assert_eq!(after(&reasons[3], 1), None);
            let mut plan = c.plan();
            assert!(!plan.retry.contains(&51));
            only(&mut plan, &[51]);
            c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            assert!(note_of(&c, 51).unwrap().reason.ends_with("took too long"));
        }

        /// Lists with packed entries compare a ZIP or 7z as it is too, and do
        /// not have it. That says nothing about what is in it: when that took
        /// too long, it is noted and waits like any other.
        #[test]
        fn a_zip_or_7z_compared_as_a_whole_is_still_one_that_took_too_long() {
            use crate::dat::reaudit::{PriorAttempt, prior_attempt};
            let mut c = c64();
            for (_, _, games) in &mut c.dats[..4] {
                for name in ["Packed.zip", "Packed.7z"] {
                    games.push((name.into(), b"a listed archive".to_vec()));
                }
            }
            c.write();
            let packed =
                |file: &str| crate::synthetic_media::stored_zip(&[(file, tape(file).as_slice())]);
            c.f.add(51, "slow.zip", Some(&packed("one.tap")), Some(C64));
            c.f.add(52, "slow.7z", Some(&packed("two.tap")), Some(C64));
            let _slow = SlowArchives::begin();
            for time in 1..=3 {
                let mut plan = c.plan();
                only(&mut plan, &[51, 52]);
                assert_eq!(plan.plan.games(), 2, "time {time}");
                let report = c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
                assert_eq!((report.verified, report.no_match), (0, 0), "time {time}");
            }
            let now = crate::retroachievements::now_unix_seconds();
            for id in [51, 52] {
                let note = note_of(&c, id).unwrap();
                assert!(note.reason.ends_with("(tried 3 times)"), "{note:?}");
                let digest = note.catalogue_sha256.as_deref();
                let after =
                    |hours: i64| prior_attempt(&note, digest, &note.path, now + hours * 3600);
                assert_eq!(after(6 * 24), Some(PriorAttempt::RetryLater));
                assert_eq!(after(7 * 24 + 1), Some(PriorAttempt::RetryDue));
                assert!(rows_of(&c, id).is_empty());
            }
            let not_listed = c.not_listed_rows();
            assert!(not_listed.iter().all(|row| ![51, 52].contains(&row.0)));
        }

        /// Reads slow.rar, which is noted while it is read; what is noted then
        /// is what stays when EmuWiz ends in the middle of it. The read itself
        /// is stopped in good order, as for a pause or a started game.
        fn stopped_in_the_middle(c: &C64Library) -> crate::database::DatRecheckAttempt {
            give_sets_up_at_once();
            use crate::dat::archive::ArchiveMemberSourceError;
            use crate::dat::sources::archive_reads::{LONG_IN_TESTS, PRETEND};
            let before = note_of(c, 51).map(|note| note.reason);
            let meanwhile = std::rc::Rc::new(std::cell::RefCell::new(None));
            let kept = meanwhile.clone();
            let database = c.f.db.clone();
            PRETEND.with_borrow_mut(|pretend| {
                *pretend = Some(Box::new(move |path| {
                    path.ends_with("slow.rar").then(|| {
                        let started = std::time::Instant::now();
                        while kept.borrow().is_none() && started.elapsed().as_secs() < 30 {
                            let db = Database::open_read_only(&database).unwrap();
                            let mut notes = db.dat_recheck_attempts().unwrap();
                            notes.retain(|note| {
                                note.archive_id == 51 && Some(&note.reason) != before.as_ref()
                            });
                            *kept.borrow_mut() = notes.pop();
                            std::thread::sleep(std::time::Duration::from_millis(20));
                        }
                        Err(ArchiveMemberSourceError::Cancelled)
                    })
                }));
            });
            LONG_IN_TESTS.with(|long| long.set(Some(std::time::Duration::ZERO)));
            let mut plan = c.plan();
            only(&mut plan, &[51]);
            let cancel = AtomicBool::new(false);
            let report = c.run(&plan.plan, &cancel, &|p| {
                // Every later list and every retry: EmuWiz is closing.
                if matches!(p, ReauditProgress::SetNotSaved { .. }) {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            });
            LONG_IN_TESTS.with(|long| long.set(None));
            PRETEND.with_borrow_mut(|pretend| *pretend = None);
            assert_eq!(report.verified + report.no_match, 0);
            let noted = meanwhile.borrow_mut().take();
            noted.expect("noted while it was read")
        }

        /// EmuWiz ended in the middle: the next session does not begin with
        /// the same archive again.
        #[test]
        fn a_long_read_in_which_emuwiz_ended_counts_as_a_try() {
            let c = c64_with_rar();
            c.f.add(51, "slow.rar", Some(b"never read"), Some(C64));
            let left = stopped_in_the_middle(&c);
            assert!(left.reason.ends_with("took too long"));
            let note = [(51, left.path.clone(), left.reason.clone())];
            let mut db = Database::open_existing(&c.f.db).unwrap();
            db.record_dat_recheck_attempts(
                &left.dat_source_id,
                left.catalogue_sha256.as_deref(),
                &note,
            )
            .unwrap();
            assert_eq!(c.plan().for_automatic_run().1, 1, "held back for a day");
        }

        /// A pause, a game or another check stopped it: that says nothing
        /// about the archive. What was noted before stays as it was.
        #[test]
        fn a_long_read_that_was_stopped_for_a_pause_is_no_try() {
            let c = c64_with_rar();
            c.f.add(51, "slow.rar", Some(b"never read"), Some(C64));
            stopped_in_the_middle(&c);
            assert!(note_of(&c, 51).is_none());
            assert_eq!(c.plan().for_automatic_run().1, 0, "read again at once");

            {
                let _slow = SlowArchives::begin();
                let mut plan = c.plan();
                only(&mut plan, &[51]);
                c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            }
            let once = note_of(&c, 51).unwrap();
            assert!(once.reason.ends_with("took too long"));
            let meanwhile = stopped_in_the_middle(&c);
            assert!(meanwhile.reason.ends_with("(tried 2 times)"));
            let still = note_of(&c, 51).unwrap();
            assert_eq!(
                (still.reason, still.attempted_at),
                (once.reason, once.attempted_at)
            );
        }

        /// What failed before may fail again, and slowly: everything else goes
        /// first, also the games of other lists.
        #[test]
        fn games_tried_before_come_last_in_a_run() {
            let c = c64();
            let mut plan = c.plan();
            let before = plan.plan.games();
            let tried = plan.plan.groups[0].items[0].archive_id;
            plan.retry.insert(tried);
            plan.for_automatic_run();
            assert_eq!(plan.plan.games(), before);
            let last = plan.plan.groups.last().unwrap();
            assert_eq!(ids(last), vec![tried]);
        }

        /// A file EmuWiz may not read waits; allowing it is a change of the
        /// file, so it is read at once.
        #[test]
        fn a_file_that_may_be_read_now_is_tried_at_once() {
            use std::os::unix::fs::PermissionsExt;
            let c = c64();
            let path = c.f.root.join("only.tap");
            let allow = |mode| {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap()
            };
            allow(0o000);
            if std::fs::File::open(&path).is_ok() {
                allow(0o644);
                return; // Run as root: nothing is forbidden.
            }
            let mut plan = c.plan();
            only(&mut plan, &[1]);
            c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            assert!(rows_of(&c, 1).is_empty());
            assert!(note_of(&c, 1).is_some());
            assert!(c.plan().retry_later.contains(&1));
            std::thread::sleep(std::time::Duration::from_millis(1_100));
            allow(0o644);
            let mut plan = c.plan();
            assert!(!plan.retry_later.contains(&1));
            only(&mut plan, &[1]);
            let report = c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            assert_eq!(report.verified, 1);
        }

        /// The damaged zip was read through for the first list; then a sound
        /// one takes its place. Nothing is settled from the old answer.
        #[test]
        fn a_damaged_archive_replaced_between_two_lists_is_not_settled_by_the_old_answer() {
            use crate::dat::sources::archive_reads::let_files_settle;
            let c = c64();
            let sound =
                crate::synthetic_media::stored_zip(&[("game.tap", tape("Arcade Only").as_slice())]);
            let mut damaged = sound.clone();
            let body = tape("Arcade Only");
            let at = damaged
                .windows(body.len())
                .position(|part| part == body)
                .unwrap();
            damaged[at] ^= 1;
            c.f.add(51, "swapped.zip", Some(&damaged), Some(C64));
            let_files_settle();
            let mut plan = c.plan();
            only(&mut plan, &[51]);
            let swapped = Cell::new(false);
            c.run(&plan.plan, &AtomicBool::new(false), &|p| {
                if let ReauditProgress::CatalogueOfSet { index: 2, .. } = p
                    && !swapped.replace(true)
                {
                    std::fs::write(c.f.root.join("swapped.zip"), &sound).unwrap();
                }
            });
            assert!(swapped.get(), "a second list was asked");
            let settled = note_of(&c, 51)
                .is_some_and(|note| crate::dat::reaudit::reason_is_definitive(&note.reason));
            assert!(!settled, "{:?}", note_of(&c, 51));
            assert!(c.not_listed_rows().iter().all(|row| row.0 != 51));
        }

        /// A zip replaced after the first list was asked, by another of the
        /// same size and with its modified time put back: nothing is saved for
        /// what it held before.
        #[test]
        fn an_archive_replaced_between_two_catalogues_saves_nothing_for_the_old_content() {
            use crate::dat::sources::archive_reads::let_files_settle;
            let mut c = c64();
            // As long as "Only Here", which only the first list has.
            c.dats[1].2.push(("Else Here".into(), tape("Else Here")));
            c.write();
            let zip = |name: &str| {
                crate::synthetic_media::stored_zip(&[("game.tap", tape(name).as_slice())])
            };
            c.f.add(51, "swapped.zip", Some(&zip("Only Here")), Some(C64));
            let path = c.f.root.join("swapped.zip");
            let_files_settle();
            let plan = c.plan();
            let swapped = Cell::new(false);
            c.run(&plan.plan, &AtomicBool::new(false), &|p| {
                if let ReauditProgress::CatalogueOfSet { index: 2, .. } = p
                    && !swapped.replace(true)
                {
                    let old = std::fs::metadata(&path).unwrap();
                    let new = zip("Else Here");
                    assert_eq!(old.len(), new.len() as u64);
                    std::fs::write(&path, new).unwrap();
                    std::fs::File::options()
                        .write(true)
                        .open(&path)
                        .unwrap()
                        .set_modified(old.modified().unwrap())
                        .unwrap();
                }
            });
            assert!(swapped.get(), "a second list was asked");
            // Checking the set again may save what it holds now, never more.
            let rows = rows_of(&c, 51);
            let now = vec![(
                "c64-arcade".to_string(),
                "verified_single_match".to_string(),
            )];
            assert!(rows.is_empty() || rows == now, "{rows:?}");
            assert!(c.not_listed_rows().iter().all(|row| row.0 != 51));
        }

        /// Lists that name a file by CRC only, by SHA-1 only or by both are
        /// answered from one unpacking exactly as from an unpacking each.
        #[test]
        fn every_kind_of_list_answers_the_same_from_kept_hashes() {
            use crate::dat::sources::archive_reads::{KEEP_NOTHING, UNPACKED, let_files_settle};
            let answers = |keep_nothing: bool| {
                let mut c = c64();
                c.dats[1].2.push(("By SHA1".into(), tape("By SHA1")));
                c.dats[1].2.push(("By Both".into(), tape("By Both")));
                c.write();
                for name in ["By CRC", "By Both"] {
                    let body = tape(name);
                    let mut crc = crate::identity_source::hashing::Crc32::new();
                    crc.update(&body);
                    append_game(
                        &c,
                        0,
                        &format!(
                            "<game name=\"{name}\"><rom name=\"{name}.tap\" size=\"{}\" crc=\"{:08x}\"/></game>",
                            body.len(),
                            crc.finish()
                        ),
                    );
                }
                for (id, name) in [
                    (51, "By CRC"),
                    (52, "By SHA1"),
                    (53, "By Both"),
                    (54, "In no list"),
                ] {
                    let file = format!("{id}.zip");
                    c.f.zip(&file, &format!("{name}.tap"), &tape(name));
                    c.f.add(id, &file, None, Some(C64));
                }
                let_files_settle();
                let plan = c.plan();
                let before = UNPACKED.with(std::cell::Cell::get);
                KEEP_NOTHING.with(|switch| switch.set(keep_nothing));
                let report = c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
                KEEP_NOTHING.with(|switch| switch.set(false));
                // Each library has a folder of its own.
                let folder = c.f.dir.path().display().to_string();
                let mut notes: Vec<(i64, String)> =
                    c.f.notes()
                        .into_iter()
                        .map(|note| (note.archive_id, note.reason.replace(&folder, "")))
                        .collect();
                notes.sort();
                (
                    UNPACKED.with(std::cell::Cell::get) - before,
                    (
                        (report.verified, report.no_match),
                        c.identity_rows(),
                        c.not_listed_rows(),
                        notes,
                    ),
                )
            };
            let (each, unpacked_for_each) = answers(true);
            let (once, kept) = answers(false);
            assert_eq!(kept, unpacked_for_each);
            assert!(once < each, "{once} unpackings instead of {each}");
            assert!(
                kept.1
                    .iter()
                    .any(|row| (row.0, row.1.as_str(), row.2.as_str())
                        == (52, "c64-arcade", "verified_single_match")),
                "{:#?}",
                kept.1
            );
            let in_none: Vec<i64> = kept.2.iter().map(|row| row.0).collect();
            assert!(in_none.contains(&54), "{in_none:?}");
            assert!(!in_none.contains(&51), "a list has its CRC: {in_none:?}");
        }

        /// A record whose file a scan found gone from its place waits as
        /// 'file not reachable', not as 'no catalogue available', even when its
        /// kind is one no installed list covers: it is an old location, not a
        /// game that needs a catalogue.
        #[test]
        fn a_moved_file_of_an_uncovered_kind_waits_as_unreachable_not_as_no_catalogue() {
            let c = c64();
            c.f.add(51, "install.hdf", Some(b"hard disk image"), Some(C64));
            c.f.add(52, "moved.hdf", Some(b"hard disk image"), Some(C64));
            c.f.mark_missing(52);
            let plan = c.plan();
            assert!(matches!(
                plan.waiting_games.get(&51),
                Some((_, FirstMatchWait::KindNotListed))
            ));
            assert!(
                matches!(
                    plan.waiting_games.get(&52),
                    Some((_, FirstMatchWait::FileUnavailable))
                ),
                "{:?}",
                plan.waiting_games.get(&52)
            );
        }

        /// An X68000-shaped zip of `.dim` disk images, where the installed
        /// lists name flux dumps only, is never read; a zip holding a kind a
        /// list does name still is.
        #[test]
        fn an_x68000_zip_of_dim_images_is_not_read_when_the_lists_name_flux_only() {
            use crate::dat::reaudit::no_catalogue_lists_kind;
            use std::io::Write;
            let c = c64();
            let make = |name: &str, member: &str| {
                let path = c.f.dir.path().join(name);
                let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
                zip.start_file(member, zip::write::SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(b"disk").unwrap();
                zip.finish().unwrap();
                path
            };
            let dim = make("game.zip", "game.dim");
            let tap = make("tape.zip", "only.tap");
            assert!(no_catalogue_lists_kind(
                &dim,
                &["tap".to_string()].into(),
                None
            ));
            assert!(!no_catalogue_lists_kind(
                &tap,
                &["tap".to_string()].into(),
                None
            ));
            assert!(!no_catalogue_lists_kind(
                &dim,
                &["dim".to_string()].into(),
                None
            ));
        }

        /// Judging a large zip reads its directory, not the disks in it.
        /// Counted in bytes read by this thread.
        #[test]
        fn judging_a_large_zip_reads_only_its_directory() {
            use crate::dat::reaudit::no_catalogue_lists_kind;
            fn read_so_far() -> u64 {
                let io = std::fs::read_to_string("/proc/thread-self/io").unwrap();
                io.lines()
                    .find_map(|line| line.strip_prefix("rchar: "))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap()
            }
            let c = c64();
            let path = c.f.dir.path().join("large.zip");
            let disk = vec![7_u8; 8 * 1024 * 1024];
            let zip = crate::synthetic_media::stored_zip(&[("a.dim", &disk), ("b.dim", b"b")]);
            std::fs::write(&path, zip).unwrap();
            let before = read_so_far();
            let refused = no_catalogue_lists_kind(&path, &["tap".to_string()].into(), None);
            let read = read_so_far() - before;
            assert!(refused);
            assert!(read < 300 * 1024, "{read} bytes");
        }

        /// A zip with something before or after it is still searched for its
        /// directory, so it is judged exactly as before.
        #[test]
        fn a_zip_with_a_prefix_or_trailing_bytes_is_judged_as_before() {
            use crate::dat::reaudit::no_catalogue_lists_kind;
            let c = c64();
            let zip = crate::synthetic_media::stored_zip(&[("game.dim", b"disk")]);
            let odd = [
                ("prefix.zip", [&[0x55_u8; 5000][..], &zip].concat()),
                ("trailing.zip", [&zip[..], &[0_u8; 9]].concat()),
            ];
            for (name, bytes) in odd {
                let path = c.f.dir.path().join(name);
                std::fs::write(&path, bytes).unwrap();
                zip::ZipArchive::new(std::fs::File::open(&path).unwrap()).unwrap();
                assert!(
                    no_catalogue_lists_kind(&path, &["tap".to_string()].into(), None),
                    "{name}"
                );
                assert!(
                    !no_catalogue_lists_kind(&path, &["dim".to_string()].into(), None),
                    "{name}"
                );
            }
        }

        /// The same exact file under names that mean different releases to a
        /// person (region, revision): the content is identical by SHA-1, so it
        /// is verified, named by the primary provider's catalogue (No-Intro
        /// before TOSEC). Two equally ranked catalogues stay a disagreement.
        #[test]
        fn one_exact_file_is_named_by_the_primary_catalogue_when_names_differ() {
            let mut c = c64();
            let one = |name: &str| vec![(name.to_string(), tape("same bytes"))];
            c.dats[0].2 = one("Racer (USA)");
            c.dats[1].2 = one("Racer (1991)(Pub)(JP)");
            c.dats[2].2 = vec![("Unrelated Misc".to_string(), tape("misc"))];
            c.dats[3].2 = vec![("Unrelated Sports".to_string(), tape("sports"))];
            c.write();
            // The second catalogue is the No-Intro one.
            let second = c.f.dir.path().join("c64-arcade.dat");
            let listing = std::fs::read_to_string(&second).unwrap();
            std::fs::write(&second, listing.replace("TOSEC", "No-Intro")).unwrap();
            c.f.add(31, "racer.tap", Some(&tape("same bytes")), Some(C64));
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            let rows: Vec<(i64, String)> = c
                .identity_rows()
                .into_iter()
                .filter(|(id, ..)| *id == 31)
                .map(|(id, source, ..)| (id, source))
                .collect();
            assert_eq!(rows, vec![(31, "c64-arcade".into())], "{rows:?}");
        }

        /// Two lists that name a game alike but for the release number: both
        /// results are saved and the plain name is the one to rename to, in
        /// either order and whichever list names games first.
        #[test]
        fn a_release_number_leaves_a_verified_game_its_plain_name() {
            use crate::database::VerifiedDatName;
            const PLAIN: &str = "Racer (USA)";
            for number in ["2921", "z002"] {
                for plain_first in [true, false] {
                    // Which list, if any, is of the provider that names first.
                    for primary in [None, Some("c64-adventure"), Some("c64-arcade")] {
                        let mut c = c64();
                        let one = |name: String, body: &str| (name, tape(body));
                        let plain = vec![
                            one(PLAIN.into(), "same"),
                            one("Other (USA)".into(), "other"),
                        ];
                        let numbered = vec![
                            one(format!("{number} - {PLAIN}"), "same"),
                            one(format!("{number} - Other (Europe)"), "other"),
                        ];
                        let (first, second) = match plain_first {
                            true => (plain, numbered),
                            false => (numbered, plain),
                        };
                        c.dats[0].2 = first;
                        c.dats[1].2 = second;
                        c.dats[2].2 = vec![one("Unrelated Misc".into(), "misc")];
                        c.dats[3].2 = vec![one("Unrelated Sports".into(), "sports")];
                        c.write();
                        if let Some(id) = primary {
                            let path = c.f.dir.path().join(format!("{id}.dat"));
                            let text = std::fs::read_to_string(&path).unwrap();
                            std::fs::write(&path, text.replace("TOSEC", "No-Intro")).unwrap();
                        }
                        c.f.add(31, "racer.tap", Some(&tape("same")), Some(C64));
                        c.f.add(32, "other.tap", Some(&tape("other")), Some(C64));
                        c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
                        let case = format!("{number}, plain first {plain_first}, {primary:?}");
                        let rows = |id: i64| -> Vec<String> {
                            c.identity_rows()
                                .into_iter()
                                .filter(|(row, ..)| *row == id)
                                .map(|(_, source, ..)| source)
                                .collect()
                        };
                        assert_eq!(rows(31), ["c64-adventure", "c64-arcade"], "{case}");
                        let registry = c.registry();
                        let configured = crate::dat::configured_catalogues::configured_catalogues(
                            inputs_for(&registry, &c.f),
                        );
                        let names = Database::open_read_only(&c.f.db)
                            .unwrap()
                            .verified_dat_names_for_archives(&[31], &configured)
                            .unwrap();
                        let VerifiedDatName::Usable {
                            rom_name,
                            game_name,
                            ..
                        } = &names[&31].name
                        else {
                            panic!("{case}: {:?}", names[&31].name);
                        };
                        assert_eq!(rom_name, "Racer (USA).tap", "{case}");
                        assert_eq!(game_name, PLAIN, "{case}");
                        // Another region stays a disagreement: the provider
                        // that names first decides, else nobody does.
                        let decided: Vec<String> =
                            primary.iter().map(|id| id.to_string()).collect();
                        assert_eq!(rows(32), decided, "{case}");
                    }
                }
            }
        }

        /// One file listed by two catalogues under different names: verified
        /// as the same file only when the names cannot mean different
        /// releases. Each catalogue's row keeps its own name, and the name to
        /// show or rename to is not chosen for the person.
        #[test]
        fn compatible_names_of_one_file_verify_it_and_real_conflicts_do_not() {
            let mut c = c64();
            let listed = |names: &[(&str, &str)]| -> Vec<(String, Vec<u8>)> {
                names
                    .iter()
                    .map(|(n, body)| (n.to_string(), tape(body)))
                    .collect()
            };
            c.dats[0].2 = listed(&[
                ("Elevator Action (USA, Europe)", "elevator"),
                ("Racer (USA)", "racer"),
                ("Game (USA) (Rev 1)", "revised"),
                ("Title One (USA)", "titled"),
                ("Hacked (USA)", "hacked"),
                ("Counted (Europe) (En,Fr,De)", "counted"),
                ("Miscounted (Europe) (En,Fr)", "miscounted"),
                ("Dumped (USA)", "dumped"),
                ("Built (USA) (Proto 1)", "built"),
                ("Other (USA) (SGB Enhanced)", "other contents"),
                ("Weaker (USA)", "weaker"),
            ]);
            c.dats[1].2 = listed(&[
                ("Elevator Action (1991)(Taito)(EU-US)", "elevator"),
                ("Racer (1991)(Pub)(JP)", "racer"),
                ("Game (1991)(Pub)(US)", "revised"),
                ("Title Two (1991)(Pub)(US)", "titled"),
                ("Hacked (1991)(Pub)(US)[h]", "hacked"),
                ("Counted (1991)(Pub)(EU)(M3)", "counted"),
                ("Miscounted (1991)(Pub)(EU)(M4)", "miscounted"),
                ("Dumped (1991)(Pub)(US)[b]", "dumped"),
                ("Built (1991)(Pub)(US)(proto)[Proto 2]", "built"),
                ("Other (1991)(Pub)(US)[SGB Enhanced]", "other file"),
                ("Weaker (1991)(Pub)(US)", "weaker"),
            ]);
            c.dats[2].2 = listed(&[("Unrelated Misc", "misc")]);
            c.dats[3].2 = listed(&[("Unrelated Sports", "sports")]);
            c.write();
            // The second catalogue lists this one by MD5 alone.
            let second = c.f.dir.path().join("c64-arcade.dat");
            let listing = std::fs::read_to_string(&second).unwrap();
            let strong = format!("sha1=\"{}\"", sha1(&tape("weaker")));
            assert!(listing.contains(&strong));
            std::fs::write(
                &second,
                listing.replace(&strong, "md5=\"513e9187fd9bb2c1255b25b83b3c61f2\""),
            )
            .unwrap();
            for (id, name, body) in [
                (11, "elevator.tap", "elevator"),
                (12, "racer.tap", "racer"),
                (13, "revised.tap", "revised"),
                (14, "titled.tap", "titled"),
                (15, "hacked.tap", "hacked"),
                (16, "miscounted.tap", "miscounted"),
                (17, "dumped.tap", "dumped"),
                (18, "built.tap", "built"),
                (19, "weaker.tap", "weaker"),
                (21, "counted.tap", "counted"),
                (22, "other.tap", "other contents"),
            ] {
                c.f.add(id, name, Some(&tape(body)), Some(C64));
            }
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            let rows: Vec<(i64, String)> = c
                .identity_rows()
                .into_iter()
                .filter(|(id, ..)| *id >= 11)
                .map(|(id, source, ..)| (id, source))
                .collect();
            assert_eq!(
                rows,
                vec![
                    (11, "c64-adventure".into()),
                    (11, "c64-arcade".into()),
                    (21, "c64-adventure".into()),
                    (21, "c64-arcade".into()),
                    // The other catalogue names it alike but lists other
                    // contents: only the one that has these bytes matches.
                    (22, "c64-adventure".into()),
                ],
                "only the compatible names verify"
            );
            let notes: BTreeMap<i64, String> =
                c.f.notes()
                    .into_iter()
                    .map(|n| (n.archive_id, n.reason))
                    .collect();
            for id in 12..=19 {
                assert!(
                    notes[&id].contains("name it differently"),
                    "{id}: {notes:?}"
                );
            }
            let registry = c.registry();
            let configured = crate::dat::configured_catalogues::configured_catalogues(inputs_for(
                &registry, &c.f,
            ));
            let db = Database::open_read_only(&c.f.db).unwrap();
            let evidence = db.current_library_dat_evidence(&configured).unwrap();
            assert!(evidence.exact.contains_key(&11) && !evidence.exact.contains_key(&12));
            let named = db
                .library_dat_identities_for_item(11)
                .unwrap()
                .into_iter()
                .filter_map(|row| row.canonical.canonical_dat_name)
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(named.len(), 2, "both names are kept: {named:?}");
            let names = db
                .verified_dat_names_for_archives(&[11], &configured)
                .unwrap();
            assert!(
                matches!(&names[&11].name, crate::database::VerifiedDatName::NotUsable(why) if why.contains("neither goes first")),
                "{:?}",
                names[&11].name
            );
        }

        #[test]
        fn a_not_listed_result_stops_holding_when_the_game_or_catalogues_change() {
            let c = c64();
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            assert_eq!(c.plan().not_listed, 1);
            let planned =
                |c: &C64Library| ids(group(&c.plan(), "catalogue-set:Commodore 64")).contains(&5);
            assert!(!planned(&c));

            // The game's file is rewritten.
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::write(c.f.root.join("unlisted.tap"), tape("Nobody lists me")).unwrap();
            assert!(planned(&c), "a rewritten file is read again");

            // A list's bytes change.
            let mut c = c64();
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            assert!(!planned(&c));
            c.dats[1].2.push(("New Arcade Game".into(), tape("New")));
            c.write();
            assert!(planned(&c), "new catalogue bytes: read again");

            // A list is removed (or no longer usable).
            let mut c = c64();
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            c.dats.remove(3);
            assert!(planned(&c), "another catalogue set: read again");

            // The game is moved to another system.
            let c = c64();
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            let conn = rusqlite::Connection::open(&c.f.db).unwrap();
            conn.execute(
                "UPDATE platform_assignments SET platform = 'ZX Spectrum' WHERE archive_id = 5",
                [],
            )
            .unwrap();
            drop(conn);
            let plan = c.plan();
            assert_eq!(plan.not_listed, 0, "the record is for another system");
        }

        /// Owner r11 catalogue selector: trying one chosen list on the
        /// games no list matched notes that list as tried, and leaves the
        /// system's own "listed in no catalogue" record as it was; nothing
        /// starts while a rename runs.
        #[test]
        fn a_trial_of_a_chosen_list_notes_it_tried_and_keeps_the_systems_record() {
            use crate::dat::catalogue_trial::{
                QueueReason, TrialPlan, TrialRequest, TrialScope, plan_trial,
            };
            let c = c64();
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            let before = c.not_listed_rows();
            assert_eq!(before.len(), 1, "one game no list holds");
            let registry = c.registry();
            let inputs = inputs_for(&registry, &c.f);
            let configured = crate::dat::configured_catalogues::configured_catalogues(inputs);
            // Two of the system's four lists: tried together.
            let chosen = [c.dats[0].0.clone(), c.dats[1].0.clone()];
            let request = TrialRequest {
                platform: C64.into(),
                source_ids: chosen.to_vec(),
                scope: TrialScope::Unmatched,
            };
            assert!(matches!(
                plan_trial(&c.f.db, &configured, inputs, &request, true),
                Ok(TrialPlan::Queued(QueueReason::RenameRunning))
            ));
            let result = plan_trial(&c.f.db, &configured, inputs, &request, false);
            let Ok(TrialPlan::Ready(plan)) = result else {
                panic!("the unlisted game is planned for the chosen list: {result:?}");
            };
            let planned: Vec<i64> = plan
                .plan
                .groups
                .iter()
                .flat_map(|g| g.items.iter().map(|i| i.archive_id))
                .collect();
            assert_eq!(planned, vec![before[0].0], "only the unmatched game");
            assert!(plan.plan.groups.iter().all(|g| g.chosen_only));
            assert!(
                plan.plan
                    .groups
                    .iter()
                    .flat_map(|g| &g.pool)
                    .all(|one| chosen.contains(&one.source_id)),
                "only the chosen lists are asked"
            );
            let rows_before = c.identity_rows();
            c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            assert_eq!(c.not_listed_rows(), before, "the system's record is kept");
            assert_eq!(
                c.identity_rows(),
                rows_before,
                "no result saved, none changed"
            );
            let notes = c.f.notes();
            for list in &chosen {
                assert!(
                    notes.iter().any(|n| n.archive_id == before[0].0
                        && &n.dat_source_id == list
                        && n.reason == crate::dat::reaudit::TRIED_NOT_LISTED),
                    "{notes:?}"
                );
            }
            // The selector shows the list as tried, with the game unmatched.
            let db = crate::Database::open_read_only(&c.f.db).unwrap();
            let choices =
                crate::dat::catalogue_trial::catalogue_choices(&db, inputs, &configured, C64)
                    .unwrap();
            let row = choices
                .iter()
                .find(|one| one.source_id == chosen[0])
                .unwrap();
            assert!(row.counts.unmatched >= 1, "{row:?}");
        }

        #[test]
        fn a_not_listed_game_is_identified_after_a_catalogue_is_activated_or_replaced() {
            let verified_5 = |c: &C64Library| {
                c.identity_rows()
                    .into_iter()
                    .filter(|row| row.0 == 5 && row.2 == "verified_single_match")
                    .map(|row| row.1)
                    .collect::<Vec<_>>()
            };
            let run_all = |c: &C64Library| {
                let plan = c.plan();
                c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            };

            // Activation: a new catalogue that lists the game joins the set.
            let mut c = c64();
            run_all(&c);
            assert_eq!(c.plan().not_listed, 1, "game 5 is in no catalogue");
            assert!(verified_5(&c).is_empty());
            c.dats.push((
                "c64-new-pack".into(),
                "Commodore C64 - Games - Puzzle - [TAP]".into(),
                vec![("Nobody Lists Me".into(), tape("Nobody lists me"))],
            ));
            c.write();
            let plan = c.plan();
            assert_eq!(
                plan.not_listed, 0,
                "the new set is not the one it was missing from"
            );
            assert!(ids(group(&plan, "catalogue-set:Commodore 64")).contains(&5));
            run_all(&c);
            assert_eq!(verified_5(&c), vec!["c64-new-pack".to_string()]);
            assert!(
                !c.not_listed_rows().iter().any(|row| row.0 == 5),
                "the not-listed note goes once a catalogue lists it"
            );

            // Replacement: an existing catalogue is replaced by a release
            // that now lists the game.
            let mut c = c64();
            run_all(&c);
            assert!(verified_5(&c).is_empty());
            c.dats[3]
                .2
                .push(("Nobody Lists Me".into(), tape("Nobody lists me")));
            c.write();
            run_all(&c);
            assert_eq!(verified_5(&c), vec!["c64-sports".to_string()]);
        }

        fn rows_of(c: &C64Library, id: i64) -> Vec<(String, String)> {
            c.identity_rows()
                .into_iter()
                .filter(|row| row.0 == id)
                .map(|row| (row.1, row.2))
                .collect()
        }

        fn is_planned(plan: &FirstMatchPlan, id: i64) -> bool {
            plan.plan
                .groups
                .iter()
                .any(|g| g.items.iter().any(|i| i.archive_id == id))
        }

        /// The C64 library with only its first catalogue, already checked:
        /// game 1 is verified and game 5 has that catalogue's ordinary "not
        /// in this catalogue".
        fn c64_checked_against_one_list() -> C64Library {
            let mut c = c64();
            c.dats.truncate(1);
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            assert_eq!(
                rows_of(&c, 5),
                vec![("c64-adventure".to_string(), "no_match".to_string())]
            );
            assert!(!is_planned(&c.plan(), 5), "one catalogue: nothing left");
            c
        }

        fn add_list(c: &mut C64Library, id: &str, genre: &str, game: (&str, Vec<u8>)) {
            c.dats.push((
                id.into(),
                format!("Commodore C64 - Games - {genre} - [TAP]"),
                vec![(game.0.into(), game.1)],
            ));
            c.write();
        }

        fn counts_of(c: &C64Library) -> crate::dat::collection_counts::Buckets {
            c.f.sized();
            let registry = c.registry();
            let counts = crate::dat::collection_counts::collection_counts(
                &c.f.db,
                inputs_for(&registry, &c.f),
            )
            .unwrap();
            assert!(counts.is_consistent(), "{counts:?}");
            counts.all
        }

        /// (ready to check, checked and not listed, checked and not settled)
        fn ready_not_listed_unsettled(c: &C64Library) -> (usize, usize, usize) {
            let counts = counts_of(c);
            (
                counts.ready_to_check,
                counts.checked_no_match,
                counts.checked_unsettled,
            )
        }

        /// Its list comes back under a number where none was in use and lacks
        /// the game now: the result stands under an id of its own, once, and is
        /// asked for. It ends with the answer, another list's match or "in
        /// none".
        #[test]
        fn a_result_under_an_id_of_its_own_is_asked_again_and_ends_with_the_answer() {
            use crate::dat::reaudit::{carry_over_then_mark, relink_saved_results};
            for found in [true, false] {
                let mut c = c64_checked_against_one_list();
                let before = counts_of(&c);
                let (_, content) = c.dats[0].2.remove(0);
                (c.dats[0].2).push(("Newly Listed".into(), tape("Newly Listed")));
                c.dats[0].0 = "new-number".into();
                let other = if found { content } else { tape("Nobody") };
                add_list(&mut c, "c64-beside", "Arcade", ("Found Here", other));
                let registry = c.registry();
                let mut lists = crate::dat::configured_catalogues::configured_catalogues(
                    inputs_for(&registry, &c.f),
                );
                lists.get_mut("new-number").unwrap().display_name =
                    format!("TOSEC: {}", c.dats[0].1);
                let (new, gone) = (["new-number".to_string()], ["c64-adventure".to_string()]);
                let back = BTreeSet::from(new.clone());
                carry_over_then_mark(&c.f.db, &lists, &Default::default(), &new, &gone, &back)
                    .unwrap();
                let rows = rows_of(&c, 1);
                assert!(
                    matches!(&rows[..], [(id, _)] if id.starts_with("kept-list:")),
                    "{rows:?}"
                );
                // `counts_of` checks that every game is counted once.
                let counts = counts_of(&c);
                assert_eq!(counts.verified, before.verified, "{counts:?}");
                assert!(is_planned(&c.plan(), 1), "it is asked again");

                let stopped = AtomicBool::new(true);
                c.run(&c.plan().plan, &stopped, &|_| {});
                assert_eq!(rows_of(&c, 1), rows, "no answer yet");
                // Cut off between the new answer and the end of the old one,
                // which was moved some time before.
                let sql = |text: &str| {
                    let connection = rusqlite::Connection::open(&c.f.db).unwrap();
                    connection.execute_batch(text).unwrap();
                };
                sql(
                    "UPDATE library_dat_identities SET updated_at = '2000-01-01T00:00:00Z' \
                     WHERE dat_source_id LIKE 'kept-list:%'; \
                     CREATE TRIGGER cut BEFORE DELETE ON library_dat_identities \
                     WHEN OLD.dat_source_id LIKE 'kept-list:%' \
                     BEGIN SELECT RAISE(ABORT, 'cut off'); END;",
                );
                c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
                assert_eq!(rows_of(&c, 1).len(), 1 + usize::from(found));
                assert_eq!(counts_of(&c).verified, before.verified, "counted once");
                sql("DROP TRIGGER cut;");
                if found {
                    // The next start.
                    relink_saved_results(&c.f.db, &lists, &Default::default()).unwrap();
                } else {
                    c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
                }
                let rows = rows_of(&c, 1);
                assert!(
                    !rows.iter().any(|(id, _)| id.starts_with("kept-list:")),
                    "{rows:?}"
                );
                let lost = usize::from(!found);
                assert_eq!(counts_of(&c).verified, before.verified - lost, "{rows:?}");
                assert_eq!(
                    c.not_listed_rows().iter().any(|row| row.0 == 1),
                    !found,
                    "{rows:?}"
                );
                assert!(!is_planned(&c.plan(), 1), "answered");
            }
        }

        /// The new revision of its list still has the dump once, another list
        /// has it twice: whatever that settles, the game stays verified.
        #[test]
        fn a_list_that_is_unsure_takes_no_older_verification_away() {
            let mut c = c64_checked_against_one_list();
            let content = c.dats[0].2[0].1.clone();
            (c.dats[0].2).push(("Newly Listed".into(), tape("Newly Listed")));
            add_list(&mut c, "c64-beside", "Arcade", ("Twice", content.clone()));
            c.dats[1].2.push(("Twice (Alt)".into(), content));
            c.write();
            let before = counts_of(&c);
            // With "Shared", which only its list has.
            assert_eq!(before.verified_by_older, 2);
            assert!(is_planned(&c.plan(), 1));
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            assert_eq!(counts_of(&c).verified, before.verified);
        }

        /// A title the person chose among two entries of a list stays theirs
        /// when that list gets new contents, also when a better list has the
        /// dump once, under another name.
        #[test]
        fn a_chosen_title_outlasts_a_new_revision_of_its_list() {
            for better in [false, true] {
                let mut c = c64_checked_against_one_list();
                let (title, content) = c.dats[0].2[0].clone();
                let second = format!("{title} (Alt)");
                let choice = serde_json::json!({
                    "title": title, "offered": [title, second], "chosen_at": "2026-12-23",
                });
                rusqlite::Connection::open(&c.f.db)
                    .unwrap()
                    .execute(
                        "UPDATE library_dat_identities SET facts_json = CAST(json_set( \
                         CAST(facts_json AS TEXT), '$.person_choice', json(?1)) AS BLOB) \
                         WHERE archive_id = 1",
                        [choice.to_string()],
                    )
                    .unwrap();
                let then = c.f.facts(1)["source"]["catalogue_sha256"].clone();
                c.dats[0].1 = "Commodore C64 - Games - Homebrew - [TAP]".into();
                c.dats[0].2.push((second, content.clone()));
                // A list beside it, so that the system has several.
                let other = if better { content } else { tape("Nobody") };
                add_list(&mut c, "c64-better", "Arcade", ("Another Name", other));
                // With "Shared", which nobody chose a title for.
                assert_eq!(counts_of(&c).verified_by_older, 2);

                let registry = c.registry();
                let lists = crate::dat::configured_catalogues::configured_catalogues(inputs_for(
                    &registry, &c.f,
                ));
                assert!(!is_planned(&c.plan(), 1), "its own list is asked first");
                c.run(
                    &plan_reaudit(&c.f.db, &lists).unwrap(),
                    &AtomicBool::new(false),
                    &|_| {},
                );
                c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
                let rows = rows_of(&c, 1);
                assert_eq!(rows.len(), 1, "{better}: {rows:?}");
                let facts = c.f.facts(1);
                assert_eq!(facts["person_choice"]["title"], title.as_str());
                assert_ne!(facts["source"]["catalogue_sha256"], then);
                assert_eq!(counts_of(&c).verified_by_older, 0);
            }
        }

        /// A "not found" game is checked again while a list added since has
        /// not been asked, counted as checked before and not as awaiting its
        /// first check, and is not found again once that list has answered. So
        /// is the disk image that the first list could not settle. None of the
        /// four is lost, and all four are offered a check.
        #[test]
        fn a_not_found_game_counts_as_ready_while_another_list_waits() {
            let mut c = c64_checked_against_one_list();
            let before = ready_not_listed_unsettled(&c);
            let (ready, not_listed, unsettled) = before;
            assert!(not_listed >= 1, "{before:?}");
            add_list(
                &mut c,
                "c64-arcade",
                "Arcade",
                ("Arcade Only", tape("Arcade Only")),
            );
            let counts = counts_of(&c);
            let again = counts.needs_checking_again;
            assert_eq!(
                (
                    counts.ready_to_check + again,
                    counts.checked_no_match,
                    counts.checked_unsettled
                ),
                (4, 0, 0),
                "before: {before:?}"
            );
            assert_eq!(ready + not_listed + unsettled, 4);
            assert!(again >= not_listed, "{counts:?}");
            let plan = c.plan();
            let offered = plan.plan.groups.iter().flat_map(|group| &group.items);
            let offered: BTreeSet<i64> = offered.map(|item| item.archive_id).collect();
            assert_eq!(offered.len(), 4);
            c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            assert_eq!(ready_not_listed_unsettled(&c), before);
            assert_eq!(counts_of(&c).needs_checking_again, 0);
        }

        /// A list gets a newer revision: its verified games stay verified by
        /// the one before, and neither the count nor the rename list says of
        /// them "checked before, to be checked again".
        #[test]
        fn a_game_verified_by_an_older_revision_is_never_called_checked_before() {
            use crate::dat::rom_organisation::name_sources as names;
            let mut c = c64_checked_against_one_list();
            let verified = counts_of(&c).verified;
            assert!(verified >= 1);
            c.dats[0].2.push(("Newly Listed".into(), tape("Newly")));
            c.write();
            let counts = counts_of(&c);
            assert_eq!(
                (counts.verified, counts.verified_by_older),
                (verified, verified),
                "{counts:?}"
            );
            let registry = c.registry();
            let configured = crate::dat::configured_catalogues::configured_catalogues(inputs_for(
                &registry, &c.f,
            ));
            let reason = names::preview_by_rule(
                &Database::open_or_create(&c.f.db).unwrap(),
                &[names::RuleGame {
                    path: c.f.root.join("only.tap"),
                    title: "title".into(),
                    platform: C64.into(),
                }],
                &names::NameSource::Catalogue,
                &Default::default(),
                &configured,
                1,
                &Default::default(),
                false,
            )
            .remove(0)
            .preview
            .unwrap_err();
            assert!(names::is_verified_by_older(&reason), "{reason}");
            assert!(!names::is_checked_before(&reason), "{reason}");
        }

        /// The common set-up: one catalogue first, a second added later. The
        /// first list's "not found" must not stop the game being tried
        /// against the second, and the answer must then settle.
        #[test]
        fn a_game_missing_from_the_only_catalogue_is_tried_when_a_second_is_added() {
            let mut c = c64_checked_against_one_list();
            add_list(
                &mut c,
                "c64-new-pack",
                "Puzzle",
                ("Nobody Lists Me", tape("Nobody lists me")),
            );
            let plan = c.plan();
            assert!(is_planned(&plan, 5));
            assert!(!is_planned(&plan, 1), "a verified game is not read again");

            // Stopped before it is read: nothing is saved and it stays planned.
            c.run(&plan.plan, &AtomicBool::new(true), &|_| {});
            assert_eq!(rows_of(&c, 5).len(), 1);
            assert!(is_planned(&c.plan(), 5));

            let verified_1 = rows_of(&c, 1);
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            assert_eq!(
                rows_of(&c, 5),
                vec![
                    ("c64-adventure".to_string(), "no_match".to_string()),
                    (
                        "c64-new-pack".to_string(),
                        "verified_single_match".to_string()
                    )
                ],
                "verified by the new list; the old answer is kept"
            );
            assert_eq!(rows_of(&c, 1), verified_1);
            assert!(!is_planned(&c.plan(), 5), "settled");
        }

        #[test]
        fn a_game_in_neither_catalogue_settles_until_the_set_changes() {
            let mut c = c64_checked_against_one_list();
            add_list(
                &mut c,
                "c64-arcade",
                "Arcade",
                ("Arcade Only", tape("Arcade Only")),
            );
            assert!(is_planned(&c.plan(), 5));
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            assert!(c.not_listed_rows().iter().any(|row| row.0 == 5));
            for _ in 0..2 {
                let plan = c.plan();
                assert!(!is_planned(&plan, 5), "not planned again");
                c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            }
            add_list(
                &mut c,
                "c64-new-pack",
                "Puzzle",
                ("Nobody Lists Me", tape("Nobody lists me")),
            );
            assert!(is_planned(&c.plan(), 5), "another set: tried again");

            // Off and on again: the answer for that very set still holds.
            let added = c.dats.pop().unwrap();
            assert!(!is_planned(&c.plan(), 5), "the set it was settled for");
            c.dats.push(added);
            assert!(is_planned(&c.plan(), 5));
        }

        fn set_state(c: &C64Library, id: i64, state: &str) {
            let conn = rusqlite::Connection::open(&c.f.db).unwrap();
            let changed = conn
                .execute(
                    "UPDATE library_dat_identities SET verification_state = ?2 WHERE archive_id = ?1",
                    rusqlite::params![id, state],
                )
                .unwrap();
            assert_eq!(changed, 1);
        }

        fn current_set(c: &C64Library) -> crate::database::CatalogueSet {
            crate::database::CatalogueSet::new(
                C64,
                c.dats
                    .iter()
                    .map(|(id, _, _)| (id.clone(), c.digest(id)))
                    .collect(),
            )
        }

        #[test]
        fn a_game_without_usable_evidence_in_one_list_is_tried_and_then_left_alone() {
            let mut c = c64_checked_against_one_list();
            set_state(&c, 5, "no_usable_evidence");
            add_list(
                &mut c,
                "c64-arcade",
                "Arcade",
                ("Arcade Only", tape("Arcade Only")),
            );
            // The whole set gives no usable evidence either: an automatic run
            // does not try the game again.
            assert!(is_planned(&c.plan(), 5));
            Database::open_existing(&c.f.db)
                .unwrap()
                .record_dat_recheck_attempts(
                    "catalogue-set:Commodore 64",
                    Some(&current_set(&c).sha256()),
                    &[(
                        5,
                        c.f.root.join("unlisted.tap"),
                        "Not settled by c64-arcade: it gave nothing to compare with".into(),
                    )],
                )
                .unwrap();
            let mut automatic = c.plan();
            automatic.for_automatic_run();
            assert!(!is_planned(&automatic, 5));

            // Read and listed in none: settled for every kind of run.
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            assert!(c.not_listed_rows().iter().any(|row| row.0 == 5));
            assert!(!is_planned(&c.plan(), 5));
        }

        /// Any other saved answer from one list still counts as checked, and
        /// still stops "listed in none" being saved over it.
        #[test]
        fn other_saved_answers_still_block_the_set_check_and_its_record() {
            let mut c = c64_checked_against_one_list();
            let facts = Database::open_read_only(&c.f.db)
                .unwrap()
                .library_dat_identities_for_item(5)
                .unwrap()
                .remove(0);
            add_list(
                &mut c,
                "c64-arcade",
                "Arcade",
                ("Arcade Only", tape("Arcade Only")),
            );
            let set = current_set(&c);
            let record = |c: &C64Library| {
                Database::open_existing(&c.f.db)
                    .unwrap()
                    .record_catalogue_set_no_matches(
                        &set,
                        &[(5, c.f.root.join("unlisted.tap"), facts.clone())],
                        &[],
                    )
                    .unwrap()
            };
            for state in [
                "verified_single_match",
                "ambiguous_multiple_candidates",
                "conflicting",
                "probable",
                "filename_only_not_verified",
            ] {
                set_state(&c, 5, state);
                assert!(!is_planned(&c.plan(), 5), "{state}");
                assert!(record(&c).is_empty(), "{state}");
            }
            for state in ["no_match", "no_usable_evidence"] {
                set_state(&c, 5, state);
                assert_eq!(record(&c), vec![5], "{state}");
            }
        }

        #[test]
        fn a_zip_in_neither_list_is_not_read_again() {
            let mut c = c64();
            c.dats.truncate(1);
            c.f.zip("pack.zip", "pack.tap", &tape("In no list"));
            c.f.add(7, "pack.zip", None, Some(C64));
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            assert_eq!(
                rows_of(&c, 7),
                vec![("c64-adventure".to_string(), "no_match".to_string())]
            );
            add_list(
                &mut c,
                "c64-arcade",
                "Arcade",
                ("Arcade Only", tape("Arcade Only")),
            );
            assert!(is_planned(&c.plan(), 7));
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            assert!(c.not_listed_rows().iter().any(|row| row.0 == 7));
            assert!(!is_planned(&c.plan(), 7), "settled");
        }

        /// Owner, 2027-01-01 ("Reuse EmuWiz-generated full checksums with
        /// trustworthy, unchanged file fingerprints."; "Preserve the original
        /// verification date and distinguish cached identification from fresh
        /// integrity verification."): a game checked before and unchanged
        /// since, on storage that shows every change, is identified by a list
        /// added later from the checksum already saved. The file is not read:
        /// the result keeps the date of the read and says it was saved
        /// without one. On storage that cannot show a change the same game
        /// is read, and its result is an ordinary fresh one.
        #[test]
        fn a_result_is_saved_from_the_saved_checksum_only_where_the_storage_shows_changes() {
            use crate::identity_source::hashing::{FILESYSTEM_TYPE, WITHOUT_CHANGE_TIMES};
            const EXT4: u32 = 0xef53;
            for (kind, without_a_read) in [(EXT4, true), (WITHOUT_CHANGE_TIMES[1].1, false)] {
                FILESYSTEM_TYPE.set(Some(kind));
                let mut c = c64_checked_against_one_list();
                // The read that may stand in later is one made when the
                // file's times were settled: check the game once more then.
                crate::dat::sources::archive_reads::let_files_settle();
                rusqlite::Connection::open(&c.f.db)
                    .unwrap()
                    .execute_batch(
                        "DELETE FROM library_dat_identities WHERE archive_id = 5; \
                         DELETE FROM dat_catalogue_set_no_matches WHERE archive_id = 5;",
                    )
                    .unwrap();
                c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
                let first_read: String = rusqlite::Connection::open(&c.f.db)
                    .unwrap()
                    .query_row(
                        "SELECT audited_at FROM library_dat_identities WHERE archive_id = 5",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                // Long enough that a change could not hide in the file's times.
                crate::dat::sources::archive_reads::let_files_settle();
                add_list(
                    &mut c,
                    "c64-new-pack",
                    "Puzzle",
                    ("Nobody Lists Me", tape("Nobody lists me")),
                );
                c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
                let (state, read, marked): (String, String, Option<String>) =
                    rusqlite::Connection::open(&c.f.db)
                        .unwrap()
                        .query_row(
                            "SELECT verification_state, audited_at, \
                                    json_extract(CAST(facts_json AS TEXT), '$.saved_without_read_at') \
                             FROM library_dat_identities \
                             WHERE archive_id = 5 AND dat_source_id = 'c64-new-pack'",
                            [],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )
                        .unwrap();
                FILESYSTEM_TYPE.set(None);
                assert_eq!(state, "verified_single_match", "{kind:#x}");
                if without_a_read {
                    assert_eq!(read, first_read, "the date of the read is kept");
                    let saved = marked.expect("marked as saved without a read");
                    assert!(saved > first_read, "{saved} after {first_read}");
                } else {
                    assert_eq!(marked, None, "read: an ordinary fresh result");
                    assert!(read > first_read, "{read} after {first_read}");
                }
            }
        }

        /// Screening takes the hashes saved with the earlier answer instead
        /// of reading the unchanged file. A save does so only under the
        /// conditions of [`crate::dat::saved_checksum`]; here the file is
        /// seconds old, so its times cannot vouch for it yet and the save
        /// reads it. A saved hash altered to name another game shows both:
        /// the screen follows it, and the save, reading the file, refuses it.
        #[test]
        fn saved_hashes_are_reused_for_screening_but_never_for_a_save() {
            let mut c = c64_checked_against_one_list();
            let other = c.f.root.join("other.tap");
            std::fs::write(&other, tape("Arcade Only")).unwrap();
            let hashes =
                crate::identity_source::hashing::hash_file(&other, &TrustedRoots::none(), None)
                    .unwrap();
            let conn = rusqlite::Connection::open(&c.f.db).unwrap();
            let facts: Vec<u8> = conn
                .query_row(
                    "SELECT facts_json FROM library_dat_identities WHERE archive_id = 5",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let mut facts: serde_json::Value = serde_json::from_slice(&facts).unwrap();
            facts["audited_hashes"]["crc32"] = hashes.crc32.into();
            facts["audited_hashes"]["md5"] = hashes.md5.into();
            facts["audited_hashes"]["sha1"] = hashes.sha1.into();
            conn.execute(
                "UPDATE library_dat_identities SET facts_json = ?1 WHERE archive_id = 5",
                [serde_json::to_vec(&facts).unwrap()],
            )
            .unwrap();
            drop(conn);
            add_list(
                &mut c,
                "c64-arcade",
                "Arcade",
                ("Arcade Only", tape("Arcade Only")),
            );
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            assert_eq!(rows_of(&c, 5).len(), 1, "the save read the real file");
            assert!(
                !c.not_listed_rows().iter().any(|row| row.0 == 5),
                "the screen used the saved hash, so it did not see \"in neither\""
            );

            // Once the file changes, its saved hashes are no longer used.
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::write(c.f.root.join("unlisted.tap"), tape("Nobody lists me")).unwrap();
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            assert!(c.not_listed_rows().iter().any(|row| row.0 == 5));
        }

        /// r15 (owner: "Recheck only games affected by relevant catalogue
        /// changes", without reading what is already known): a game listed
        /// in none of an earlier set has no result row, only that record.
        /// When the lists change it is screened from the record's hashes,
        /// the file unread. A record altered to name another game shows it:
        /// the screen follows the record, so it does not see "in none".
        #[test]
        fn a_game_listed_in_none_is_screened_again_from_its_saved_hashes() {
            let mut c = c64_checked_against_one_list();
            add_list(
                &mut c,
                "c64-arcade",
                "Arcade",
                ("Arcade Only", tape("Arcade Only")),
            );
            // Changed "in the moment of the read" however slow this machine
            // is: a record of such a read never saves a result by itself
            // (one that may is the next test), so the save reads the file.
            std::fs::File::options()
                .write(true)
                .open(c.f.root.join("unlisted.tap"))
                .unwrap()
                .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))
                .unwrap();
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            let conn = rusqlite::Connection::open(&c.f.db).unwrap();
            let record = |conn: &rusqlite::Connection| -> Option<(String, Vec<u8>)> {
                use rusqlite::OptionalExtension as _;
                conn.query_row(
                    "SELECT set_sha256, facts_json FROM dat_catalogue_set_no_matches WHERE archive_id = 5",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .unwrap()
            };
            let (first_set, facts) = record(&conn).expect("listed in none of the first set");
            // Only the record is left to say anything about the game.
            conn.execute(
                "DELETE FROM library_dat_identities WHERE archive_id = 5",
                [],
            )
            .unwrap();
            let other = c.f.root.join("other.tap");
            std::fs::write(&other, tape("Arcade Only")).unwrap();
            let hashes =
                crate::identity_source::hashing::hash_file(&other, &TrustedRoots::none(), None)
                    .unwrap();
            let mut facts: serde_json::Value = serde_json::from_slice(&facts).unwrap();
            facts["audited_hashes"]["crc32"] = hashes.crc32.into();
            facts["audited_hashes"]["md5"] = hashes.md5.into();
            facts["audited_hashes"]["sha1"] = hashes.sha1.into();
            conn.execute(
                "UPDATE dat_catalogue_set_no_matches SET facts_json = ?1 WHERE archive_id = 5",
                [serde_json::to_vec(&facts).unwrap()],
            )
            .unwrap();
            // A new list has what the record now says, so the game is asked.
            add_list(
                &mut c,
                "c64-more-arcade",
                "Platform",
                ("Arcade Only", tape("Arcade Only")),
            );
            add_list(
                &mut c,
                "c64-new-pack",
                "Puzzle",
                ("Nobody Lists Me", tape("Nobody lists me")),
            );
            assert!(is_planned(&c.plan(), 5), "another set: screened again");
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            assert!(
                record(&conn).is_none_or(|(set, _)| set == first_set),
                "screened from the saved hashes: not seen as in none of the new set"
            );
            assert!(rows_of(&c, 5).is_empty(), "the save read the real file");

            // Once the file changes, the record's hashes are no longer used.
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::write(c.f.root.join("unlisted.tap"), tape("Nobody lists me")).unwrap();
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            // Read now, it is what the new list names.
            assert_eq!(
                rows_of(&c, 5),
                vec![(
                    "c64-new-pack".to_string(),
                    "verified_single_match".to_string()
                )]
            );
            assert!(record(&conn).is_none());
        }

        /// The record itself, as a check writes it, carries the date of the
        /// read: when a new list names the game, its result is saved from
        /// that record with no read at all, dated with the first read. A
        /// record from before that date was kept has none made up for it:
        /// the game is read once, and that read saves the date.
        #[test]
        fn a_new_list_names_a_game_listed_in_none_without_reading_it_again() {
            use crate::dat::sources::archive_reads::let_files_settle;
            use crate::identity_source::hashing::{FILES_HASHED, FILESYSTEM_TYPE};
            const EXT4: u32 = 0xef53;
            for dated in [true, false] {
                FILESYSTEM_TYPE.set(Some(EXT4));
                let mut c = c64_checked_against_one_list();
                add_list(
                    &mut c,
                    "c64-arcade",
                    "Arcade",
                    ("Arcade Only", tape("Arcade Only")),
                );
                // A read that may stand in later is one made when the file's
                // times were settled: written again here, so the checksum
                // kept from the first check is not used, and read after a wait.
                std::fs::write(c.f.root.join("unlisted.tap"), tape("Nobody lists me")).unwrap();
                let_files_settle();
                let conn = rusqlite::Connection::open(&c.f.db).unwrap();
                conn.execute_batch(
                    "DELETE FROM library_dat_identities WHERE archive_id = 5; \
                     DELETE FROM dat_catalogue_set_no_matches WHERE archive_id = 5;",
                )
                .unwrap();
                FILES_HASHED.with_borrow_mut(Vec::clear);
                c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
                assert!(
                    FILES_HASHED.with_borrow(|files| files
                        .iter()
                        .any(|path| path.ends_with("unlisted.tap"))),
                    "the first check reads it, and that is seen here"
                );
                let first_read: String = conn
                    .query_row(
                        "SELECT json_extract(CAST(facts_json AS TEXT), '$.audited_at') \
                         FROM dat_catalogue_set_no_matches WHERE archive_id = 5",
                        [],
                        |r| r.get(0),
                    )
                    .expect("listed in none of the two lists");
                assert!(
                    crate::attention::receipt_utc_seconds(&first_read).is_some(),
                    "the record says when the file was read: {first_read}"
                );
                // Only the record is left to say anything about the game.
                conn.execute(
                    "DELETE FROM library_dat_identities WHERE archive_id = 5",
                    [],
                )
                .unwrap();
                if !dated {
                    // As every such record was written before r15.
                    conn.execute(
                        "UPDATE dat_catalogue_set_no_matches SET facts_json = \
                         CAST(json_set(CAST(facts_json AS TEXT), '$.audited_at', 'preview') AS BLOB) \
                         WHERE archive_id = 5",
                        [],
                    )
                    .unwrap();
                }
                let_files_settle();
                add_list(
                    &mut c,
                    "c64-new-pack",
                    "Puzzle",
                    ("Nobody Lists Me", tape("Nobody lists me")),
                );
                // Its checksum is saved, so it is asked before every game
                // that has to be read; without the date it has to be read too.
                let mut ordered = c.plan();
                let asked = |plan: &FirstMatchPlan| -> Vec<i64> {
                    let groups = plan.plan.groups.iter();
                    groups
                        .flat_map(|group| group.items.iter().map(|item| item.archive_id))
                        .collect()
                };
                let before = asked(&ordered);
                assert!(before.len() > 1 && before[0] != 5, "{before:?}");
                let saved = ordered.checksum_saved.clone();
                assert_eq!(saved.contains(&5), dated);
                // Other games here can have one too: all of those come first.
                let mut all = ordered.clone();
                all.saved_checksums_first();
                let looked_up = asked(&all);
                assert_eq!(looked_up.len(), before.len(), "no game is lost");
                assert!(
                    looked_up
                        .iter()
                        .take(saved.len())
                        .all(|id| saved.contains(id)),
                    "{looked_up:?}, saved {saved:?}"
                );
                if dated {
                    // With this one alone, it goes before the rest.
                    ordered.checksum_saved = BTreeSet::from([5]);
                    ordered.saved_checksums_first();
                    assert_eq!(asked(&ordered)[0], 5);
                    let one = asked(&ordered.truncated(1));
                    assert_eq!(one, vec![5], "the first of a limited run");
                }
                FILES_HASHED.with_borrow_mut(Vec::clear);
                c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
                // (Counted for this file: loose files are not in `full_reads`.)
                let read_now = FILES_HASHED.with_borrow(|files| {
                    files
                        .iter()
                        .filter(|path| path.ends_with("unlisted.tap"))
                        .count()
                });
                let (state, read, marked): (String, String, Option<String>) = conn
                    .query_row(
                        "SELECT verification_state, audited_at, \
                                json_extract(CAST(facts_json AS TEXT), '$.saved_without_read_at') \
                         FROM library_dat_identities \
                         WHERE archive_id = 5 AND dat_source_id = 'c64-new-pack'",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .unwrap();
                FILESYSTEM_TYPE.set(None);
                assert_eq!(state, "verified_single_match", "dated: {dated}");
                if dated {
                    assert_eq!(read_now, 0, "nothing read");
                    assert_eq!(read, first_read, "the date of the first read is kept");
                    assert!(marked.is_some(), "marked as saved without a read");
                } else {
                    assert_eq!(read_now, 1, "read once, no date made up");
                    assert_eq!(marked, None, "an ordinary fresh result");
                    assert!(read > first_read, "{read} after {first_read}");
                }
            }
        }

        /// After the lists of a system changed, its games are taken in this
        /// order: those a saved checksum answers, those never checked, those
        /// that have to be read a second time, and last those an older
        /// revision verified. What the page calls "awaiting first check" is
        /// what goes second, a game only another system's list was asked
        /// about included.
        #[test]
        fn games_never_checked_come_before_those_read_a_second_time() {
            use crate::dat::sources::archive_reads::let_files_settle;
            use crate::identity_source::hashing::{FILESYSTEM_TYPE, FileFingerprint};
            FILESYSTEM_TYPE.set(Some(0xef53));
            let mut c = c64();
            c.dats.truncate(2);
            c.f.add(8, "saved.tap", Some(&tape("Saved")), Some(C64));
            c.f.zip("saved.zip", "saved.tap", &tape("In a ZIP"));
            c.f.add(51, "saved.zip", None, Some(C64));
            let_files_settle();
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            let conn = rusqlite::Connection::open(&c.f.db).unwrap();
            // Game 5 as it was recorded before the date of a read was kept.
            let undated = conn
                .execute(
                    "UPDATE dat_catalogue_set_no_matches SET facts_json = \
                     CAST(json_set(CAST(facts_json AS TEXT), '$.audited_at', 'preview') AS BLOB) \
                     WHERE archive_id = 5",
                    [],
                )
                .unwrap();
            assert_eq!(undated, 1);

            // Packed games with a saved checksum, which is the pack's own:
            // 52 was asked of a list of the C64, 63 of a Spectrum list only.
            for (id, name) in [(52, "before.7z"), (63, "elsewhere.7z")] {
                c.f.add(id, name, Some(&tape(name)), Some(C64));
                let path = c.f.root.join(name);
                let file = FileFingerprint::observe(&path).unwrap();
                let mut facts: serde_json::Value = serde_json::from_slice(
                    &conn
                        .query_row(
                            "SELECT facts_json FROM dat_catalogue_set_no_matches \
                             WHERE archive_id = 8",
                            [],
                            |row| row.get::<_, Vec<u8>>(0),
                        )
                        .unwrap(),
                )
                .unwrap();
                facts["source"] = c.f.facts(1)["source"].clone();
                let source = if id == 63 {
                    facts["source"]["catalogue_names"] =
                        serde_json::json!(["Sinclair ZX Spectrum - Games - [TAP]"]);
                    "zx-list"
                } else {
                    "c64-adventure"
                };
                facts["source"]["source_id"] = source.into();
                facts["audited_hashes"]["size_bytes"] = file.size_bytes.into();
                facts["audit_file"] = serde_json::to_value(&file).unwrap();
                conn.execute_batch(
                    "CREATE TEMP TABLE other AS SELECT * FROM library_dat_identities \
                     WHERE archive_id = 1;",
                )
                .unwrap();
                conn.execute(
                    "UPDATE other SET id = NULL, archive_id = ?1, dat_source_id = ?2, \
                     verification_state = 'no_match', facts_json = ?3",
                    rusqlite::params![id, source, serde_json::to_vec(&facts).unwrap()],
                )
                .unwrap();
                conn.execute_batch(
                    "INSERT INTO library_dat_identities SELECT * FROM other; DROP TABLE other;",
                )
                .unwrap();
            }
            c.f.add(61, "never.tap", Some(&tape("Never")), Some(C64));
            c.f.zip("never.zip", "never.tap", &tape("Never, in a ZIP"));
            c.f.add(62, "never.zip", None, Some(C64));

            // The list that verified game 1 has a new revision, and one joins.
            c.dats[0].2.push(("Newly Listed".into(), tape("Newly")));
            add_list(
                &mut c,
                "c64-new-pack",
                "Puzzle",
                ("Another Game", tape("A game none of the others is")),
            );
            let mut plan = c.plan();
            plan.saved_checksums_first();
            plan.older_revisions_last();
            let order: Vec<i64> = (plan.plan.groups.iter())
                .flat_map(|group| group.items.iter().map(|item| item.archive_id))
                .filter(|id| [1, 5, 8].contains(id) || *id > 50)
                .collect();
            let awaiting = counts_of(&c).ready_to_check;
            FILESYSTEM_TYPE.set(None);
            assert_eq!(order, [8, 51, 61, 62, 63, 5, 52, 1]);
            assert_eq!(awaiting, 3, "the page says the same of 61, 62 and 63");
        }

        /// Owner, 2027-01-02: "Automatically reconsider affected games using
        /// saved identification evidence when catalogues are added or
        /// improved", without reading the games again. A list that joins or
        /// goes, and cannot have the game, leaves the answer as it is: a
        /// loose file by its saved checksum, a ZIP by its own directory.
        /// Only a game a new list could have, or one that changed, is read.
        #[test]
        fn games_in_no_list_are_not_read_again_for_lists_that_cannot_have_them() {
            use crate::dat::rename_apply::identity::full_reads;
            use crate::dat::sources::archive_reads::let_files_settle;
            use crate::identity_source::hashing::{FILES_HASHED, FILESYSTEM_TYPE};
            FILESYSTEM_TYPE.set(Some(0xef53));
            let mut c = c64();
            c.f.zip("pack.zip", "pack.tap", &tape("In no list"));
            c.f.add(7, "pack.zip", None, Some(C64));
            let_files_settle();
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            let conn = rusqlite::Connection::open(&c.f.db).unwrap();
            // As such a record was written before r15: the date of the read
            // is not known.
            conn.execute(
                "UPDATE dat_catalogue_set_no_matches SET facts_json = \
                 CAST(json_set(CAST(facts_json AS TEXT), '$.audited_at', 'preview') AS BLOB)",
                [],
            )
            .unwrap();
            let records = || -> Vec<(i64, String, String)> {
                conn.prepare(
                    "SELECT archive_id, set_sha256, \
                            json_extract(CAST(facts_json AS TEXT), '$.audited_at') \
                     FROM dat_catalogue_set_no_matches ORDER BY archive_id",
                )
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
            };
            // Runs these two games; how often a file was read for it.
            let check = |c: &C64Library| {
                let mut plan = c.plan().plan;
                for group in &mut plan.groups {
                    group.items.retain(|item| [5, 7].contains(&item.archive_id));
                }
                plan.groups.retain(|group| !group.items.is_empty());
                FILES_HASHED.with_borrow_mut(Vec::clear);
                let whole = full_reads();
                let report = c.run(&plan, &AtomicBool::new(false), &|_| {});
                let hashed = FILES_HASHED.with_borrow(Vec::len);
                (report, hashed + full_reads() - whole)
            };
            let first = records();
            assert_eq!(
                first.iter().map(|row| row.0).collect::<Vec<_>>(),
                [5, 7],
                "both are in no list"
            );

            // A list joins that has neither.
            add_list(
                &mut c,
                "c64-long",
                "Puzzle",
                (
                    "Another Game",
                    tape("Another game, of a length none of the others has"),
                ),
            );
            assert!(is_planned(&c.plan(), 5) && is_planned(&c.plan(), 7));
            let (report, reads) = check(&c);
            assert_eq!(reads, 0, "nothing is read");
            assert_eq!((report.no_match, report.verified), (2, 0));
            assert_eq!(report.not_reached, 0);
            assert!(report.not_checked.is_empty(), "{:?}", report.not_checked);
            let second = records();
            for (before, after) in first.iter().zip(&second) {
                assert_eq!(before.0, after.0);
                assert_ne!(before.1, after.1, "the answer is for the lists of today");
                assert_eq!(after.2, "preview", "no date of a read is made up");
            }
            assert!(rows_of(&c, 5).is_empty() && rows_of(&c, 7).is_empty());
            let again = c.plan();
            assert!(
                !is_planned(&again, 5) && !is_planned(&again, 7),
                "the next start asks nothing"
            );

            // A list that goes cannot make a game listed.
            c.dats.retain(|dat| dat.0 != "c64-sports");
            assert!(is_planned(&c.plan(), 5) && is_planned(&c.plan(), 7));
            let (report, reads) = check(&c);
            assert_eq!((reads, report.no_match), (0, 2));
            assert_ne!(records()[0].1, second[0].1);

            // A file that changed is read, whatever the new list has.
            std::fs::write(c.f.root.join("unlisted.tap"), tape("Rewritten, longer")).unwrap();
            add_list(
                &mut c,
                "c64-longer",
                "Platform",
                (
                    "Yet Another Game",
                    tape("Yet another game, and again of a length of its own"),
                ),
            );
            let (report, reads) = check(&c);
            assert_eq!(report.no_match, 2);
            assert!(reads >= 1, "the changed file is read");
            assert!(
                FILES_HASHED.with_borrow(|files| files.iter().any(|f| f.ends_with("unlisted.tap")))
            );

            // A new list has what is in the ZIP: the game is found.
            add_list(
                &mut c,
                "c64-new-pack",
                "Strategy",
                ("In No List", tape("In no list")),
            );
            let (report, _) = check(&c);
            FILESYSTEM_TYPE.set(None);
            assert_eq!(report.verified, 1);
            assert_eq!(
                rows_of(&c, 7),
                vec![(
                    "c64-new-pack".to_string(),
                    "verified_single_match".to_string()
                )]
            );
            assert!(records().iter().all(|row| row.0 != 7));
        }

        #[test]
        fn a_stopped_or_failed_run_never_records_not_listed() {
            give_sets_up_at_once();
            // Stopped while reading the second list.
            let c = c64();
            let cancel = AtomicBool::new(false);
            let report = c.run(&c.plan().plan, &cancel, &|p| {
                if let ReauditProgress::CatalogueOfSet { index: 2, .. } = p {
                    cancel.store(true, Ordering::Relaxed);
                }
            });
            assert!(
                matches!(report.stopped, Some(ReauditStop::Cancelled)),
                "{report:#?}"
            );
            assert!(c.identity_rows().is_empty() && c.not_listed_rows().is_empty());
            assert_eq!(c.plan().plan.games(), 6, "everything is still to do");

            // A list becomes unreadable after planning: the set is refused
            // whole; nothing is saved from the other lists.
            let c = c64();
            let plan = c.plan();
            std::fs::write(c.f.dir.path().join("c64-misc.dat"), "not a catalogue").unwrap();
            let report = c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            assert_eq!(
                report.verified + report.no_match + report.ambiguous,
                0,
                "{report:#?}"
            );
            assert!(c.identity_rows().is_empty() && c.not_listed_rows().is_empty());
        }

        /// Review B1: an archive whose member one list matches twice (or
        /// in part) is evidence about the game: it is never "not listed",
        /// and another list's verified match for it is not saved.
        #[test]
        fn an_archive_member_matched_by_a_list_is_never_read_as_not_listed() {
            let mut c = c64();
            c.dats[2].2.push(("ZT A".into(), tape("ZipTwice")));
            c.dats[2].2.push(("ZT B".into(), tape("ZipTwice")));
            c.dats[1].2.push(("ZT".into(), tape("ZipTwice")));
            c.dats[2]
                .2
                .push(("Only Twice A".into(), tape("Only Twice")));
            c.dats[2]
                .2
                .push(("Only Twice B".into(), tape("Only Twice")));
            c.write();
            c.f.zip("zt.zip", "zt.tap", &tape("ZipTwice"));
            c.f.add(7, "zt.zip", None, Some(C64));
            c.f.zip("only-twice.zip", "ot.tap", &tape("Only Twice"));
            c.f.add(8, "only-twice.zip", None, Some(C64));
            let plan = c.plan();
            assert_eq!(
                ids(group(&plan, "catalogue-set:Commodore 64")),
                vec![1, 2, 3, 4, 5, 6, 7, 8]
            );
            c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            assert!(
                c.identity_rows().iter().all(|row| row.0 != 7 && row.0 != 8),
                "{:#?}",
                c.identity_rows()
            );
            assert_eq!(c.not_listed_rows(), vec![(5, C64.to_string(), 4)]);
            let notes: BTreeMap<i64, String> =
                c.f.notes()
                    .into_iter()
                    .map(|n| (n.archive_id, n.reason))
                    .collect();
            assert!(notes[&7].contains("c64-misc"), "{notes:?}");
            assert!(notes[&8].contains("c64-misc"), "{notes:?}");
        }

        /// Adds a hand-written `<game>` to a written list.
        fn append_game(c: &C64Library, dat: usize, game: &str) {
            let path = c.f.dir.path().join(format!("{}.dat", c.dats[dat].0));
            let xml = std::fs::read_to_string(&path).unwrap();
            std::fs::write(
                &path,
                xml.replace("</datafile>", &format!("{game}</datafile>")),
            )
            .unwrap();
        }

        /// #501 (D1/P1): a list whose only answer about a zip as a whole is
        /// a CRC match, while it lists the zip's member twice, stays
        /// ambiguous. The weaker whole-archive result never replaces the
        /// member evidence, so another list's verified match under the same
        /// name is not saved. (A filename-only answer takes the same path;
        /// it cannot arise for an archive that was hashed.)
        #[test]
        fn a_crc_only_archive_result_never_replaces_ambiguous_member_evidence() {
            let mut c = c64();
            c.dats[2].2.push(("Same A".into(), tape("P1 member")));
            c.dats[2].2.push(("Same B".into(), tape("P1 member")));
            c.dats[1].2.push(("Same".into(), tape("P1 member")));
            c.write();
            c.f.zip("p1.zip", "p1.tap", &tape("P1 member"));
            let zip = std::fs::read(c.f.root.join("p1.zip")).unwrap();
            let mut crc = crate::identity_source::hashing::Crc32::new();
            crc.update(&zip);
            append_game(
                &c,
                2,
                &format!(
                    "<game name=\"Same\"><rom name=\"p1.zip\" size=\"{}\" crc=\"{:08x}\"/></game>",
                    zip.len(),
                    crc.finish()
                ),
            );
            c.f.add(7, "p1.zip", None, Some(C64));
            let plan = c.plan();
            assert_eq!(
                ids(group(&plan, "catalogue-set:Commodore 64")),
                vec![1, 2, 3, 4, 5, 6, 7]
            );
            c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            assert!(
                c.identity_rows().iter().all(|row| row.0 != 7),
                "{:#?}",
                c.identity_rows()
            );
            assert_eq!(c.not_listed_rows(), vec![(5, C64.to_string(), 4)]);
            let notes: BTreeMap<i64, String> =
                c.f.notes()
                    .into_iter()
                    .map(|n| (n.archive_id, n.reason))
                    .collect();
            assert!(notes[&7].contains("c64-misc"), "{notes:?}");
        }

        /// #501 (P2): two lists that prove the same zip member, one by MD5
        /// and one by SHA-1, read the same file. The agreed identity is
        /// saved for both, never refused as "the file changed".
        #[test]
        fn one_member_proved_by_md5_and_by_sha1_is_one_read_and_saved_for_both() {
            let mut c = c64();
            c.dats[1].2.push(("Both Ways".into(), tape("Both Ways")));
            c.write();
            let body = tape("Both Ways");
            let md5: String = md5::Md5::digest(&body)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            append_game(
                &c,
                0,
                &format!(
                    "<game name=\"Both Ways\"><rom name=\"Both Ways.tap\" size=\"{}\" md5=\"{md5}\"/></game>",
                    body.len()
                ),
            );
            c.f.zip("both.zip", "both.tap", &body);
            c.f.add(7, "both.zip", None, Some(C64));
            let plan = c.plan();
            c.run(&plan.plan, &AtomicBool::new(false), &|_| {});
            let rows: Vec<_> = c
                .identity_rows()
                .into_iter()
                .filter(|row| row.0 == 7)
                .collect();
            assert_eq!(
                rows,
                vec![
                    (
                        7,
                        "c64-adventure".into(),
                        "verified_single_match".into(),
                        c.digest("c64-adventure")
                    ),
                    (
                        7,
                        "c64-arcade".into(),
                        "verified_single_match".into(),
                        c.digest("c64-arcade")
                    ),
                ]
            );
        }

        /// Review B2: a save reads the game again. If it reads differently
        /// from the screen (the file was replaced in between), nothing is
        /// saved from that catalogue.
        #[test]
        fn a_file_replaced_before_the_save_saves_nothing_that_was_not_screened() {
            let c = c64();
            let plan = c.plan();
            let replaced = Cell::new(false);
            c.run(&plan.plan, &AtomicBool::new(false), &|p| {
                if let ReauditProgress::Audit(_) = p
                    && !replaced.get()
                {
                    replaced.set(true);
                    // Another game, listed by the corroborating list.
                    std::fs::write(c.f.root.join("shared.tap"), tape("Arcade Only")).unwrap();
                }
            });
            assert!(replaced.get(), "the save phase was reached");
            assert!(
                c.identity_rows().iter().all(|row| row.0 != 2),
                "{:#?}",
                c.identity_rows()
            );
            assert!(c.not_listed_rows().iter().all(|row| row.0 != 2));
        }

        /// Review B3: a stop during the saves records no "listed in none".
        #[test]
        fn a_stop_during_the_saves_records_no_not_listed() {
            give_sets_up_at_once();
            let c = c64();
            let plan = c.plan();
            let cancel = AtomicBool::new(false);
            let report = c.run(&plan.plan, &cancel, &|p| {
                if let ReauditProgress::Audit(_) = p {
                    cancel.store(true, Ordering::Relaxed);
                }
            });
            assert!(
                matches!(report.stopped, Some(ReauditStop::Cancelled)),
                "{report:#?}"
            );
            assert!(c.not_listed_rows().is_empty());
            assert_eq!(c.sets(), 0);
            // Nothing is mistaken for done: the next plan has every unsaved game.
            let next = c.plan();
            assert_eq!(next.not_listed, 0);
            assert_eq!(next.plan.games() + next.already_checked, 6);
        }

        /// The other side of the two tests above (owner, 2027-01-02: "Normal
        /// Stop ... must preserve all successfully completed results"): with
        /// time to finish its games a stopped check ends as one that was never
        /// stopped. "In no list" is recorded for the game every list was
        /// asked about, and for no other.
        #[test]
        fn a_stop_that_lets_the_games_finish_records_what_every_list_answered() {
            let undisturbed = c64();
            undisturbed.run(&undisturbed.plan().plan, &AtomicBool::new(false), &|_| {});
            let not_listed = undisturbed.not_listed_rows();
            assert_eq!(
                not_listed.iter().map(|row| row.0).collect::<Vec<_>>(),
                vec![5]
            );
            for stop_at in [1, 2, 4] {
                let c = c64();
                let plan = c.plan().plan;
                let lists = plan.groups[0].pool.len();
                assert_eq!(not_listed[0].2, lists as i64, "every list was asked");
                let asked = std::cell::RefCell::new(BTreeSet::new());
                let cancel = AtomicBool::new(false);
                let report = c.run(&plan, &cancel, &|p| {
                    if let ReauditProgress::CatalogueOfSet { index, .. } = p {
                        asked.borrow_mut().insert(index);
                        if index == stop_at {
                            cancel.store(true, Ordering::Relaxed);
                        }
                    }
                });
                assert!(cancel.load(Ordering::Relaxed));
                assert_eq!(asked.borrow().len(), lists, "stopped at list {stop_at}");
                assert_eq!(report.no_match, 1, "{report:#?}");
                assert_eq!(c.not_listed_rows(), not_listed);
                assert_eq!(c.identity_rows(), undisturbed.identity_rows());
                assert_eq!(c.plan().plan.games(), undisturbed.plan().plan.games());
            }
        }

        /// A save that fails in the middle: the game it was for is not "in no
        /// list" and has no result; it is checked again. What every list
        /// answered about the others stands.
        #[test]
        fn a_game_whose_save_failed_is_never_not_listed_and_is_checked_again() {
            let c = c64();
            c.f.add(7, "arcade.tap", Some(&tape("Arcade Only")), Some(C64));
            let sql = |text: &str| {
                rusqlite::Connection::open(&c.f.db)
                    .unwrap()
                    .execute_batch(text)
                    .unwrap();
            };
            sql(
                "CREATE TRIGGER no_arcade BEFORE INSERT ON library_dat_identities \
                 WHEN NEW.dat_source_id = 'c64-arcade' \
                 BEGIN SELECT RAISE(ABORT, 'synthetic: the save fails'); END;",
            );
            c.run(&c.plan().plan, &AtomicBool::new(false), &|_| {});
            let about_seven = |c: &C64Library| {
                c.identity_rows().iter().any(|row| row.0 == 7)
                    || c.not_listed_rows().iter().any(|row| row.0 == 7)
            };
            assert!(!about_seven(&c), "{:#?}", c.identity_rows());
            assert!(c.not_listed_rows().iter().all(|row| row.0 == 5));
            assert!(
                c.identity_rows().iter().any(|row| row.0 == 1),
                "the other lists' results are kept"
            );
            sql("DROP TRIGGER no_arcade;");
            let again = c.plan().plan;
            assert!(
                again
                    .groups
                    .iter()
                    .flat_map(|group| &group.items)
                    .any(|item| item.archive_id == 7),
                "it is planned again"
            );
            c.run(&again, &AtomicBool::new(false), &|_| {});
            assert!(
                c.identity_rows()
                    .iter()
                    .any(|row| row.0 == 7 && row.1 == "c64-arcade")
            );
        }

        #[test]
        fn a_limit_and_a_restart_work_across_a_catalogue_set() {
            let c = c64();
            let first = c.plan().truncated(2);
            assert_eq!((first.plan.games(), first.left_out()), (2, 4));
            let report = c.run(&first.plan, &AtomicBool::new(false), &|_| {});
            assert_eq!(report.verified, 2);
            let next = c.plan().truncated(2);
            assert_eq!(ids(group(&next, "catalogue-set:Commodore 64")), vec![3, 4]);
            c.run(&next.plan, &AtomicBool::new(false), &|_| {});
            // 3 and 4 were settled as needing review: the next limited run
            // moves on to 5 and 6 instead of trying them again.
            let last = c.plan().truncated(2);
            assert_eq!(ids(group(&last, "catalogue-set:Commodore 64")), vec![5, 6]);
        }
    }
}

/// Blue Rename: a verified game's saved result is tied to its file name, so
/// after a rename (and after its Undo) the one-game re-check reads the file
/// again and keeps it verified only when it still matches.
#[test]
fn one_game_recheck_after_a_rename_and_its_undo_keeps_only_matching_proof() {
    use crate::dat::reaudit::recheck_game;
    let f = Fixture::new();
    f.write_games_dat(2, "v1");
    f.add(1, "g0000.tap", Some(&body(0)), Some("ZX Spectrum"));
    f.add(2, "g0001.tap", Some(&body(1)), Some("ZX Spectrum"));
    assert_eq!(f.run().verified, 2);
    let current = |f: &Fixture| f.statuses();
    assert!(current(&f).values().all(|s| *s == Status::Current));
    let other_before = f.facts(2);
    let move_row = |from: &str, to: &str| {
        std::fs::rename(f.root.join(from), f.root.join(to)).unwrap();
        let conn = rusqlite::Connection::open(&f.db).unwrap();
        conn.execute(
            "UPDATE archives SET relative_path=?1, file_name_cached=?1, absolute_path_cached=?2 WHERE id=1",
            rusqlite::params![to.as_bytes(), f.root.join(to).as_os_str().as_bytes()],
        )
        .unwrap();
    };
    let recheck = |f: &Fixture| {
        recheck_game(
            &f.db,
            1,
            &f.configured(),
            &|_| Ok(f.resolved()),
            &TrustedRoots::none(),
            &AtomicBool::new(false),
        )
        .unwrap()
    };

    // Renamed: the saved proof stops counting until the file is read again.
    move_row("g0000.tap", "Renamed Game.tap");
    assert_ne!(current(&f)[&1], Status::Current);
    let summary = recheck(&f).summary().unwrap();
    assert!(summary.contains("still verified"), "{summary}");
    assert_eq!(current(&f)[&1], Status::Current);
    assert_eq!(f.saved_state(1).unwrap().0, "verified_single_match");
    // Only that game was read and saved.
    assert_eq!(f.facts(2), other_before);
    // Nothing more to do once current.
    let again = recheck(&f);
    assert!(again.report.is_none());
    assert_eq!(
        again.summary().unwrap(),
        "Its catalogue result is still current."
    );

    // Undo puts the old name back: checked again, verified again.
    move_row("Renamed Game.tap", "g0000.tap");
    assert!(recheck(&f).summary().unwrap().contains("still verified"));
    assert_eq!(current(&f)[&1], Status::Current);

    // A file that no longer matches is never kept verified; the replaced
    // verified result is kept in history.
    std::fs::write(f.root.join("g0000.tap"), b"different content now").unwrap();
    let summary = recheck(&f).summary().unwrap();
    assert!(summary.contains("no longer matches"), "{summary}");
    assert_ne!(f.saved_state(1).unwrap().0, "verified_single_match");
    assert!(
        f.history()
            .iter()
            .any(|(id, state, _, _)| *id == 1 && state == "verified_single_match")
    );

    // A game with no saved result has nothing to keep verified.
    f.add(3, "g0002.tap", Some(&body(2)), Some("ZX Spectrum"));
    assert!(
        recheck_game(
            &f.db,
            3,
            &f.configured(),
            &|_| Ok(f.resolved()),
            &TrustedRoots::none(),
            &AtomicBool::new(false),
        )
        .unwrap()
        .summary()
        .is_none()
    );
}

#[path = "reaudit/auto_pass.rs"]
mod auto_pass;
#[path = "reaudit/bulk.rs"]
mod bulk;
#[path = "reaudit/counts.rs"]
mod counts;
#[path = "reaudit/kept.rs"]
mod kept;
#[path = "reaudit/linked_folders.rs"]
mod linked_folders;
#[path = "reaudit/remote.rs"]
mod remote;

/// A person chose a title for bytes that fit two entries. A later re-check that
/// finds the same bytes under the same entries again is not a contradiction of
/// the saved match, and the game does not "need a choice": the choice stands.
#[test]
fn a_kept_title_choice_is_neither_a_contradiction_nor_a_game_needing_a_choice() {
    let f = Fixture::legacy_library(2);
    // The same bytes as game 0 are now also listed under a second title.
    let dat = std::fs::read_to_string(&f.dat).unwrap();
    let sha1: String = Sha1::digest(body(0))
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let second = format!(
        "<game name=\"Game 0000 (Rev 1)\"><rom name=\"Game 0000 (Rev 1).tap\" size=\"{}\" sha1=\"{sha1}\"/></game></datafile>",
        body(0).len()
    );
    std::fs::write(&f.dat, dat.replace("</datafile>", &second)).unwrap();
    // The saved match for game 0 is the person's choice of the first title.
    let choice = r#"{"title":"Game 0000","offered":["Game 0000","Game 0000 (Rev 1)"],"chosen_at":"2026-12-23"}"#;
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    let changed = conn
        .execute(
            "UPDATE library_dat_identities \
             SET facts_json = CAST(json_set(CAST(facts_json AS TEXT), '$.person_choice', json(?1)) AS BLOB) \
             WHERE archive_id = 1",
            [choice],
        )
        .unwrap();
    assert_eq!(changed, 1);
    drop(conn);

    let report = f.reaudit(2);
    assert_eq!(
        report.contradictions.len(),
        0,
        "{:?}",
        report.contradictions
    );
    assert_eq!(report.ambiguous, 0);
    // And the choice is still what is saved for that game.
    assert_eq!(f.facts(1)["person_choice"]["title"], "Game 0000");
}

/// The sets of one run share the catalogue and the library's places: a small
/// set costs its own games, not the whole catalogue and library again.
#[test]
fn the_sets_of_one_run_look_the_catalogue_up_once_and_all_save() {
    let f = Fixture::legacy_library(5);
    let plan = f.plan();
    let calls = Cell::new(0usize);
    let report = run_reaudit(
        &f.db,
        &plan,
        &|_| {
            calls.set(calls.get() + 1);
            Ok(f.resolved())
        },
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        ReauditLimits {
            max_games_per_set: 2,
            max_bytes_per_set: u64::MAX,
        },
        &|_| {},
    )
    .unwrap();
    assert_eq!((report.verified, report.sets_saved), (5, 3), "{report:?}");
    assert_eq!(calls.get(), 1, "one look-up for three sets");
    assert!(f.statuses().values().all(|s| *s == Status::Current));
}

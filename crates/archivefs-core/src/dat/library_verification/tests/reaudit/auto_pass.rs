//! Automatic background identification: one bounded pass is the ordinary
//! re-check and first-time matching, run without a button, yielding to other
//! work and never leaving part of a set behind.
use super::first_matching::inputs_for;
use super::*;
use crate::dat::auto_identify::{
    AutoPassHeld, AutoPassInputs, AutoPassLimits, AutoPassPlans, AutoPassProgress, AutoPassReport,
    AutoPhase, FIRST_RUN_BACKUP_PURPOSE, recorded_first_run_backup, run_background_pass,
    run_background_pass_reusing,
};
use std::sync::Mutex;
use std::sync::atomic::Ordering;

fn limits(games_per_pass: usize, per_set: usize) -> AutoPassLimits {
    AutoPassLimits {
        games_per_pass,
        sets: ReauditLimits {
            max_games_per_set: per_set,
            max_bytes_per_set: u64::MAX,
        },
    }
}

fn real_backup(path: &Path) -> crate::Result<crate::VerifiedLibraryBackup> {
    crate::create_verified_library_backup(path, FIRST_RUN_BACKUP_PURPOSE)
}

fn pass_with(
    f: &Fixture,
    limits: AutoPassLimits,
    cancel: &AtomicBool,
    gate: &dyn Fn() -> Result<(), String>,
    busy: &(dyn Fn() -> bool + Sync),
    progress: &dyn Fn(AutoPassProgress),
) -> AutoPassReport {
    pass_backing_up(f, limits, cancel, gate, busy, progress, &real_backup)
}

fn pass_backing_up(
    f: &Fixture,
    limits: AutoPassLimits,
    cancel: &AtomicBool,
    gate: &dyn Fn() -> Result<(), String>,
    busy: &(dyn Fn() -> bool + Sync),
    progress: &dyn Fn(AutoPassProgress),
    make_backup: &dyn Fn(&Path) -> crate::Result<crate::VerifiedLibraryBackup>,
) -> AutoPassReport {
    f.sized();
    let registry = f.registry();
    let inputs = inputs_for(&registry, f);
    let configured = crate::dat::configured_catalogues::configured_catalogues(inputs);
    run_background_pass(
        &f.db,
        &AutoPassInputs {
            configured: &configured,
            for_platform: &|platform| {
                crate::dat::catalogue_selection::resolve_catalogue_for_platform(platform, inputs)
            },
            resolve: &|id| {
                crate::dat::configured_catalogues::resolve_configured_catalogue(id, inputs)
            },
            trusted: &TrustedRoots::none(),
            gate,
            make_backup,
            busy,
            include_remote: false,
            include_local_archives: true,
            planning_stop: None,
        },
        limits,
        cancel,
        progress,
    )
    .unwrap()
}

fn pass(f: &Fixture, limits: AutoPassLimits) -> AutoPassReport {
    pass_with(
        f,
        limits,
        &AtomicBool::new(false),
        &|| Ok(()),
        &|| false,
        &|_| {},
    )
}

fn rows(f: &Fixture) -> BTreeMap<i64, Vec<(String, String)>> {
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    let mut out: BTreeMap<i64, Vec<(String, String)>> = BTreeMap::new();
    let mut statement = conn
        .prepare("SELECT archive_id, dat_source_id, verification_state FROM library_dat_identities ORDER BY archive_id, dat_source_id")
        .unwrap();
    let found = statement
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?)))
        .unwrap();
    for row in found {
        let (id, source, state) = row.unwrap();
        out.entry(id).or_default().push((source, state));
    }
    out
}

/// Three #279 legacy rows (games 1-3), plus games never matched: 10 is in
/// the catalogue, 11 is not, 12 has no known system, 13 is a Game Boy game
/// that neither installed Game Boy catalogue lists.
fn world() -> Fixture {
    let f = Fixture::legacy_library(3);
    f.add(10, "new.tap", Some(&body(1)), Some("ZX Spectrum"));
    f.add(
        11,
        "unknown.tap",
        Some(b"in no catalogue"),
        Some("ZX Spectrum"),
    );
    f.add(12, "mystery.bin", Some(b"?"), None);
    f.add(13, "game.gb", Some(b"gb"), Some("Game Boy"));
    f
}

#[test]
fn a_pass_rechecks_legacy_rows_matches_new_games_and_promotes_nothing_uncertain() {
    let f = world();
    assert!(
        f.statuses().values().all(|s| *s == Status::MissingProof),
        "{:?}",
        f.statuses()
    );
    let phases = Mutex::new(Vec::new());
    let planned = Mutex::new(Vec::new());
    let report = pass_with(
        &f,
        limits(100, 2),
        &AtomicBool::new(false),
        &|| Ok(()),
        &|| false,
        &|p| {
            if let AutoPassProgress::Phase { phase, games } = p {
                phases.lock().unwrap().push((phase, games));
            } else if let AutoPassProgress::Planned { left } = p {
                planned.lock().unwrap().push(left);
            }
        },
    );
    assert_eq!(report.held, None);
    // Said once, before anything is read: all six games, under their systems.
    let planned = planned.lock().unwrap();
    assert_eq!(planned.len(), 1);
    let games: usize = planned[0].iter().map(|(_, games)| games).sum();
    assert_eq!(games, 6, "{planned:?}");
    assert!(
        planned[0].contains(&("Game Boy".to_string(), 1)),
        "{planned:?}"
    );
    assert_eq!(
        *phases.lock().unwrap(),
        vec![(AutoPhase::FirstMatch, 3), (AutoPhase::Recheck, 3)]
    );
    assert_eq!(report.recheck.as_ref().unwrap().verified, 3);
    assert_eq!(report.first_match.as_ref().unwrap().verified, 1);
    assert!(!report.more_to_do());
    assert!(f.statuses().values().all(|s| *s == Status::Current));
    let rows = rows(&f);
    let verified = |id: i64| {
        rows.get(&id)
            .is_some_and(|r| r.iter().any(|(_, state)| state.starts_with("verified")))
    };
    assert!([1, 2, 3, 10].into_iter().all(verified), "{rows:#?}");
    // Not in the catalogue, no system, or listed by no Game Boy catalogue:
    // never verified.
    assert!(![11, 13].into_iter().any(verified), "{rows:#?}");
    assert!(!rows.contains_key(&12), "{rows:#?}");

    // Nothing left: the next pass reads nothing and writes nothing.
    let again = pass(&f, limits(100, 2));
    assert_eq!((again.read(), again.saved()), (0, 0), "{again:#?}");
    assert!(!again.more_to_do());
}

/// "Identify these games" on one system reads that system's games and no
/// others; the next ordinary pass finds the rest still to do.
#[test]
fn a_plan_for_one_system_reads_only_that_systems_games() {
    let f = world();
    f.sized();
    let run = |system: &str| {
        let registry = f.registry();
        let inputs = inputs_for(&registry, &f);
        let configured = crate::dat::configured_catalogues::configured_catalogues(inputs);
        let cancel = AtomicBool::new(false);
        let inputs = AutoPassInputs {
            configured: &configured,
            for_platform: &|platform| {
                crate::dat::catalogue_selection::resolve_catalogue_for_platform(platform, inputs)
            },
            resolve: &|id| {
                crate::dat::configured_catalogues::resolve_configured_catalogue(id, inputs)
            },
            trusted: &TrustedRoots::none(),
            gate: &|| Ok(()),
            make_backup: &real_backup,
            busy: &|| false,
            include_remote: false,
            include_local_archives: true,
            planning_stop: None,
        };
        let mut plan = Some(AutoPassPlans::for_system(&f.db, &inputs, system, &cancel)?);
        let report = run_background_pass_reusing(
            &f.db,
            &inputs,
            limits(usize::MAX, 2),
            &cancel,
            &|_| {},
            &mut plan,
        )?;
        assert!(plan.is_none(), "nothing of this system is left");
        Ok::<_, String>(report)
    };
    // The Game Boy game only: every Spectrum result is as old as before.
    let game_boy = run("Game Boy").unwrap();
    assert_eq!((game_boy.held.clone(), game_boy.read()), (None, 1));
    assert!(
        f.statuses()
            .values()
            .filter(|s| **s == Status::MissingProof)
            .count()
            >= 3
    );
    assert!(!rows(&f).contains_key(&10));
    // The Spectrum: its three old results and its two new games.
    let spectrum = run("ZX Spectrum").unwrap();
    assert_eq!((spectrum.read(), spectrum.verified()), (5, 4));
    // Both systems are done: an ordinary pass has nothing left.
    assert_eq!(pass(&f, limits(100, 2)).read(), 0);
    assert!(run("no such system").is_err());
}

#[test]
fn the_pass_limit_leaves_the_rest_for_the_next_pass() {
    let f = world();
    let first = pass(&f, limits(2, 1));
    assert_eq!(first.read(), 2);
    assert!(first.left_for_later > 0 && first.more_to_do(), "{first:#?}");
    let mut passes = 1;
    while pass(&f, limits(2, 1)).more_to_do() {
        passes += 1;
        assert!(passes < 10, "the passes never finish");
    }
    assert!(f.statuses().values().all(|s| *s == Status::Current));
    let last = pass(&f, limits(2, 1));
    assert_eq!((last.read(), last.saved()), (0, 0));
}

/// One pass that reuses `plans`, counting how often a system's catalogues
/// were looked up (planning does that; a kept plan does not).
fn pass_reusing(
    f: &Fixture,
    limits: AutoPassLimits,
    busy: &(dyn Fn() -> bool + Sync),
    plans: &mut Option<AutoPassPlans>,
    lookups: &std::sync::atomic::AtomicUsize,
) -> AutoPassReport {
    f.sized();
    let registry = f.registry();
    let inputs = inputs_for(&registry, f);
    let configured = crate::dat::configured_catalogues::configured_catalogues(inputs);
    run_background_pass_reusing(
        &f.db,
        &AutoPassInputs {
            configured: &configured,
            for_platform: &|platform| {
                lookups.fetch_add(1, Ordering::Relaxed);
                crate::dat::catalogue_selection::resolve_catalogue_for_platform(platform, inputs)
            },
            resolve: &|id| {
                crate::dat::configured_catalogues::resolve_configured_catalogue(id, inputs)
            },
            trusted: &TrustedRoots::none(),
            gate: &|| Ok(()),
            make_backup: &real_backup,
            busy,
            include_remote: false,
            include_local_archives: true,
            planning_stop: None,
        },
        limits,
        &AtomicBool::new(false),
        &|_| {},
        plans,
    )
    .unwrap()
}

/// A run of limited passes plans once: later passes read the rest of the
/// kept plan without planning again, and end exactly where passes that plan
/// every time end. A pass held by other work keeps no plan.
#[test]
fn passes_of_one_run_plan_once_and_end_where_planning_every_time_ends() {
    use std::sync::atomic::AtomicUsize;
    let f = world();
    let lookups = AtomicUsize::new(0);
    let mut plans = None;
    let first = pass_reusing(&f, limits(2, 1), &|| false, &mut plans, &lookups);
    assert_eq!(first.read(), 2);
    assert!(
        first.plan_kept && plans.is_some() && first.more_to_do(),
        "{first:#?}"
    );
    let planned = lookups.load(Ordering::Relaxed);
    assert!(planned > 0, "the first pass plans");
    let mut passes = 1;
    loop {
        let report = pass_reusing(&f, limits(2, 1), &|| false, &mut plans, &lookups);
        assert!(
            report.read() > 0,
            "a kept plan always reads other games: {report:#?}"
        );
        if !report.more_to_do() {
            break;
        }
        passes += 1;
        assert!(passes < 10, "the passes never finish");
    }
    assert!(passes > 1, "the limit split the run into several passes");
    assert_eq!(
        lookups.load(Ordering::Relaxed),
        planned,
        "later passes never plan again"
    );
    assert!(plans.is_none(), "nothing is kept once everything is read");
    assert!(f.statuses().values().all(|s| *s == Status::Current));

    // Same end state as passes that plan every time.
    let g = world();
    while pass(&g, limits(2, 1)).more_to_do() {}
    assert_eq!(rows(&f), rows(&g));

    // Held by other work: nothing read, and no plan kept for later.
    let h = world();
    let mut plans = Some(AutoPassPlans::default());
    let held = pass_reusing(&h, limits(2, 1), &|| true, &mut plans, &lookups);
    assert_eq!(held.held, Some(AutoPassHeld::Busy));
    assert_eq!(held.read(), 0);
    let mut plans = None;
    let _ = pass_reusing(&h, limits(2, 1), &|| false, &mut plans, &lookups);
    assert!(plans.is_some());
}

/// The first pass after a count uses what the count planned: it looks up no
/// system's catalogues again and ends exactly where a pass that plans ends. A
/// plan made with other catalogues is not used.
#[test]
fn a_pass_after_a_count_does_not_plan_again() {
    use crate::dat::collection_counts::collection_counts_since_change;
    use std::sync::atomic::AtomicUsize;
    let f = world();
    f.sized();
    let never = AtomicBool::new(false);
    let registry = f.registry();
    let inputs = inputs_for(&registry, &f);
    let mut configured = crate::dat::configured_catalogues::configured_catalogues(inputs);
    let (note, outdated) = (f.dir.path().join("note"), f.dir.path().join("outdated"));
    let looked_at = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    crate::dat::reaudit::show_progress_in(looked_at.clone());
    let (_, planned) =
        collection_counts_since_change(&f.db, inputs, &never, &note, &outdated).unwrap();
    let planned = planned.expect("nothing changed during the count");
    let games = 7;
    assert!(
        looked_at.load(Ordering::Relaxed) >= games,
        "a count shows that it gets on, game by game"
    );
    let mut plans = AutoPassPlans::from_count(&f.db, &configured, planned.clone(), &never);
    assert!(plans.as_ref().is_some_and(|plans| plans.games() > 0));

    let lookups = AtomicUsize::new(0);
    let report = pass_reusing(&f, limits(100, 2), &|| false, &mut plans, &lookups);
    assert_eq!(lookups.load(Ordering::Relaxed), 0, "planned once");
    let g = world();
    let same = pass(&g, limits(100, 2));
    assert_eq!(report.read(), same.read());
    assert_eq!(rows(&f), rows(&g));

    let one = configured.keys().next().unwrap().clone();
    configured.remove(&one);
    assert!(AutoPassPlans::from_count(&f.db, &configured, planned, &never).is_none());
}

/// Other work beginning while a pass plans (the window raises `cancel`)
/// no longer throws the plan away: planning finishes, nothing is read, the
/// plan is kept, and the next pass reads from it without planning again
/// (the owner's r10 log: 168 passes, each planning the whole library for
/// about 71 s). Only the person's own stop ends planning.
#[test]
fn a_pass_stopped_by_other_work_while_planning_resumes_without_planning_again() {
    use std::sync::atomic::AtomicUsize;
    let f = world();
    f.sized();
    let registry = f.registry();
    let inputs = inputs_for(&registry, &f);
    let configured = crate::dat::configured_catalogues::configured_catalogues(inputs);
    let lookups = AtomicUsize::new(0);
    let cancel = AtomicBool::new(false);
    let person_stop = AtomicBool::new(false);
    let run = |plans: &mut Option<AutoPassPlans>, during_planning: bool| {
        run_background_pass_reusing(
            &f.db,
            &AutoPassInputs {
                configured: &configured,
                for_platform: &|platform| {
                    lookups.fetch_add(1, Ordering::Relaxed);
                    if during_planning {
                        // Other work begins while the pass plans.
                        cancel.store(true, Ordering::Relaxed);
                    }
                    crate::dat::catalogue_selection::resolve_catalogue_for_platform(
                        platform, inputs,
                    )
                },
                resolve: &|id| {
                    crate::dat::configured_catalogues::resolve_configured_catalogue(id, inputs)
                },
                trusted: &TrustedRoots::none(),
                gate: &|| Ok(()),
                make_backup: &real_backup,
                busy: &|| false,
                include_remote: false,
                include_local_archives: true,
                planning_stop: Some(&person_stop),
            },
            limits(100, 2),
            &cancel,
            &|_| {},
            plans,
        )
        .unwrap()
    };
    let before = rows(&f);
    let mut plans = None;
    let stopped = run(&mut plans, true);
    assert_eq!(stopped.held, Some(AutoPassHeld::Cancelled), "{stopped:#?}");
    assert_eq!(stopped.read(), 0);
    assert_eq!(rows(&f), before, "nothing read or saved");
    assert!(stopped.plan_kept && plans.is_some(), "the plan is kept");
    assert!(stopped.end_line.contains("stopped"), "{}", stopped.end_line);
    let planned = lookups.load(Ordering::Relaxed);
    assert!(planned > 0);

    cancel.store(false, Ordering::Relaxed);
    let resumed = run(&mut plans, false);
    assert_eq!(
        lookups.load(Ordering::Relaxed),
        planned,
        "not planned again"
    );
    assert!(resumed.read() > 0, "{resumed:#?}");
    let g = world();
    while pass(&g, limits(100, 2)).more_to_do() {}
    assert_eq!(rows(&f), rows(&g), "the same end as a pass that planned");
}

/// A kept game whose file was renamed or moved since is taken out before
/// anything is read: never read at a dead path, never called missing.
#[test]
fn a_kept_plan_drops_a_game_that_moved_without_reading_it() {
    use std::sync::atomic::AtomicUsize;
    let f = world();
    let lookups = AtomicUsize::new(0);
    let mut plans = None;
    let first = pass_reusing(&f, limits(1, 1), &|| false, &mut plans, &lookups);
    assert!(first.plan_kept, "{first:#?}");
    let kept = plans.as_ref().unwrap().games();
    // Rename every remaining game's file away from where the plan says.
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    let mut moved = 0;
    for (path,) in conn
        .prepare("SELECT absolute_path_cached FROM archives")
        .unwrap()
        .query_map([], |r| Ok((r.get::<_, Vec<u8>>(0)?,)))
        .unwrap()
        .map(Result::unwrap)
    {
        let path = PathBuf::from(String::from_utf8(path).unwrap());
        if path.exists() && std::fs::rename(&path, path.with_extension("moved")).is_ok() {
            moved += 1;
        }
    }
    assert!(moved > 0 && kept > 0);
    let next = pass_reusing(&f, limits(100, 1), &|| false, &mut plans, &lookups);
    assert_eq!(next.read(), 0, "nothing read at a dead path: {next:#?}");
    assert!(plans.is_none(), "every kept game moved");
}

/// Every pass says how it ended, also when held before planning.
#[test]
fn a_held_pass_logs_how_it_ended() {
    let f = world();
    let busy = pass_with(
        &f,
        limits(100, 2),
        &AtomicBool::new(false),
        &|| Ok(()),
        &|| true,
        &|_| {},
    );
    assert!(
        busy.end_line
            .starts_with("pass: ended before planning: held: other library work"),
        "{}",
        busy.end_line
    );
    let gate = pass_with(
        &f,
        limits(100, 2),
        &AtomicBool::new(false),
        &|| Err("a rename is running".into()),
        &|| false,
        &|_| {},
    );
    assert!(
        gate.end_line.contains("a rename is running"),
        "{}",
        gate.end_line
    );
    let done = pass(&f, limits(100, 2));
    assert!(
        done.end_line.contains("finished; read "),
        "{}",
        done.end_line
    );
}

#[test]
fn a_closed_writer_gate_or_other_library_work_reads_and_writes_nothing() {
    let f = world();
    let before = rows(&f);
    let gate = pass_with(
        &f,
        limits(100, 2),
        &AtomicBool::new(false),
        &|| Err("another EmuWiz that could write to this library's folders is running".into()),
        &|| false,
        &|_| {},
    );
    assert_eq!(
        gate.held,
        Some(AutoPassHeld::Gate(
            "another EmuWiz that could write to this library's folders is running".into()
        ))
    );
    let busy = pass_with(
        &f,
        limits(100, 2),
        &AtomicBool::new(false),
        &|| Ok(()),
        &|| true,
        &|_| {},
    );
    assert_eq!(busy.held, Some(AutoPassHeld::Busy));
    for report in [&gate, &busy] {
        assert!(report.recheck.is_none() && report.first_match.is_none());
        assert!(!report.more_to_do());
    }
    assert_eq!(rows(&f), before);
}

#[test]
fn other_work_starting_between_the_halves_holds_the_rechecks() {
    use std::sync::atomic::AtomicUsize;
    let f = world();
    // Other work begins once the last game without an answer has one.
    let busy = AtomicBool::new(false);
    let (begun, sets) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let report = pass_with(
        &f,
        limits(100, 2),
        &AtomicBool::new(false),
        &|| Ok(()),
        &|| busy.load(Ordering::Relaxed),
        &|p| match p {
            AutoPassProgress::Run(ReauditProgress::SetStarted { games, .. }) => {
                begun.fetch_add(games, Ordering::Relaxed);
                sets.fetch_add(1, Ordering::Relaxed);
            }
            AutoPassProgress::Run(ReauditProgress::SetSaved { .. })
                if begun.load(Ordering::Relaxed) == 3 =>
            {
                busy.store(true, Ordering::Relaxed);
            }
            _ => {}
        },
    );
    assert_eq!(sets.load(Ordering::Relaxed), 2, "no set of the re-checks");
    assert_eq!(report.held, Some(AutoPassHeld::Busy));
    assert_eq!(report.first_match.as_ref().unwrap().verified, 1);
    assert!(report.recheck.is_none());
    assert!(report.plan_kept, "they wait in the plan: {report:#?}");
    assert!(f.statuses().values().any(|s| *s == Status::MissingProof));
    assert!(rows(&f).contains_key(&10));
    // They are done by the next pass.
    let rest = pass(&f, limits(100, 2));
    assert_eq!(rest.recheck.as_ref().unwrap().verified, 3);
    assert!(f.statuses().values().all(|s| *s == Status::Current));
}

/// Owner: games never checked go above those checked before. That holds for
/// each whole pass, saved results to check again included, which still get a
/// share of it. What a list verified before it changed stays verified on the
/// page all the while, however the passes are cut and planned.
#[test]
fn a_pass_reads_games_without_an_answer_before_results_to_check_again() {
    use std::sync::atomic::AtomicUsize;
    let verified = |f: &Fixture| {
        let registry = f.registry();
        let counts =
            crate::dat::collection_counts::collection_counts(&f.db, inputs_for(&registry, f))
                .unwrap();
        assert!(counts.is_consistent(), "{counts:?}");
        (counts.verified, counts.verified_by_older)
    };
    for keep_the_plan in [true, false] {
        let f = world();
        pass(&f, limits(100, 2));
        assert_eq!(verified(&f), (4, 0));
        // The only list of the system changes: game 11 was not in it, and the
        // other four were verified by it. Game 14 was never checked.
        f.write_games_dat(4, "v2");
        f.add(14, "late.tap", Some(&body(3)), Some("ZX Spectrum"));
        f.sized();
        assert_eq!(verified(&f), (4, 4));
        assert_eq!(f.statuses()[&11], Status::CatalogueChanged);

        let lookups = AtomicUsize::new(0);
        let mut plans = None;
        let mut next = |limit: usize| {
            if !keep_the_plan {
                plans = None;
            }
            pass_reusing(&f, limits(limit, 1), &|| false, &mut plans, &lookups)
        };
        let first = next(1);
        assert_eq!(first.first_match.as_ref().unwrap().verified, 1);
        assert!(first.recheck.is_none(), "{first:#?}");
        assert_eq!(first.left_for_later, 5, "game 11 and the four");
        assert!(rows(&f).contains_key(&14));
        assert_eq!(f.statuses()[&11], Status::CatalogueChanged);
        assert_eq!(verified(&f), (5, 4));

        // Every game has an answer now: the result to check again comes, and
        // after it one of those the old list verified.
        let second = next(2);
        assert_eq!(second.recheck.as_ref().unwrap().no_match, 1);
        assert_eq!(second.first_match.as_ref().unwrap().verified, 1);
        assert_eq!(f.statuses()[&11], Status::Current);
        assert_eq!(verified(&f), (5, 3));
        let mut passes = 0;
        while next(2).more_to_do() {
            assert_eq!(verified(&f).0, 5);
            passes += 1;
            assert!(passes < 10, "the passes never finish");
        }
        assert_eq!(verified(&f), (5, 0));
    }
}

#[test]
fn a_stop_during_a_set_keeps_finished_sets_and_leaves_no_part_of_that_set() {
    give_sets_up_at_once();
    let f = Fixture::legacy_library(6);
    let legacy: BTreeMap<i64, serde_json::Value> = (1..=6).map(|id| (id, f.facts(id))).collect();
    let cancel = AtomicBool::new(false);
    let sets = std::cell::Cell::new(0);
    let report = pass_with(&f, limits(100, 2), &cancel, &|| Ok(()), &|| false, &|p| {
        match p {
            AutoPassProgress::Run(ReauditProgress::SetStarted { .. }) => {
                sets.set(sets.get() + 1);
            }
            // Stop while the second set is being read.
            AutoPassProgress::Run(ReauditProgress::Audit(_)) if sets.get() == 2 => {
                cancel.store(true, Ordering::Relaxed);
            }
            _ => {}
        }
    });
    assert_eq!(report.held, Some(AutoPassHeld::Cancelled));
    assert!(!report.more_to_do());
    let run = report.recheck.as_ref().unwrap();
    assert_eq!((run.sets_saved, run.verified), (1, 2), "{run:#?}");
    let statuses = f.statuses();
    let current: Vec<i64> = statuses
        .iter()
        .filter(|(_, s)| **s == Status::Current)
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(current.len(), 2, "{statuses:?}");
    // Every other row is exactly the legacy row it was: nothing half saved.
    for (id, facts) in &legacy {
        if !current.contains(id) {
            assert_eq!(&f.facts(*id), facts, "game {id}");
            assert_eq!(statuses[id], Status::MissingProof);
        }
    }
    // The next pass finishes the rest.
    let rest = pass(&f, limits(100, 2));
    assert_eq!(rest.recheck.as_ref().unwrap().verified, 4);
    assert!(f.statuses().values().all(|s| *s == Status::Current));
}

#[test]
fn a_check_someone_asks_for_waits_for_the_background_pass_to_yield_instead_of_failing() {
    let f = Fixture::legacy_library(12);
    let (started, set_started) = std::sync::mpsc::channel();
    let report = std::thread::scope(|scope| {
        let background = scope.spawn(|| {
            pass_with(
                &f,
                limits(100, 1),
                &AtomicBool::new(false),
                &|| Ok(()),
                &|| false,
                &|p| {
                    if let AutoPassProgress::Run(ReauditProgress::SetSaved { .. }) = p {
                        let _ = started.send(());
                        // Slow enough that the pass is still running below.
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                },
            )
        });
        set_started.recv().unwrap();
        // The person's own re-check of everything left: not refused.
        let foreground = f.reaudit(4);
        assert!(foreground.stopped.is_none(), "{foreground:#?}");
        (background.join().unwrap(), foreground)
    });
    let (background, foreground) = report;
    assert_eq!(background.held, Some(AutoPassHeld::Busy), "{background:#?}");
    let by_background = background.recheck.as_ref().unwrap().verified;
    assert!((1..12).contains(&by_background));
    // The person's plan was made while the pass ran, so it may hold a game
    // the pass finished meanwhile; that one is simply read again.
    assert!(by_background + foreground.verified >= 12);
    assert!(f.statuses().values().all(|s| *s == Status::Current));
}

fn backups_beside(f: &Fixture) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(f.dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains(".before-auto-identify-") && n.contains(".backup"))
        })
        .collect();
    found.sort();
    found
}

fn sha256_of(path: &Path) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(std::fs::read(path).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn the_first_pass_that_saves_takes_one_verified_backup_first_and_later_passes_take_none() {
    let f = world();
    // Nothing to do: no backup.
    let idle = Fixture::new();
    let nothing = pass(&idle, limits(100, 2));
    assert_eq!((nothing.read(), nothing.backup_taken.is_some()), (0, false));
    assert!(backups_beside(&idle).is_empty());

    let library_before = rows(&f);
    let first = pass(&f, limits(2, 1));
    let backup = first
        .backup_taken
        .clone()
        .expect("a backup before the first save");
    assert_eq!(backups_beside(&f), vec![backup.backup_path.clone()]);
    // The copy is verified, matches its record and is a library at the same
    // schema holding the rows as they were before anything was saved.
    assert_eq!(sha256_of(&backup.backup_path), backup.sha256);
    assert_eq!(recorded_first_run_backup(&f.db), Some(backup.clone()));
    let conn = rusqlite::Connection::open_with_flags(
        &backup.backup_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let saved_then: i64 = conn
        .query_row("SELECT COUNT(*) FROM library_dat_identities", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        saved_then as usize,
        library_before.values().map(Vec::len).sum::<usize>()
    );
    // Later passes (more work left) take no further backup.
    while pass(&f, limits(2, 1)).more_to_do() {}
    assert_eq!(backups_beside(&f).len(), 1);

    // A backup the person removed is taken again before the next save.
    std::fs::remove_file(&backup.backup_path).unwrap();
    f.add(20, "later.tap", Some(&body(2)), Some("ZX Spectrum"));
    let again = pass(&f, limits(100, 2));
    assert!(again.backup_taken.is_some());
    assert_eq!(backups_beside(&f).len(), 1);
}

#[test]
fn a_backup_that_cannot_be_made_holds_the_pass_before_anything_is_read_or_saved() {
    let f = world();
    let before = rows(&f);
    let read = AtomicBool::new(false);
    let report = pass_backing_up(
        &f,
        limits(100, 2),
        &AtomicBool::new(false),
        &|| Ok(()),
        &|| false,
        &|_| read.store(true, Ordering::Relaxed),
        &|_| {
            Err(crate::ArchiveFsError::Database(
                "not enough free space".into(),
            ))
        },
    );
    match &report.held {
        Some(AutoPassHeld::Backup(why)) => assert!(why.contains("not enough free space")),
        other => panic!("{other:?}"),
    }
    assert!(!read.load(Ordering::Relaxed), "nothing was read");
    assert!(report.recheck.is_none() && report.first_match.is_none());
    assert!(!report.more_to_do());
    assert_eq!(rows(&f), before);
    assert_eq!(recorded_first_run_backup(&f.db), None);
    // Once a backup can be made, the next pass goes ahead.
    let next = pass(&f, limits(100, 2));
    assert!(
        next.backup_taken.is_some() && next.verified() == 4,
        "{next:#?}"
    );
}

/// Every row of `table` (or of `table`'s `columns`), as text, in a stable
/// order.
fn table_dump(f: &Fixture, table: &str) -> Vec<String> {
    table_columns(f, table, "*")
}

fn table_columns(f: &Fixture, table: &str, columns: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    let mut statement = conn
        .prepare(&format!("SELECT {columns} FROM {table} ORDER BY rowid"))
        .unwrap();
    let columns = statement.column_count();
    statement
        .query_map([], |row| {
            Ok((0..columns)
                .map(|i| match row.get::<_, rusqlite::types::Value>(i).unwrap() {
                    rusqlite::types::Value::Text(text) => text,
                    other => format!("{other:?}"),
                })
                .collect::<Vec<_>>()
                .join("|"))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn game_files(f: &Fixture) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
    std::fs::read_dir(&f.root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| {
            let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
            (path.clone(), (std::fs::read(&path).unwrap(), modified))
        })
        .collect()
}

#[test]
fn passes_keep_manual_choices_shared_identity_facts_and_game_files_exactly_as_they_were() {
    let f = world();
    // Every system in this library was chosen by hand ('manual').
    let manual = table_dump(&f, "platform_assignments");
    assert!(
        manual.iter().all(|row| row.contains("manual")),
        "{manual:?}"
    );
    // What names and places each game. The pass may refresh the audit's own
    // cached columns (health, identity report), exactly as a check someone
    // asks for does; those are not choices and not the files.
    const GAME: &str = "id, source_folder_id, relative_path, absolute_path_cached, \
        file_name_cached, archive_kind, display_name, normalized_name, size_bytes, \
        modified_time_unix_seconds, content_hash, archive_hash";
    let games: Vec<Vec<String>> = GAME
        .split(',')
        .map(|column| table_columns(&f, "archives", column.trim()))
        .collect();
    let facts = table_dump(&f, "verified_identity_facts");
    let files = game_files(&f);
    while pass(&f, limits(2, 1)).more_to_do() {}
    assert!(
        rows(&f).values().map(Vec::len).sum::<usize>() > 0,
        "results were saved"
    );
    assert_eq!(table_dump(&f, "platform_assignments"), manual);
    for (column, before) in GAME.split(',').zip(&games) {
        let column = column.trim();
        let after = table_columns(&f, "archives", column);
        if column == "size_bytes" {
            // A size the library did not know may be filled with the size the
            // check measured; a known size never changes.
            let paths = table_columns(&f, "archives", "CAST(absolute_path_cached AS TEXT)");
            for ((was, now), path) in before.iter().zip(&after).zip(&paths) {
                if was == "Null" {
                    let real = std::fs::metadata(path).map(|m| m.len()).ok();
                    assert!(
                        now == "Null"
                            || Some(now.as_str())
                                == real.map(|n| format!("Integer({n})")).as_deref(),
                        "{path}: {now}"
                    );
                } else {
                    assert_eq!(now, was, "{path}");
                }
            }
            continue;
        }
        assert_eq!(&after, before, "archives.{column}");
    }
    assert_eq!(table_dump(&f, "verified_identity_facts"), facts);
    assert_eq!(game_files(&f), files);
}

/// Backs up for real and counts how many copies were asked for.
fn counting(
    count: &std::cell::Cell<usize>,
) -> impl Fn(&Path) -> crate::Result<crate::VerifiedLibraryBackup> + '_ {
    move |path| {
        count.set(count.get() + 1);
        real_backup(path)
    }
}

fn pass_counting(
    f: &Fixture,
    cancel: &AtomicBool,
    progress: &dyn Fn(AutoPassProgress),
    count: &std::cell::Cell<usize>,
) -> AutoPassReport {
    pass_backing_up(
        f,
        limits(100, 2),
        cancel,
        &|| Ok(()),
        &|| false,
        progress,
        &counting(count),
    )
}

#[test]
fn a_first_pass_stopped_after_its_backup_is_not_backed_up_again_when_it_restarts() {
    give_sets_up_at_once();
    let f = Fixture::legacy_library(6);
    let made = std::cell::Cell::new(0);
    let cancel = AtomicBool::new(false);
    let sets = std::cell::Cell::new(0);
    // Stopped (the person quit, other work began) during its second set.
    let first = pass_counting(
        &f,
        &cancel,
        &|p| match p {
            AutoPassProgress::Run(ReauditProgress::SetStarted { .. }) => sets.set(sets.get() + 1),
            AutoPassProgress::Run(ReauditProgress::Audit(_)) if sets.get() == 2 => {
                cancel.store(true, Ordering::Relaxed)
            }
            _ => {}
        },
        &made,
    );
    assert_eq!(first.held, Some(AutoPassHeld::Cancelled));
    let backup = first
        .backup_taken
        .clone()
        .expect("backed up before its first set");
    // A restart (a fresh pass, as after reopening EmuWiz) and every pass
    // after it use that backup; none takes another.
    let restarted = pass_counting(&f, &AtomicBool::new(false), &|_| {}, &made);
    assert!(restarted.backup_taken.is_none() && restarted.verified() == 4);
    f.add(30, "new.tap", Some(&body(2)), Some("ZX Spectrum"));
    let later = pass_counting(&f, &AtomicBool::new(false), &|_| {}, &made);
    assert!(later.backup_taken.is_none(), "{later:#?}");
    assert_eq!(made.get(), 1);
    assert_eq!(backups_beside(&f), vec![backup.backup_path.clone()]);
    assert_eq!(recorded_first_run_backup(&f.db), Some(backup));
}

#[test]
fn a_backup_that_was_never_recorded_is_kept_but_never_counts_and_nothing_is_saved_without_one() {
    // As if EmuWiz stopped between making the copy and recording it.
    let f = Fixture::legacy_library(2);
    let stray = real_backup(&f.db).unwrap();
    let legacy: Vec<serde_json::Value> = (1..=2).map(|id| f.facts(id)).collect();
    // A record that is unreadable, or names a copy that is gone or changed
    // size, does not count either.
    let record = {
        let mut name = f.db.as_os_str().to_os_string();
        name.push(".auto-identify-backup.json");
        PathBuf::from(name)
    };
    for bad in [
        b"not json".to_vec(),
        serde_json::to_vec(&crate::VerifiedLibraryBackup {
            size_bytes: stray.size_bytes + 1,
            ..stray.clone()
        })
        .unwrap(),
        serde_json::to_vec(&crate::VerifiedLibraryBackup {
            backup_path: f.dir.path().join("gone.backup"),
            ..stray.clone()
        })
        .unwrap(),
    ] {
        std::fs::write(&record, bad).unwrap();
        assert_eq!(recorded_first_run_backup(&f.db), None);
    }
    // A pass whose backup fails saves nothing, whatever is lying around.
    let failed = pass_backing_up(
        &f,
        limits(100, 2),
        &AtomicBool::new(false),
        &|| Ok(()),
        &|| false,
        &|_| {},
        &|_| Err(crate::ArchiveFsError::Database("disk full".into())),
    );
    assert!(matches!(failed.held, Some(AutoPassHeld::Backup(_))));
    assert_eq!((1..=2).map(|id| f.facts(id)).collect::<Vec<_>>(), legacy);
    // The next pass takes its own recorded backup before saving; the stray
    // copy is kept (EmuWiz never deletes a backup): one extra at most.
    let made = std::cell::Cell::new(0);
    let next = pass_counting(&f, &AtomicBool::new(false), &|_| {}, &made);
    let own = next.backup_taken.clone().unwrap();
    assert_ne!(own.backup_path, stray.backup_path);
    assert_eq!((made.get(), next.verified()), (1, 2));
    assert_eq!(backups_beside(&f).len(), 2);
}

#[test]
fn a_record_that_cannot_be_written_makes_no_copy_on_any_retry() {
    let f = Fixture::legacy_library(2);
    let legacy: Vec<serde_json::Value> = (1..=2).map(|id| f.facts(id)).collect();
    // The record's place is blocked (a folder in the way).
    let mut claim = f.db.as_os_str().to_os_string();
    claim.push(".auto-identify-backup.json.new");
    std::fs::create_dir(PathBuf::from(claim)).unwrap();
    let made = std::cell::Cell::new(0);
    for _ in 0..3 {
        let report = pass_counting(&f, &AtomicBool::new(false), &|_| {}, &made);
        match &report.held {
            Some(AutoPassHeld::Backup(why)) => assert!(why.contains("none was made"), "{why}"),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(made.get(), 0);
    assert!(backups_beside(&f).is_empty());
    assert_eq!((1..=2).map(|id| f.facts(id)).collect::<Vec<_>>(), legacy);
}

#[test]
fn while_another_emuwiz_takes_the_backup_this_one_waits_and_takes_none() {
    use std::os::unix::io::AsRawFd as _;
    let f = Fixture::legacy_library(2);
    let mut lock = f.db.as_os_str().to_os_string();
    lock.push(".auto-identify-backup.lock");
    let other = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(PathBuf::from(lock))
        .unwrap();
    // SAFETY: flock on a descriptor the test owns.
    assert_eq!(unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX) }, 0);
    let made = std::cell::Cell::new(0);
    let waiting = pass_counting(&f, &AtomicBool::new(false), &|_| {}, &made);
    assert_eq!(waiting.held, Some(AutoPassHeld::Busy));
    assert_eq!((made.get(), waiting.saved()), (0, 0));
    drop(other);
    let after = pass_counting(&f, &AtomicBool::new(false), &|_| {}, &made);
    assert_eq!((made.get(), after.verified()), (1, 2));
}

/// A definitive answer (the catalogues disagree) for an unchanged file and
/// unchanged catalogue bytes is not read again automatically; a failure that
/// can pass waits a day; new catalogue bytes or a changed file are a new
/// question.
#[test]
fn automatic_passes_skip_definitive_answers_and_wait_a_day_after_failures_that_can_pass() {
    let f = world();
    let sha = f.spectrum_sha();
    f.tried_before_because(
        10,
        &sha,
        "Catalogues of the system name it differently: A says x; B says y (names noted)",
    );
    f.tried_before_because(11, &sha, "Could not read content: input/output error");
    let report = pass(&f, limits(100, 2));
    assert_eq!(report.held, None);
    assert_eq!(
        (report.settled_before, report.retry_later),
        (1, 1),
        "{report:#?}"
    );
    let saved = rows(&f);
    assert!(
        !saved.contains_key(&10) && !saved.contains_key(&11),
        "{saved:#?}"
    );
    assert!(!report.more_to_do());

    // A disagreement saved under the old rule (before exact hashes settled
    // names) is read once more.
    let old = world();
    old.tried_before_because(10, &old.spectrum_sha(), "The catalogues disagree: A says x");
    let again = pass(&old, limits(100, 2));
    assert_eq!(again.settled_before, 0, "{again:#?}");

    // New catalogue bytes: the earlier answers no longer apply.
    let g = world();
    let other = "0".repeat(64);
    g.tried_before_because(
        10,
        &other,
        "Catalogues of the system name it differently: A says x; B says y (names noted)",
    );
    g.tried_before_because(11, &other, "Could not read content: input/output error");
    let fresh = pass(&g, limits(100, 2));
    assert_eq!((fresh.settled_before, fresh.retry_later), (0, 0));
    let saved = rows(&g);
    assert!(
        saved.contains_key(&10) && saved.contains_key(&11),
        "{fresh:#?}"
    );

    // The file changed after the check: read again.
    let h = world();
    h.tried_before_because(
        10,
        &h.spectrum_sha(),
        "Catalogues of the system name it differently: A says x (names noted)",
    );
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    let path = h.root.join("new.tap");
    let content = std::fs::read(&path).unwrap();
    std::fs::write(&path, content).unwrap();
    let changed = pass(&h, limits(100, 2));
    assert_eq!(changed.settled_before, 0, "{changed:#?}");
    assert!(rows(&h).contains_key(&10));
}

/// The rules themselves: what counts as definitive, and the day's wait.
#[test]
fn an_earlier_attempt_is_settled_only_for_definitive_answers_and_retried_after_a_day() {
    use crate::dat::reaudit::{PriorAttempt, TEMPORARY_FAILURE_RETRY_AFTER_SECS, prior_attempt};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.bin");
    std::fs::write(&path, b"x").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    let now = crate::retroachievements::now_unix_seconds();
    let note = |reason: &str| crate::database::DatRecheckAttempt {
        archive_id: 1,
        dat_source_id: "s".into(),
        path: path.clone(),
        attempted_at: crate::format_unix_timestamp_utc(now),
        reason: reason.into(),
        catalogue_sha256: Some("aa".into()),
    };
    let at =
        |reason: &str, sha: Option<&str>, when: i64| prior_attempt(&note(reason), sha, &path, when);
    for definitive in [
        "Catalogues of the system name it differently: A says x; B says y (names noted)",
        "Synthetic TOSEC lists it more than once, or only in part",
        "Only a CRC match; not verified",
        "No catalogue of the system could give a definitive result for it",
        crate::dat::library_verification::NO_DEFINITIVE_RESULT,
    ] {
        assert_eq!(
            at(definitive, Some("aa"), now),
            Some(PriorAttempt::Settled),
            "{definitive}"
        );
        // Without the current digest nothing is settled: it only waits.
        assert_eq!(at(definitive, None, now), Some(PriorAttempt::RetryLater));
    }
    for passing in [
        "Could not read content: input/output error",
        "The file changed while it was being checked",
        "Library location changed since this check was planned",
        "a reason no one has seen before",
    ] {
        assert_eq!(
            at(passing, Some("aa"), now),
            Some(PriorAttempt::RetryLater),
            "{passing}"
        );
        assert_eq!(
            at(
                passing,
                Some("aa"),
                now + TEMPORARY_FAILURE_RETRY_AFTER_SECS
            ),
            Some(PriorAttempt::RetryDue),
            "{passing}"
        );
    }
    assert_eq!(
        at("Only a CRC match; not verified", Some("bb"), now),
        None,
        "other bytes"
    );
    // A file that changes after the check makes the note not apply.
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    std::fs::write(&path, b"y").unwrap();
    assert_eq!(
        at("Only a CRC match; not verified", Some("aa"), now),
        None,
        "file changed"
    );
}

/// Another pass is asked for straight away only after a pass that saved
/// something; a pass that saved nothing would be followed by the same reads.
#[test]
fn a_pass_that_saved_nothing_never_asks_for_another_straight_away() {
    let unsaved = AutoPassReport {
        recheck: Some(ReauditReport {
            planned: 5,
            ..Default::default()
        }),
        left_for_later: 1_000,
        ..Default::default()
    };
    assert!(!unsaved.more_to_do());
    let saved = AutoPassReport {
        recheck: Some(ReauditReport {
            planned: 5,
            verified: 5,
            saved: 5,
            ..Default::default()
        }),
        ..unsaved
    };
    assert!(saved.more_to_do());
}

#[test]
fn a_pause_while_getting_ready_stops_there_and_resume_does_the_whole_work() {
    let f = world();
    f.sized();
    let before = rows(&f);
    let registry = f.registry();
    let inputs = inputs_for(&registry, &f);
    let configured = crate::dat::configured_catalogues::configured_catalogues(inputs);
    let cancel = AtomicBool::new(false);
    let systems_read = std::cell::Cell::new(0);
    let backups = std::cell::Cell::new(0);
    let report = run_background_pass(
        &f.db,
        &AutoPassInputs {
            configured: &configured,
            for_platform: &|platform| {
                // The person presses Pause while the first system is read.
                systems_read.set(systems_read.get() + 1);
                cancel.store(true, Ordering::Relaxed);
                crate::dat::catalogue_selection::resolve_catalogue_for_platform(platform, inputs)
            },
            resolve: &|id| {
                crate::dat::configured_catalogues::resolve_configured_catalogue(id, inputs)
            },
            trusted: &TrustedRoots::none(),
            gate: &|| Ok(()),
            make_backup: &|path| {
                backups.set(backups.get() + 1);
                real_backup(path)
            },
            busy: &|| false,
            include_remote: false,
            include_local_archives: true,
            planning_stop: None,
        },
        limits(100, 100),
        &cancel,
        &|_| {},
    )
    .unwrap();
    assert_eq!(report.held, Some(AutoPassHeld::Cancelled));
    assert_eq!(systems_read.get(), 1, "no other system is read after Pause");
    assert_eq!(backups.get(), 0, "nor is the library copied");
    assert_eq!(report.read(), 0);
    assert_eq!(rows(&f), before);
    let resumed = pass(&f, limits(100, 100));
    assert_eq!(resumed.held, None);
    assert!(resumed.backup_taken.is_some());
    assert!(rows(&f).contains_key(&10));
}

#[test]
fn a_pause_during_the_backup_leaves_no_partial_copy_and_resume_takes_a_whole_one() {
    let f = world();
    let before = rows(&f);
    let cancel = AtomicBool::new(false);
    let report = pass_backing_up(
        &f,
        limits(100, 100),
        &cancel,
        &|| Ok(()),
        &|| false,
        &|_| {},
        &|path| {
            cancel.store(true, Ordering::Relaxed);
            crate::create_verified_library_backup_unless_stopped(
                path,
                FIRST_RUN_BACKUP_PURPOSE,
                &cancel,
            )
        },
    );
    assert_eq!(report.held, Some(AutoPassHeld::Cancelled));
    assert_eq!(rows(&f), before);
    assert!(recorded_first_run_backup(&f.db).is_none());
    let copies: Vec<_> = std::fs::read_dir(f.db.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains(".backup") && !name.ends_with(".lock"))
        .collect();
    assert_eq!(copies, Vec::<String>::new());
    let resumed = pass(&f, limits(100, 100));
    assert!(resumed.backup_taken.is_some());
    assert!(recorded_first_run_backup(&f.db).is_some());
}

// What a check of one game (the button on its page) that settles nothing means
// for the background check.
impl Fixture {
    /// The Spectrum catalogue with one entry that states no checksum, so "no
    /// entry fits" is no certain answer for a tape, and with `also` listed.
    fn write_unsure_dat(&self, version: &str, also: Option<&[u8]>) {
        self.write_games_dat(3, version);
        let mut entries =
            String::from("<game name=\"Unsure\"><rom name=\"Unsure.tap\" size=\"9\"/></game>");
        if let Some(content) = also {
            let sha1: String = Sha1::digest(content)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            entries.push_str(&format!(
                "<game name=\"Also\"><rom name=\"Also.tap\" size=\"{}\" sha1=\"{sha1}\"/></game>",
                content.len()
            ));
        }
        let xml = std::fs::read_to_string(&self.dat).unwrap();
        std::fs::write(
            &self.dat,
            xml.replace("</datafile>", &format!("{entries}</datafile>")),
        )
        .unwrap();
    }

    fn check_one(&self, id: i64, name: &str) -> VerificationTotals {
        self.sized();
        self.game_preview(id, name)
            .unwrap()
            .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
            .unwrap()
    }

    fn checked_without_result(&self, id: i64, name: &str) -> Option<bool> {
        let database = Database::open_read_only(&self.db).unwrap();
        crate::dat::reaudit::checked_without_result(&database, id, &self.root.join(name))
            .unwrap()
            .map(|last| last.settled)
    }
}

impl Fixture {
    /// The same question as `checked_without_result`, answered from the index
    /// a whole page reads once.
    fn indexed(&self, id: i64, name: &str) -> Option<bool> {
        let database = Database::open_read_only(&self.db).unwrap();
        crate::dat::reaudit::CheckedWithoutResultIndex::load(&database)
            .unwrap()
            .get(id, &self.root.join(name))
            .map(|last| last.settled)
    }
}

#[test]
fn a_one_game_check_that_settles_nothing_holds_only_for_this_file_and_catalogue() {
    let unsure = || {
        let f = world();
        f.write_unsure_dat("v2", None);
        let totals = f.check_one(11, "unknown.tap");
        assert_eq!((totals.saved, totals.unchecked.len()), (0, 1), "{totals:?}");
        assert_eq!(f.checked_without_result(11, "unknown.tap"), Some(true));
        assert_eq!(
            f.indexed(11, "unknown.tap"),
            Some(true),
            "the page's index agrees"
        );
        f
    };
    let f = unsure();
    let same = pass(&f, limits(100, 2));
    assert_eq!(same.settled_before, 1, "{same:#?}");
    assert!(!rows(&f).contains_key(&11));

    // The catalogue changed, and lists it now.
    f.write_unsure_dat("v3", Some(b"in no catalogue"));
    let changed = pass(&f, limits(100, 2));
    assert_eq!(changed.settled_before, 0, "{changed:#?}");
    assert!(rows(&f).contains_key(&11), "{changed:#?}");

    // The file changed.
    let g = unsure();
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    std::fs::write(g.root.join("unknown.tap"), body(1)).unwrap();
    assert_eq!(g.checked_without_result(11, "unknown.tap"), None);
    assert_eq!(g.indexed(11, "unknown.tap"), None, "and so does its index");
    let changed = pass(&g, limits(100, 2));
    assert_eq!(changed.settled_before, 0, "{changed:#?}");
    assert!(rows(&g).contains_key(&11), "{changed:#?}");
}

/// "Checked, and no catalogue could settle it" is about the catalogues the
/// system had then. When the system's checks now use something else (a list
/// was added, so a set replaced the one list), the page must not repeat it.
#[test]
fn a_settled_note_made_against_other_catalogues_is_not_repeated() {
    let f = world();
    f.write_unsure_dat("v2", None);
    let totals = f.check_one(11, "unknown.tap");
    assert_eq!(totals.saved, 0, "{totals:?}");
    let database = Database::open_read_only(&f.db).unwrap();
    let index = crate::dat::reaudit::CheckedWithoutResultIndex::load(&database).unwrap();
    let path = f.root.join("unknown.tap");
    let key = database
        .dat_recheck_attempts()
        .unwrap()
        .into_iter()
        .find(|note| note.archive_id == 11)
        .unwrap()
        .dat_source_id;
    let ask = |current: Option<(String, String)>| {
        index
            .get_now(11, &path, "ZX Spectrum", &mut |_| current.clone())
            .map(|found| found.settled)
    };
    assert_eq!(ask(None), Some(true), "unknown: the note stays as it was");
    assert_eq!(ask(Some((key.clone(), "x".into()))), Some(true));
    let set = crate::dat::reaudit::catalogue_set_key("ZX Spectrum");
    assert_eq!(ask(Some((set, "y".into()))), None, "another choice now");
}

#[test]
fn a_one_game_check_with_one_catalogue_leaves_the_others_to_the_background_check() {
    let f = world();
    // An entry without a checksum in this one, so it cannot say "no" for sure.
    f.registry();
    let listed = std::fs::read_to_string(f.dir.path().join("gb-one.dat")).unwrap();
    let unsure = f.dir.path().join("gb-one-unsure.dat");
    std::fs::write(
        &unsure,
        listed.replace(
            "</datafile>",
            "<game name=\"Unsure\"><rom name=\"unsure.gb\" size=\"9\"/></game></datafile>",
        ),
    )
    .unwrap();
    let mut registry = DatSourceRegistry::default();
    registry
        .add(DatSourceEntry::new(
            "gb-one".into(),
            "gb-one".into(),
            unsure,
            DatSourceKind::File,
        ))
        .unwrap();
    f.sized();
    let totals = preview_game_verification(
        resolve_catalogue(&CatalogueRef::local("gb-one"), inputs_for(&registry, &f)).unwrap(),
        f.db.clone(),
        "Game Boy".into(),
        13,
        f.root.join("game.gb"),
    )
    .unwrap()
    .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
    .unwrap();
    assert_eq!((totals.saved, totals.unchecked.len()), (0, 1), "{totals:?}");
    let notes = f.notes();
    assert_eq!(notes.len(), 1);
    assert_eq!(
        (notes[0].archive_id, &*notes[0].dat_source_id),
        (13, "gb-one")
    );

    // Set by hand: the saved note gets the fingerprint of the installed
    // "gb-one", as if the check had used that very file. Otherwise the pass
    // could read the game again only because the catalogue looks changed.
    let digest = sha256_of(&f.dir.path().join("gb-one.dat"));
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute(
            "UPDATE dat_recheck_attempts SET catalogue_sha256 = ?1",
            [digest],
        )
        .unwrap();

    let report = pass(&f, limits(100, 2));
    assert_eq!(
        (report.settled_before, report.retry_later),
        (0, 0),
        "{report:#?}"
    );
    // 10, 11 and 13 are read, the last against both of its catalogues.
    let first = report.first_match.as_ref().unwrap();
    assert_eq!(first.planned, 3, "{report:#?}");
}

#[test]
fn a_cancelled_or_unreadable_one_game_check_is_no_answer_and_holds_nothing_back() {
    let f = world();
    f.sized();
    let cancel = AtomicBool::new(false);
    let cancelled =
        f.game_preview(11, "unknown.tap")
            .unwrap()
            .execute(&TrustedRoots::none(), &cancel, &|_| {
                cancel.store(true, Ordering::Relaxed)
            });
    assert!(cancelled.is_err(), "{cancelled:?}");
    assert!(f.notes().is_empty());
    assert_eq!(f.checked_without_result(11, "unknown.tap"), None);

    // A ZIP whose content does not agree with its own checksum.
    f.add(20, "broken.zip", Some(b"placeholder"), Some("ZX Spectrum"));
    f.zip_stored("broken.zip", "game.tap", b"broken tape");
    let path = f.root.join("broken.zip");
    let mut bytes = std::fs::read(&path).unwrap();
    let at = bytes
        .windows(11)
        .position(|window| window == b"broken tape")
        .unwrap();
    bytes[at] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    let totals = f.check_one(20, "broken.zip");
    let answers = (totals.verified, totals.no_match, totals.ambiguous);
    assert_eq!((answers, totals.errors), ((0, 0, 0), 1), "{totals:?}");
    assert!(f.notes().is_empty(), "{:?}", f.notes());
    assert_eq!(f.checked_without_result(20, "broken.zip"), None);

    let report = pass(&f, limits(100, 2));
    assert_eq!(
        (report.settled_before, report.retry_later),
        (0, 0),
        "{report:#?}"
    );
}

/// The drive goes away in the middle of the read but still answers for the
/// file's size and date.
#[test]
fn a_zip_not_read_because_its_drive_went_away_is_never_settled() {
    let f = world();
    f.add(20, "broken.zip", Some(b"placeholder"), Some("ZX Spectrum"));
    f.zip_stored("broken.zip", "game.tap", b"broken tape");
    let path = f.root.join("broken.zip");
    let mut bytes = std::fs::read(&path).unwrap();
    let at = bytes
        .windows(11)
        .position(|window| window == b"broken tape")
        .unwrap();
    bytes[at] ^= 1;
    std::fs::write(&path, bytes).unwrap();

    STORAGE_AWAY.with(|away| away.set(true));
    let totals = f.check_one(20, "broken.zip");
    STORAGE_AWAY.with(|away| away.set(false));
    assert_eq!((totals.saved, totals.errors), (0, 1), "{totals:?}");
    assert!(
        totals.unchecked[0].reason.contains("stopped answering"),
        "{totals:?}"
    );
    assert!(!rows(&f).contains_key(&20));
    assert!(f.notes().is_empty(), "{:?}", f.notes());

    // So the background check reads it. The drive is back and the ZIP itself
    // is damaged: that is saved, and read again only when the file changes.
    let first = pass(&f, limits(100, 2));
    assert!(rows(&f).contains_key(&20), "{first:#?}");
    let read_again = || {
        let plan = f.plan();
        let mut items = plan.groups.iter().flat_map(|group| &group.items);
        items.any(|item| item.archive_id == 20)
    };
    assert!(!read_again());
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    std::fs::write(&path, body(1)).unwrap();
    f.sized();
    assert!(read_again());
}

/// A game that every list was asked about is not to be checked again until its
/// file or one of the lists changes.
#[test]
fn a_game_in_no_list_is_answered_until_its_file_or_a_list_changes() {
    let f = world();
    f.add(14, "other.gb", Some(b"in neither list"), Some("Game Boy"));
    f.sized();
    let answered_with = |registry: &DatSourceRegistry, id: i64| {
        let database = Database::open_read_only(&f.db).unwrap();
        let games = database.load_archives().unwrap();
        let game = games.iter().find(|game| game.id == id).unwrap();
        crate::dat::reaudit::answered_before(&database, inputs_for(registry, &f), game).unwrap()
    };
    let before = f.registry();
    let unasked = (answered_with(&before, 11), answered_with(&before, 14));
    assert_eq!(unasked, (None, None), "never checked");

    let report = pass(&f, limits(100, 2));
    // The pass wrote the Game Boy lists anew: this is how they are now.
    let mut registry = f.registry();
    let answered = |id: i64| answered_with(&registry, id);
    let one = answered(11).expect("the only list does not have it");
    assert_eq!((one.lists, one.undecided), (1, None));
    assert_eq!(one.only_list.as_deref(), Some("Synthetic TOSEC"));
    let both =
        answered(14).unwrap_or_else(|| panic!("neither list has it: {report:#?} {:?}", f.notes()));
    assert_eq!(
        (both.lists, both.only_list, both.undecided),
        (2, None, None)
    );
    assert_eq!(answered(10), None, "a verified game");
    assert_eq!(answered(12), None, "a game without a system");
    // The same for a whole list of games at once.
    let settled = crate::dat::bulk_verify::settled_before(
        &f.db,
        &[10, 11, 12, 14].into(),
        inputs_for(&registry, &f),
        &AtomicBool::new(false),
    )
    .unwrap();
    let none = crate::dat::bulk_verify::GameVerdict::NoMatchInInstalled;
    assert_eq!(settled, [(11, none.clone()), (14, none)].into());

    // One of the two lists is updated: the other system's answer still holds.
    let list = f.dir.path().join("gb-two.dat");
    let text = std::fs::read_to_string(&list).unwrap();
    std::fs::write(&list, text.replace("gb-two", "gb-two, newer")).unwrap();
    assert_eq!(answered(14), None, "a list changed");
    assert!(answered(11).is_some());
    // Nor is the old answer one of the new list once that has been read.
    let mut newer = registry.remove("gb-two").unwrap();
    super::first_matching::validated(&mut newer);
    registry.add(newer).unwrap();
    assert_eq!(answered_with(&registry, 14), None, "a newer list");
    assert!(answered_with(&registry, 11).is_some());
    let answered = |id: i64| answered_with(&registry, id);

    std::thread::sleep(std::time::Duration::from_millis(1_100));
    std::fs::write(f.root.join("unknown.tap"), b"another content").unwrap();
    assert_eq!(answered(11), None, "the file changed");
}

/// A check that left it undecided is an answer too, for the same list only.
#[test]
fn an_undecided_check_is_answered_until_the_list_changes() {
    let f = world();
    f.write_unsure_dat("v2", None);
    f.check_one(11, "unknown.tap");
    let registry = f.registry();
    let answered = || {
        let database = Database::open_read_only(&f.db).unwrap();
        let games = database.load_archives().unwrap();
        let game = games.iter().find(|game| game.id == 11).unwrap();
        crate::dat::reaudit::answered_before(&database, inputs_for(&registry, &f), game).unwrap()
    };
    assert!(answered().is_some_and(|answer| answer.undecided.is_some()));
    f.write_unsure_dat("v3", Some(b"in no catalogue"));
    assert_eq!(answered(), None);
}

/// A CHD's "no definitive result" note from before a catalogue of files could
/// settle it must not keep the disc from being read again; other files and
/// newer notes are untouched.
#[test]
fn an_older_note_about_a_chd_no_longer_settles_it() {
    use crate::dat::reaudit::note_predates_chd_file_rules;
    let chd = std::path::Path::new("/home/user/Games/Orbit.chd");
    let iso = std::path::Path::new("/home/user/Games/Orbit.iso");
    assert!(note_predates_chd_file_rules(chd, "2026-12-26T15:00:00Z"));
    assert!(!note_predates_chd_file_rules(chd, "2026-12-27T08:00:00Z"));
    assert!(!note_predates_chd_file_rules(iso, "2026-12-26T15:00:00Z"));
}

#[test]
fn the_ordinary_pass_reads_in_small_sets_so_a_stop_discards_little() {
    use crate::dat::auto_identify::{BYTES_PER_SET, GAMES_PER_SET};
    let defaults = AutoPassLimits::default().sets;
    assert_eq!(defaults.max_games_per_set, GAMES_PER_SET);
    assert_eq!(defaults.max_bytes_per_set, BYTES_PER_SET);
    let f = Fixture::legacy_library(60);
    let started: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    let report = pass_with(
        &f,
        AutoPassLimits::default(),
        &AtomicBool::new(false),
        &|| Ok(()),
        &|| false,
        &|p| {
            if let AutoPassProgress::Run(ReauditProgress::SetStarted { games, .. }) = p {
                started.lock().unwrap().push(games);
            }
        },
    );
    let sets = started.into_inner().unwrap();
    assert_eq!(sets.iter().sum::<usize>(), 60, "{sets:?}");
    assert!(sets.len() >= 3, "{sets:?}");
    assert!(sets.iter().all(|games| *games <= GAMES_PER_SET), "{sets:?}");
    assert_eq!(report.recheck.as_ref().unwrap().sets_saved, sets.len());
    assert!(f.statuses().values().all(|s| *s == Status::Current));
}

/// A game the catalogues gave a definitive answer for, the file unchanged,
/// whose catalogues changed since (a list added or updated) is counted as
/// "checked before; needs checking again", never as "not checked yet": the
/// owner's window showed whole systems (N64 1,129) flip back to unchecked
/// after a catalogue update. It is still planned, so it is checked again.
#[test]
fn a_checked_game_whose_catalogues_changed_is_not_counted_as_unchecked() {
    use crate::dat::collection_counts::collection_counts_since_change;
    let count = |f: &Fixture| {
        f.sized();
        let registry = f.registry();
        let inputs = inputs_for(&registry, f);
        let (note, outdated) = (f.dir.path().join("note"), f.dir.path().join("outdated"));
        let (counts, _) = collection_counts_since_change(
            &f.db,
            inputs,
            &AtomicBool::new(false),
            &note,
            &outdated,
        )
        .unwrap();
        (counts.all.ready_to_check, counts.all.needs_checking_again)
    };
    let before = count(&world());

    let f = world();
    let other = "0".repeat(64);
    f.tried_before_because(
        10,
        &other,
        "Catalogues of the system name it differently: A says x; B says y (names noted)",
    );
    // A failure that can pass says nothing about the game: it stays as it was.
    f.tried_before_because(11, &other, "Could not read content: input/output error");
    let (ready, again) = count(&f);
    assert_eq!(
        (ready, again),
        (before.0 - 1, before.1 + 1),
        "only the definitive answer moves: {before:?}"
    );
    let registry = f.registry();
    let plan = super::first_matching::plan_with(&f.db, inputs_for(&registry, &f));
    assert!(plan.checked_before_catalogues_changed.contains(&10));
    assert!(!plan.checked_before_catalogues_changed.contains(&11));
    assert!(
        plan.plan
            .groups
            .iter()
            .any(|group| group.items.iter().any(|item| item.archive_id == 10)),
        "it is still checked again"
    );
}

/// A kept plan made with other catalogues is never read: a list added since
/// would be missing from its sets, which could settle what the full set
/// would not. The pass plans again with the catalogues configured now.
#[test]
fn a_kept_plan_made_with_other_catalogues_is_planned_again() {
    use std::sync::atomic::AtomicUsize;
    let f = world();
    let lookups = AtomicUsize::new(0);
    let mut plans = None;
    let first = pass_reusing(&f, limits(1, 1), &|| false, &mut plans, &lookups);
    assert!(first.plan_kept && plans.is_some(), "{first:#?}");
    let planned = lookups.load(Ordering::Relaxed);
    // The same plan, as if made with one catalogue fewer.
    let registry = f.registry();
    let inputs = inputs_for(&registry, &f);
    let mut other = crate::dat::configured_catalogues::configured_catalogues(inputs);
    let one = other.keys().next().unwrap().clone();
    other.remove(&one);
    let never = AtomicBool::new(false);
    let stale = run_background_pass_reusing(
        &f.db,
        &AutoPassInputs {
            configured: &other,
            for_platform: &|platform| {
                lookups.fetch_add(1, Ordering::Relaxed);
                crate::dat::catalogue_selection::resolve_catalogue_for_platform(platform, inputs)
            },
            resolve: &|id| {
                crate::dat::configured_catalogues::resolve_configured_catalogue(id, inputs)
            },
            trusted: &TrustedRoots::none(),
            gate: &|| Ok(()),
            make_backup: &real_backup,
            busy: &|| false,
            include_remote: false,
            include_local_archives: true,
            planning_stop: None,
        },
        limits(1, 1),
        &never,
        &|_| {},
        &mut plans,
    )
    .unwrap();
    assert!(
        lookups.load(Ordering::Relaxed) > planned,
        "planned again: {stale:#?}"
    );
}

/// The run comes back to what fails last, not first: the systems behind it
/// are reached, in this run and after every restart.
#[test]
fn a_system_that_fails_completely_does_not_keep_the_others_from_their_turn() {
    use std::os::unix::ffi::OsStringExt;
    let f = world();
    {
        let conn = rusqlite::Connection::open(&f.db).unwrap();
        for id in 1..=3 {
            let path: Vec<u8> = conn
                .query_row(
                    "SELECT absolute_path_cached FROM archives WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap();
            let path = PathBuf::from(std::ffi::OsString::from_vec(path));
            FAILS.lock().unwrap().push(path);
        }
    }
    let first = pass(&f, limits(100, 2));
    assert_eq!(first.held, None, "{first:#?}");
    assert_eq!(first.recheck.as_ref().unwrap().not_checked.len(), 3);
    assert!(rows(&f).contains_key(&10), "a game behind them");
    for _ in 0..2 {
        let next = pass(&f, limits(100, 2));
        assert_eq!(next.held, None);
        assert!(next.recheck.is_none_or(|r| r.not_checked.is_empty()));
        assert_eq!(next.retry_later, 3);
    }
}

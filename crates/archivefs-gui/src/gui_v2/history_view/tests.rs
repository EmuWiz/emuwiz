//! History & Undo model tests. Synthetic receipts and temp directories only.

use super::*;
use archivefs_core::PersistedArchive;
use archivefs_core::dat::rename_apply::model::ObjectFreshness;

mod scummvm;

pub(in crate::gui_v2) fn identity(size: u64, mtime: i64, ino: u64, dev: u64) -> ObjectIdentity {
    ObjectIdentity {
        size_bytes: size,
        modified_unix: mtime,
        kind: ObjectKind::RegularFile,
        ino,
        dev,
        freshness: None,
    }
}

pub(in crate::gui_v2) fn item(from: &str, to: &str, state: EntryState) -> TransactionEntry {
    TransactionEntry {
        source_path: PathBuf::from(from),
        destination_path: PathBuf::from(to),
        original_basename: file_name(Path::new(from)),
        proposed_basename: file_name(Path::new(to)),
        identity: identity(10, 100, 1, 1),
        operation: TransactionOperation::RenameMove,
        preflight_passed: true,
        preflight_failures: Vec::new(),
        state,
        failure_reason: None,
        applied_at_unix: (state == EntryState::Applied).then_some(1_700_000_000),
        rolled_back_at_unix: None,
        unknown: Default::default(),
    }
}

pub(in crate::gui_v2) fn tx(
    id: &str,
    state: TransactionState,
    entries: Vec<TransactionEntry>,
) -> RenameTransaction {
    RenameTransaction {
        transaction_id: id.into(),
        plan_generation: 1,
        classifier_version: None,
        created_at_unix: 1_700_000_000,
        source_scan_root: "/library".into(),
        state,
        entries,
        created_directories: Vec::new(),
        recovery_resolution: None,
        recovery_resolved_at_unix: None,
        unknown: Default::default(),
    }
}

fn renames(count: usize, state: EntryState) -> Vec<TransactionEntry> {
    (0..count)
        .map(|n| {
            item(
                &format!("/library/old{n}.gba"),
                &format!("/library/New {n}.gba"),
                state,
            )
        })
        .collect()
}

fn entry_of(transaction: &RenameTransaction, source: Source) -> HistoryEntry {
    HistoryEntry::from_transaction(transaction, source, None)
}

fn sources<'a>(org: &'a [RenameTransaction], mame: &'a [RenameTransaction]) -> HistorySources<'a> {
    HistorySources {
        quarantine: &[],
        playing_library: &[],
        organisation: org,
        mame,
        evidence: &[],
    }
}

fn archive(id: i64, title: &str, path: &str, platform: &str) -> PersistedArchive {
    PersistedArchive {
        id,
        source_folder_id: 1,
        relative_path: file_name(Path::new(path)).into(),
        absolute_path: path.into(),
        archive_kind: "direct_game_image".into(),
        display_name: title.into(),
        normalized_name: title.to_lowercase(),
        size_bytes: Some(10),
        modified_time_unix_seconds: Some(1),
        platform: Some(platform.into()),
        platform_source: Some("manual".into()),
        last_known_health: "pending".into(),
        last_seen_at: "2026-09-19".into(),
        last_verified_missing_at: None,
        identity_report: None,
    }
}

// ----------------------------------------------------- summaries and status

#[test]
fn a_completed_operation_gets_a_readable_summary_not_an_id() {
    let transaction = tx(
        "tx-1",
        TransactionState::Applied,
        renames(12, EntryState::Applied),
    );
    let entry = entry_of(&transaction, Source::CanonicalOrganisation);
    assert_eq!(entry.summary, "Renamed 12 files");
    assert_eq!(entry.outcome, Outcome::Completed);
    assert_eq!(entry.outcome.label(), "Completed");
    assert!(
        !entry.summary.contains("tx-1"),
        "the id is not the headline"
    );
    assert_eq!(entry.family, Family::VerificationRename);
    let one = entry_of(
        &tx(
            "tx-2",
            TransactionState::Applied,
            renames(1, EntryState::Applied),
        ),
        Source::CanonicalOrganisation,
    );
    assert_eq!(one.summary, "Renamed 1 file");
}

/// A rename of four games and a save, from a page: `states` in that order.
fn four_games_and_a_save(state: TransactionState, states: [EntryState; 5]) -> HistoryEntry {
    use archivefs_core::dat::rom_organisation::game_rename::{
        APPROVAL_SURFACE_KEY, SAVE_ENTRY_KEY,
    };
    let mut entries = renames(5, EntryState::Planned);
    for (entry, state) in entries.iter_mut().zip(states) {
        entry.state = state;
    }
    entries[0]
        .unknown
        .insert(APPROVAL_SURFACE_KEY.into(), "rename_page".into());
    entries[4]
        .unknown
        .insert(SAVE_ENTRY_KEY.into(), true.into());
    entry_of(&tx("t", state, entries), Source::CanonicalOrganisation)
}

/// CHRONOS 2026-12-28: a refused rename that was settled read "Renamed 4
/// games and 1 save" and "Undone", though no file ever moved.
#[test]
fn a_refused_rename_never_says_renamed_or_undone() {
    use EntryState::{ApplyFailed, Skipped};
    let settled = four_games_and_a_save(TransactionState::RolledBack, [Skipped; 5]);
    assert_eq!(
        settled.summary,
        "Nothing was renamed of the planned 4 games and 1 save (approved on the Rename page)"
    );
    assert_eq!(settled.outcome.label(), "Nothing was changed");
    assert_eq!(organisation_note(&settled), None, "not \"already undone\"");
    let refused = four_games_and_a_save(
        TransactionState::ApplyFailed,
        [ApplyFailed, Skipped, Skipped, Skipped, Skipped],
    );
    assert!(refused.summary.starts_with("Nothing was renamed"));
    assert_eq!(refused.outcome, Outcome::Failed);
}

#[test]
fn a_rename_stopped_part_way_says_how_many_were_renamed() {
    use EntryState::{Applied, RollbackFailed, RolledBack, Skipped};
    let text = "Renamed 2 of 4 games and 0 of 1 save (approved on the Rename page)";
    let stopped = four_games_and_a_save(
        TransactionState::ApplyFailed,
        [Applied, Applied, Skipped, Skipped, Skipped],
    );
    assert_eq!(stopped.summary, text);
    assert_eq!(stopped.outcome.label(), "Stopped partway (2 of 5 done)");
    // Undone: the two are back; it never claims the other two.
    let undone = four_games_and_a_save(
        TransactionState::RolledBack,
        [RolledBack, RolledBack, Skipped, Skipped, Skipped],
    );
    assert_eq!(undone.summary, text);
    assert_eq!(undone.outcome, Outcome::Undone);
    // One is back: of the two that were renamed, not of four.
    let partly = four_games_and_a_save(
        TransactionState::RollbackFailed,
        [RolledBack, RollbackFailed, Skipped, Skipped, Skipped],
    );
    assert_eq!(partly.outcome, Outcome::PartlyPutBack { back: 1, still: 1 });
}

#[test]
fn summaries_follow_the_recorded_operation_not_message_text() {
    let mut mame = tx(
        "m",
        TransactionState::Applied,
        renames(1, EntryState::Applied),
    );
    mame.unknown.insert("mame_parent".into(), "pacman".into());
    assert_eq!(
        entry_of(&mame, Source::MameReconstruction).summary,
        "Rebuilt MAME set pacman"
    );
    assert_eq!(
        entry_of(&mame, Source::MameReconstruction).family,
        Family::Mame
    );
    let library = tx(
        "p",
        TransactionState::Applied,
        renames(3, EntryState::Applied),
    );
    assert_eq!(
        entry_of(&library, Source::PlayingLibrary).summary,
        "Built a Playing Library (3 links)"
    );
    let quarantine = tx(
        "q",
        TransactionState::Applied,
        renames(2, EntryState::Applied),
    );
    let q = entry_of(&quarantine, Source::DuplicateQuarantine);
    assert_eq!(
        q.summary,
        "Moved 2 redundant files to quarantine (no disk space freed yet)"
    );
    assert_eq!(q.family, Family::Repair);
    // A moved (different-folder) rename is "Moved", a same-folder one "Renamed".
    let mut moved = renames(2, EntryState::Applied);
    moved[0].destination_path = PathBuf::from("/elsewhere/New.gba");
    let moved = tx("mv", TransactionState::Applied, moved);
    assert_eq!(
        entry_of(&moved, Source::CanonicalOrganisation).summary,
        "Moved 2 files"
    );
    // Link operations are organisation, not rename.
    let mut linked = renames(1, EntryState::Applied);
    linked[0].operation = TransactionOperation::CreateSymlink {
        expected_target: PathBuf::from("/library/old0.gba"),
        destination_root: PathBuf::from("/links"),
    };
    let linked = entry_of(
        &tx("l", TransactionState::Applied, linked),
        Source::CanonicalOrganisation,
    );
    assert_eq!(linked.family, Family::Organisation);
}

// An Undo that removed some links and kept others is its own state, read
// from the receipt (so the same after a restart), and Undo stays on offer.
#[test]
fn a_partly_undone_link_export_says_so_and_can_be_undone_again() {
    let link = |index: usize, state| {
        let mut entry = item(
            &format!("/library/{index}.gba"),
            &format!("/links/{index}.gba"),
            state,
        );
        entry.operation = TransactionOperation::CreateSymlink {
            expected_target: PathBuf::from(format!("/library/{index}.gba")),
            destination_root: PathBuf::from("/links"),
        };
        entry
    };
    let partly = entry_of(
        &tx(
            "partly",
            TransactionState::Applied,
            vec![
                link(0, EntryState::RolledBack),
                link(1, EntryState::RolledBack),
                link(2, EntryState::Applied),
            ],
        ),
        Source::PlayingLibrary,
    );
    assert_eq!(
        partly.outcome,
        Outcome::PartlyUndone {
            removed: 2,
            kept: 1
        }
    );
    assert_eq!(partly.outcome.label(), "Partly undone (2 removed, 1 kept)");
    assert_eq!(partly.undo, UndoStatus::Available);
    // Nothing undone yet, and everything undone, are the other two states.
    let untouched = entry_of(
        &tx(
            "all",
            TransactionState::Applied,
            vec![link(0, EntryState::Applied), link(1, EntryState::Applied)],
        ),
        Source::PlayingLibrary,
    );
    assert_eq!(untouched.outcome, Outcome::Completed);
    let undone = entry_of(
        &tx(
            "none",
            TransactionState::RolledBack,
            vec![link(0, EntryState::RolledBack)],
        ),
        Source::PlayingLibrary,
    );
    assert_eq!(undone.outcome, Outcome::Undone);
}

#[test]
fn a_failed_operation_is_distinct_from_a_completed_one() {
    let completed = entry_of(
        &tx(
            "a",
            TransactionState::Applied,
            renames(2, EntryState::Applied),
        ),
        Source::CanonicalOrganisation,
    );
    let failed = entry_of(
        &tx(
            "b",
            TransactionState::ApplyFailed,
            renames(2, EntryState::ApplyFailed),
        ),
        Source::CanonicalOrganisation,
    );
    assert_eq!(failed.outcome, Outcome::Failed);
    assert_ne!(failed.outcome.label(), completed.outcome.label());
    assert!(matches!(failed.undo, UndoStatus::Unavailable(_)));
    let partial = entry_of(
        &tx(
            "c",
            TransactionState::ApplyFailed,
            vec![
                item("/library/a.gba", "/library/A.gba", EntryState::Applied),
                item("/library/b.gba", "/library/B.gba", EntryState::ApplyFailed),
            ],
        ),
        Source::CanonicalOrganisation,
    );
    assert_eq!(
        partial.outcome,
        Outcome::StoppedPartway {
            applied: 1,
            total: 2
        }
    );
    assert_eq!(partial.outcome.label(), "Stopped partway (1 of 2 done)");
}

#[test]
fn historical_results_never_read_as_current_state_or_blockers() {
    let ok = entry_of(
        &tx(
            "ok",
            TransactionState::Applied,
            renames(2, EntryState::Applied),
        ),
        Source::CanonicalOrganisation,
    );
    let failed = entry_of(
        &tx(
            "bad",
            TransactionState::ApplyFailed,
            renames(2, EntryState::ApplyFailed),
        ),
        Source::CanonicalOrganisation,
    );
    for text in [
        ok.summary.to_lowercase(),
        ok.outcome.label().to_lowercase(),
        failed.summary.to_lowercase(),
        failed.outcome.label().to_lowercase(),
    ] {
        for claim in ["verified", "healthy", "valid", "compatible", "blocked"] {
            assert!(!text.contains(claim), "{text:?} claims current state");
        }
    }
    // A failed record does not stop any other entry from being undoable.
    assert!(matches!(failed.undo, UndoStatus::Unavailable(_)));
    assert_eq!(ok.undo, UndoStatus::Available);
}

#[test]
fn a_rolled_back_operation_is_already_undone_with_no_active_undo() {
    let mut entries = renames(2, EntryState::RolledBack);
    entries[0].rolled_back_at_unix = Some(1_700_100_000);
    let entry = entry_of(
        &tx("r", TransactionState::RolledBack, entries),
        Source::CanonicalOrganisation,
    );
    assert_eq!(entry.outcome, Outcome::Undone);
    assert_eq!(entry.undo, UndoStatus::AlreadyUndone);
    assert_eq!(entry.undo.label(), "Already undone");
    assert_eq!(entry.undone_when, Some(1_700_100_000));
}

#[test]
fn undo_status_comes_from_the_receipt_and_never_invents_availability() {
    let applied = entry_of(
        &tx(
            "a",
            TransactionState::Applied,
            renames(1, EntryState::Applied),
        ),
        Source::PlayingLibrary,
    );
    assert_eq!(applied.undo, UndoStatus::Available);
    // "Applied" with nothing actually applied cannot be undone.
    let empty = entry_of(
        &tx(
            "e",
            TransactionState::Applied,
            renames(1, EntryState::Skipped),
        ),
        Source::PlayingLibrary,
    );
    assert!(
        matches!(empty.undo, UndoStatus::Unavailable(ref why) if why.contains("no applied changes"))
    );
    let failed_undo = entry_of(
        &tx(
            "f",
            TransactionState::RollbackFailed,
            renames(1, EntryState::RollbackFailed),
        ),
        Source::PlayingLibrary,
    );
    assert!(matches!(failed_undo.undo, UndoStatus::NeedsReview(_)));
    assert_eq!(failed_undo.outcome, Outcome::NeedsAttention);
    let interrupted = entry_of(
        &tx(
            "i",
            TransactionState::Applying,
            renames(1, EntryState::Applying),
        ),
        Source::PlayingLibrary,
    );
    assert!(matches!(interrupted.undo, UndoStatus::NeedsReview(_)));
}

#[test]
fn time_is_formatted_only_when_recorded() {
    assert_eq!(format_time(1_700_000_000), "2023-11-14 22:13 UTC");
    let mut transaction = tx(
        "t",
        TransactionState::Applied,
        renames(1, EntryState::Applied),
    );
    transaction.created_at_unix = 0;
    transaction.entries[0].applied_at_unix = None;
    let entry = entry_of(&transaction, Source::CanonicalOrganisation);
    assert_eq!(entry.when, None, "a missing timestamp is not fabricated");
    transaction.created_at_unix = 1_700_000_000;
    assert_eq!(
        entry_of(&transaction, Source::CanonicalOrganisation).when,
        Some(1_700_000_000)
    );
}

// ------------------------------------------------------------ failures

#[test]
fn a_failed_operation_keeps_source_safety_and_cleanup_evidence_it_actually_has() {
    let mut entries = vec![
        item("/library/a.gba", "/library/A.gba", EntryState::RolledBack),
        item("/library/b.gba", "/library/B.gba", EntryState::ApplyFailed),
    ];
    entries[1].failure_reason = Some("the destination appeared".into());
    let entry = entry_of(
        &tx("p", TransactionState::ApplyFailed, entries),
        Source::CanonicalOrganisation,
    );
    let facts = entry.failure.expect("a failure explains itself");
    assert!(facts.attempted.contains("2 items"));
    assert!(
        facts
            .changed
            .contains("1 of 2 were changed and then reversed"),
        "{}",
        facts.changed
    );
    assert!(
        facts.cleanup.contains("1 change reversed"),
        "{}",
        facts.cleanup
    );
    assert!(
        facts.cleanup.contains("not recorded"),
        "unrecorded cleanup is not claimed"
    );
    assert_eq!(facts.reason.as_deref(), Some("the destination appeared"));
    // A clean failure states nothing was changed, and invents no cleanup.
    let clean = entry_of(
        &tx(
            "c",
            TransactionState::ApplyFailed,
            renames(2, EntryState::ApplyFailed),
        ),
        Source::CanonicalOrganisation,
    );
    let facts = clean.failure.unwrap();
    assert!(facts.changed.contains("No file was changed"));
    assert!(facts.cleanup.contains("not recorded"));
    // A completed operation has no failure block.
    assert!(
        entry_of(
            &tx(
                "ok",
                TransactionState::Applied,
                renames(1, EntryState::Applied)
            ),
            Source::CanonicalOrganisation
        )
        .failure
        .is_none()
    );
}

// ------------------------------------------------------- game association

#[test]
fn only_an_exact_path_match_associates_a_receipt_with_a_game() {
    let library = Library::new(vec![
        archive(1, "Mario Kart", "/library/New 0.gba", "Game Boy Advance"),
        archive(2, "Zelda", "/library/Zelda.gba", "Game Boy Advance"),
    ]);
    let exact = tx(
        "exact",
        TransactionState::Applied,
        renames(1, EntryState::Applied),
    );
    // Same title words, different directory: resemblance is not evidence.
    let lookalike = tx(
        "lookalike",
        TransactionState::Applied,
        vec![item(
            "/other/zelda.gba",
            "/other/Zelda.gba",
            EntryState::Applied,
        )],
    );
    let unrelated = tx(
        "unrelated",
        TransactionState::Applied,
        vec![item("/x/a.gba", "/x/b.gba", EntryState::Applied)],
    );
    let org = vec![exact, lookalike, unrelated];
    let entries = build_entries(&sources(&org, &[]), Some(&library));
    let by_id = |id: &str| entries.iter().find(|e| e.transaction_id == id).unwrap();
    assert_eq!(by_id("exact").games.len(), 1);
    assert_eq!(by_id("exact").games[0].title, "Mario Kart");
    assert_eq!(by_id("exact").games[0].platform, "Game Boy Advance");
    assert!(
        by_id("lookalike").games.is_empty(),
        "a lookalike is never guessed"
    );
    assert!(by_id("unrelated").games.is_empty());
    // Without a library there is no association at all.
    assert!(build_entries(&sources(&org, &[]), None)[0].games.is_empty());
}

#[test]
fn game_scoped_history_contains_only_explicitly_associated_receipts() {
    let library = Library::new(vec![archive(
        1,
        "Mario Kart",
        "/library/New 0.gba",
        "Game Boy Advance",
    )]);
    let org = vec![
        tx(
            "exact",
            TransactionState::Applied,
            renames(1, EntryState::Applied),
        ),
        tx(
            "other",
            TransactionState::Applied,
            vec![item("/x/a.gba", "/x/b.gba", EntryState::Applied)],
        ),
    ];
    let entries = build_entries(&sources(&org, &[]), Some(&library));
    let state = HistoryViewState::default();
    let scoped = filter_entries(&entries, &state, Some(1)).unwrap();
    assert_eq!(scoped.len(), 1);
    assert_eq!(scoped[0].transaction_id, "exact");
    // All History is still the whole list.
    assert_eq!(filter_entries(&entries, &state, None).unwrap().len(), 2);
    // A game with no receipts gets its own empty cause, not a generic one.
    assert_eq!(
        filter_entries(&entries, &state, Some(99)).unwrap_err(),
        EmptyCause::NoGameHistory
    );
}

// ------------------------------------------------------ filters and search

#[test]
fn filters_and_search_affect_presentation_only() {
    let org = vec![
        tx(
            "done",
            TransactionState::Applied,
            renames(2, EntryState::Applied),
        ),
        tx(
            "bad",
            TransactionState::ApplyFailed,
            renames(2, EntryState::ApplyFailed),
        ),
        tx(
            "undone",
            TransactionState::RolledBack,
            renames(2, EntryState::RolledBack),
        ),
    ];
    let mut mame = tx(
        "m",
        TransactionState::Applied,
        renames(1, EntryState::Applied),
    );
    mame.unknown.insert("mame_parent".into(), "pacman".into());
    let mame = vec![mame];
    let entries = build_entries(&sources(&org, &mame), None);
    let before = entries.clone();
    let ids = |state: &HistoryViewState| -> Vec<String> {
        filter_entries(&entries, state, None)
            .map(|rows| rows.iter().map(|e| e.transaction_id.clone()).collect())
            .unwrap_or_default()
    };
    let mut state = HistoryViewState::default();
    assert_eq!(ids(&state).len(), 4);
    state.status = StatusFilter::UndoAvailable;
    let mut available = ids(&state);
    available.sort();
    assert_eq!(available, vec!["done", "m"]);
    state.status = StatusFilter::Failed;
    assert_eq!(ids(&state), vec!["bad"]);
    state.status = StatusFilter::Completed;
    assert_eq!(ids(&state).len(), 2);
    state.status = StatusFilter::All;
    state.family = Some(Family::Mame);
    assert_eq!(ids(&state), vec!["m"]);
    state.family = None;
    state.search = "PACMAN".into();
    assert_eq!(ids(&state), vec!["m"]);
    state.search = "renamed".into();
    assert_eq!(ids(&state).len(), 3);
    assert_eq!(entries, before, "no filter or search changed any history");
}

#[test]
fn each_empty_cause_has_its_own_words() {
    let none: Vec<HistoryEntry> = Vec::new();
    let state = HistoryViewState::default();
    assert_eq!(
        filter_entries(&none, &state, None).unwrap_err(),
        EmptyCause::NoHistory
    );

    let org = vec![tx(
        "u",
        TransactionState::RolledBack,
        renames(1, EntryState::RolledBack),
    )];
    let entries = build_entries(&sources(&org, &[]), None);
    let status = |status| HistoryViewState {
        status,
        ..Default::default()
    };
    assert_eq!(
        filter_entries(&entries, &status(StatusFilter::UndoAvailable), None).unwrap_err(),
        EmptyCause::NoUndoable
    );
    assert_eq!(
        filter_entries(&entries, &status(StatusFilter::Failed), None).unwrap_err(),
        EmptyCause::NoFailed
    );
    let searching = HistoryViewState {
        search: "zzz".into(),
        ..Default::default()
    };
    assert_eq!(
        filter_entries(&entries, &searching, None).unwrap_err(),
        EmptyCause::NoMatches
    );

    let causes = [
        EmptyCause::NoHistory,
        EmptyCause::NoUndoable,
        EmptyCause::NoFailed,
        EmptyCause::NoMatches,
        EmptyCause::NoGameHistory,
    ];
    let titles: HashSet<&str> = causes.iter().map(|c| empty_copy(*c).0).collect();
    assert_eq!(titles.len(), causes.len(), "no two causes share a message");
    assert!(titles.iter().all(|t| *t != "Nothing here"));
}

// ------------------------------------------------------------ handoffs

#[test]
fn workflow_handoffs_resolve_to_the_canonical_destination() {
    let route_of = |source, family| handoff_for(source, family).route;
    assert_eq!(
        route_of(Source::CanonicalOrganisation, Family::VerificationRename),
        Route::Section(Section::DatVerification)
    );
    assert_eq!(
        route_of(Source::MameReconstruction, Family::Mame),
        Route::MameWorkflow
    );
    assert_eq!(
        route_of(Source::DuplicateQuarantine, Family::Repair),
        Route::Section(Section::Duplicates)
    );
    assert_eq!(
        route_of(Source::PlayingLibrary, Family::Organisation),
        Route::Section(Section::Build)
    );
}

// ------------------------------------------------ organisation handoff

fn sealed_marker() -> (String, serde_json::Value) {
    ("organisation_catalogue_v1".into(), serde_json::json!({}))
}

fn organisation_record(
    id: &str,
    state: TransactionState,
    entry_state: EntryState,
) -> RenameTransaction {
    let mut entries = renames(2, entry_state);
    for entry in &mut entries {
        let (key, value) = sealed_marker();
        entry.unknown.insert(key, value);
    }
    tx(id, state, entries)
}

#[test]
fn a_modern_organisation_rename_opens_quick_rename_with_its_own_transaction_selected() {
    let record = organisation_record("org-1", TransactionState::Applied, EntryState::Applied);
    let entry = entry_of(&record, source_of(&record));
    assert_eq!(entry.source, Source::CanonicalOrganisation);
    assert_eq!(entry.handoff.label, "Open Undo in Rename Games");
    assert_eq!(entry.handoff.route, Route::RenameGames);
    assert!(entry.handoff.selects_organisation);
    assert_eq!(entry.transaction_id, "org-1");
    assert!(organisation_note(&entry).is_none());
}

#[test]
fn dat_renames_and_look_alikes_are_never_treated_as_organisation_transactions() {
    // A plain DAT rename carries no sealed catalogue marker.
    let dat = tx(
        "dat-1",
        TransactionState::Applied,
        renames(2, EntryState::Applied),
    );
    let entry = entry_of(&dat, source_of(&dat));
    assert_eq!(
        entry.handoff.route,
        Route::Section(Section::DatVerification)
    );
    assert!(!entry.handoff.selects_organisation);

    // Only some entries marked.
    let mut partial =
        organisation_record("mixed-1", TransactionState::Applied, EntryState::Applied);
    partial.entries[1].unknown.clear();
    assert!(
        !entry_of(&partial, Source::CanonicalOrganisation)
            .handoff
            .selects_organisation
    );

    // Another workflow's record that copies the marker.
    let mut other = organisation_record("other-1", TransactionState::Applied, EntryState::Applied);
    other.unknown.insert(
        "workflow".into(),
        serde_json::json!("mame_merged_reconstruction"),
    );
    assert!(
        !entry_of(&other, Source::CanonicalOrganisation)
            .handoff
            .selects_organisation
    );

    // A copy or link operation that copies the marker.
    let mut copy = organisation_record("copy-1", TransactionState::Applied, EntryState::Applied);
    copy.entries[0].operation = TransactionOperation::CreateCopy {
        expected_source: PathBuf::from("/a"),
        destination_root: PathBuf::from("/library"),
    };
    assert!(
        !entry_of(&copy, Source::CanonicalOrganisation)
            .handoff
            .selects_organisation
    );

    // The marker never changes how another source is routed.
    let quarantine = organisation_record("q-1", TransactionState::Applied, EntryState::Applied);
    assert!(
        !entry_of(&quarantine, Source::DuplicateQuarantine)
            .handoff
            .selects_organisation
    );
}

#[test]
fn a_legacy_unmarked_rename_is_explained_not_silently_unactionable() {
    let legacy = tx(
        "legacy-1",
        TransactionState::Applied,
        renames(2, EntryState::Applied),
    );
    let entry = entry_of(&legacy, Source::CanonicalOrganisation);
    let note = organisation_note(&entry).expect("an explicit explanation");
    assert!(note.contains("cannot be safely verified"), "{note}");
    assert!(note.contains("not offered"), "{note}");
    // Nothing about the handoff was weakened for it.
    assert!(!entry.handoff.selects_organisation);
    // Other sources never get the Organisation explanation.
    assert!(organisation_note(&entry_of(&legacy, Source::DuplicateQuarantine)).is_none());
}

#[test]
fn an_already_undone_organisation_shows_a_completed_status_and_no_roll_back() {
    let record = organisation_record(
        "org-undone",
        TransactionState::RolledBack,
        EntryState::RolledBack,
    );
    let entry = entry_of(&record, Source::CanonicalOrganisation);
    assert!(matches!(entry.undo, UndoStatus::AlreadyUndone));
    assert!(entry.handoff.selects_organisation);
    let note = organisation_note(&entry).unwrap();
    assert!(note.contains("already undone"), "{note}");
    assert!(note.contains("no Roll back"), "{note}");
}

// -------------------------------------------------------------- advanced

#[test]
fn advanced_keeps_ids_paths_hashes_and_provenance() {
    let mut entries = renames(1, EntryState::Applied);
    entries[0].identity.freshness = Some(ObjectFreshness {
        version: 1,
        modified: std::time::SystemTime::UNIX_EPOCH,
        sha256: [0xab; 32],
    });
    let mut transaction = tx("tx-adv", TransactionState::Applied, entries);
    transaction
        .unknown
        .insert("mame_parent".into(), "pacman".into());
    let entry = HistoryEntry::from_transaction(
        &transaction,
        Source::MameReconstruction,
        Some(Path::new("/journal")),
    );
    let flat: String = entry
        .advanced
        .iter()
        .map(|(label, value)| format!("{label}={value}\n"))
        .collect();
    for expected in [
        "Transaction ID=tx-adv",
        "Journal folder=/journal",
        "Provenance: mame_parent=",
        "Item 1 from=/library/old0.gba",
        "Item 1 to=/library/New 0.gba",
        &format!("Item 1 SHA-256={}", "ab".repeat(32)),
        "Created (unix)=1700000000",
    ] {
        assert!(
            flat.contains(expected),
            "Advanced is missing {expected}\n{flat}"
        );
    }
}

#[test]
fn advanced_per_item_detail_is_bounded() {
    let transaction = tx(
        "big",
        TransactionState::Applied,
        renames(500, EntryState::Applied),
    );
    let entry = entry_of(&transaction, Source::CanonicalOrganisation);
    assert!(
        entry
            .advanced
            .iter()
            .any(|(label, _)| label == "More items")
    );
    assert!(entry.advanced.len() < 400);
}

// -------------------------------------------------------- undo preview

fn real_output(directory: &Path) -> (PathBuf, PathBuf, TransactionEntry) {
    use std::os::unix::fs::MetadataExt;
    let source = directory.join("old.gba");
    let destination = directory.join("New.gba");
    std::fs::write(&destination, b"renamed bytes").unwrap();
    let metadata = std::fs::metadata(&destination).unwrap();
    let mut entry = item(
        &source.to_string_lossy(),
        &destination.to_string_lossy(),
        EntryState::Applied,
    );
    entry.identity = identity(
        metadata.len(),
        metadata.mtime(),
        metadata.ino(),
        metadata.dev(),
    );
    (source, destination, entry)
}

#[test]
fn an_unchanged_output_previews_as_safe_and_names_what_undo_would_do() {
    let dir = tempfile::tempdir().unwrap();
    let (_, _, entry) = real_output(dir.path());
    let history = entry_of(
        &tx("t", TransactionState::Applied, vec![entry]),
        Source::CanonicalOrganisation,
    );
    let preview = check_undo_safety(&history);
    assert!(preview.safe(), "{:?}", preview.blockers);
    assert_eq!(preview.checked, 1);
    assert!(preview.will_change[0].contains("back at the original name"));
    assert!(preview.receipt.contains("t"));
    assert_eq!(preview.operation, "Renamed 1 file");
}

#[test]
fn a_changed_output_is_a_visible_blocker_with_a_plain_reason() {
    let dir = tempfile::tempdir().unwrap();
    let (_, destination, entry) = real_output(dir.path());
    let history = entry_of(
        &tx("t", TransactionState::Applied, vec![entry]),
        Source::CanonicalOrganisation,
    );
    std::fs::write(&destination, b"edited after the rename, longer").unwrap();
    let preview = check_undo_safety(&history);
    assert!(!preview.safe());
    assert!(matches!(preview.blockers[0], Blocker::OutputChanged(_)));
    assert_eq!(
        preview.unavailable_because().as_deref(),
        Some("Undo is unavailable because the output has changed.")
    );
    // A missing destination and an occupied original are distinct blockers.
    std::fs::remove_file(&destination).unwrap();
    assert!(matches!(
        check_undo_safety(&history).blockers[0],
        Blocker::OutputMissing(_)
    ));
}

/// `entry` as recorded when its drive had another number, with the record of
/// its game folder that proves the drive if the filesystem has an identity.
fn under_another_number(directory: &Path, entry: &mut TransactionEntry) -> bool {
    use archivefs_core::catalogue_health::SourceRootBinding;
    let now = SourceRootBinding::inspect(directory).unwrap();
    let mut then = now.clone();
    then.device += 1;
    entry.identity.dev += 1;
    let folder = serde_json::json!({
        "folder": 1, "root": directory, "root_identity": then,
        "relative": [], "absolute": [],
    });
    entry.unknown.insert(
        "organisation_catalogue_v1".into(),
        serde_json::json!({
            "database": directory.join("library.sqlite3"), "device": 1, "inode": 1,
            "archive": 1, "old": folder, "new": folder,
            "projections": [], "fingerprint": false,
        }),
    );
    now.same_storage(&then)
}

#[test]
fn a_new_drive_number_leaves_undo_on_offer_and_an_unproven_one_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let (_, destination, mut entry) = real_output(dir.path());
    let mut unproven = entry.clone();
    unproven.identity.dev += 1;
    let proven = under_another_number(dir.path(), &mut entry);
    let preview = |entry: &TransactionEntry| {
        check_undo_safety(&entry_of(
            &tx("t", TransactionState::Applied, vec![entry.clone()]),
            Source::CanonicalOrganisation,
        ))
    };
    // A filesystem without an identity of its own proves nothing.
    assert_eq!(preview(&entry).safe(), proven);
    let refused = preview(&unproven);
    assert!(!refused.safe());
    assert_eq!(
        refused.unavailable_because().as_deref(),
        Some("Undo is unavailable because EmuWiz cannot prove that this is the same drive.")
    );
    assert!(refused.blockers[0].describe().contains("rename it again"));
    // Another file at the place is still a changed one, whatever the number.
    std::fs::write(&destination, b"edited after the rename, longer").unwrap();
    for entry in [&entry, &unproven] {
        assert!(matches!(
            preview(entry).blockers[0],
            Blocker::OutputChanged(_)
        ));
    }
}

/// A save played since the rename is not called a changed output: the look at
/// the game's saves says whether it goes back. A missing one is still named.
#[test]
fn a_save_played_since_is_left_to_the_look_at_the_saves() {
    use archivefs_core::dat::rom_organisation::game_rename::SAVE_ENTRY_KEY;
    let dir = tempfile::tempdir().unwrap();
    let (source, destination, mut entry) = real_output(dir.path());
    entry
        .unknown
        .insert(SAVE_ENTRY_KEY.into(), serde_json::json!({ "game": source }));
    let history = entry_of(
        &tx("t", TransactionState::Applied, vec![entry]),
        Source::CanonicalOrganisation,
    );
    std::fs::write(&destination, b"played after the rename, longer").unwrap();
    assert!(check_undo_safety(&history).safe());
    std::fs::remove_file(&destination).unwrap();
    assert!(matches!(
        check_undo_safety(&history).blockers[0],
        Blocker::OutputMissing(_)
    ));
}

/// A whole batch: every file of the drive goes by the one proven folder.
#[test]
fn a_batch_under_a_new_drive_number_leaves_undo_on_offer() {
    let dir = tempfile::tempdir().unwrap();
    let mut proven = false;
    let entries: Vec<_> = (0..3)
        .map(|n| {
            let folder = dir.path().join(n.to_string());
            std::fs::create_dir(&folder).unwrap();
            let (_, _, mut entry) = real_output(&folder);
            if n == 0 {
                proven = under_another_number(dir.path(), &mut entry);
            } else {
                entry.identity.dev += 1;
            }
            entry
        })
        .collect();
    let preview = check_undo_safety(&entry_of(
        &tx("t", TransactionState::Applied, entries),
        Source::CanonicalOrganisation,
    ));
    assert_eq!(preview.checked, 3);
    assert_eq!(preview.safe(), proven, "{:?}", preview.blockers);
}

#[test]
fn an_occupied_original_path_blocks_the_preview() {
    let dir = tempfile::tempdir().unwrap();
    let (source, _, entry) = real_output(dir.path());
    let history = entry_of(
        &tx("t", TransactionState::Applied, vec![entry]),
        Source::CanonicalOrganisation,
    );
    std::fs::write(&source, b"someone made this").unwrap();
    let preview = check_undo_safety(&history);
    assert!(matches!(
        preview.blockers[0],
        Blocker::OriginalPathOccupied(_)
    ));
    assert!(
        preview
            .unavailable_because()
            .unwrap()
            .contains("original location")
    );
}

#[test]
fn the_preview_is_read_only_and_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let (source, destination, entry) = real_output(dir.path());
    let before = std::fs::read(&destination).unwrap();
    let mut many = vec![entry.clone()];
    for _ in 0..(MAX_EVIDENCE_ENTRIES + 25) {
        many.push(entry.clone());
    }
    let history = entry_of(
        &tx("t", TransactionState::Applied, many),
        Source::CanonicalOrganisation,
    );
    let preview = check_undo_safety(&history);
    assert_eq!(preview.checked, MAX_EVIDENCE_ENTRIES);
    assert_eq!(preview.not_checked, 26);
    assert!(
        preview
            .warnings
            .iter()
            .any(|w| w.contains("re-verified when you undo"))
    );
    assert_eq!(std::fs::read(&destination).unwrap(), before);
    assert!(!source.exists(), "previewing restored nothing");
}

#[test]
fn model_building_does_no_filesystem_access() {
    // Receipts that point at paths which cannot exist still build instantly and
    // identically: the model reads only the receipt.
    let org = vec![tx(
        "ghost",
        TransactionState::Applied,
        vec![item(
            "/definitely/not/here/a.gba",
            "/definitely/not/here/B.gba",
            EntryState::Applied,
        )],
    )];
    let first = build_entries(&sources(&org, &[]), None);
    let second = build_entries(&sources(&org, &[]), None);
    assert_eq!(first, second);
    assert_eq!(
        fingerprint(&sources(&org, &[]), 0),
        fingerprint(&sources(&org, &[]), 0)
    );
    assert_ne!(
        fingerprint(&sources(&org, &[]), 0),
        fingerprint(&sources(&org, &[]), 5)
    );
}

#[test]
fn row_ids_are_the_unique_transaction_ids() {
    let org = vec![
        tx(
            "same-words-1",
            TransactionState::Applied,
            renames(2, EntryState::Applied),
        ),
        tx(
            "same-words-2",
            TransactionState::Applied,
            renames(2, EntryState::Applied),
        ),
    ];
    let entries = build_entries(&sources(&org, &[]), None);
    assert_eq!(entries[0].summary, entries[1].summary, "identical wording");
    let ids: HashSet<&str> = entries.iter().map(|e| e.transaction_id.as_str()).collect();
    assert_eq!(ids.len(), 2, "rows are told apart by id, not by wording");
    let source = include_str!("../history_view.rs");
    assert!(source.contains("ui.push_id((\"history-row\", &entry.transaction_id)"));
    assert!(source.contains("egui::Grid::new((\"history-advanced\", &entry.transaction_id))"));
}

#[test]
fn history_view_contains_no_undo_engine_or_mutation() {
    let source = include_str!("../history_view.rs");
    let code = source.split("#[cfg(test)]").next().unwrap();
    for forbidden in [
        "rollback_transaction",
        "apply_transaction",
        "fs::rename",
        "fs::remove",
        "fs::write",
        "fs::copy",
        "rename_noreplace",
        "write_journal",
        "Force",
        "force_undo",
    ] {
        assert!(
            !code.contains(forbidden),
            "history view must not contain {forbidden}"
        );
    }
}

#[test]
fn recovery_handoff_opens_the_existing_owner_without_approving_undo() {
    let context = egui::Context::default();
    let mut app = crate::gui_v2::tests::fixture(&context);
    let before = app.history_view.entries.clone();
    assert_eq!(app.open_recovery_history(), Route::Section(Section::Build));
    assert_eq!(
        app.organisation.view,
        crate::gui_v2::organisation::OrganisationView::RepairHistory
    );
    assert!(
        app.native_workflows.is_none(),
        "navigation does not load or execute recovery"
    );
    assert!(app.undo_confirm.is_none());
    assert!(app.history_view.confirm_undo.is_none());
    assert_eq!(app.history_view.entries, before);
}

#[test]
fn retrodeck_parent_missing_or_corrupt_cannot_claim_combined_success_from_child_phase() {
    let dir = tempfile::tempdir().unwrap();
    for phase in ["Completed", "Restored"] {
        let mut child = tx("retrodeck-history", TransactionState::Applied, vec![]);
        child
            .unknown
            .insert("retrodeck_operation_phase".into(), phase.into());
        let entry =
            HistoryEntry::from_transaction(&child, Source::PlayingLibrary, Some(dir.path()));
        assert_eq!(entry.outcome, Outcome::NeedsAttention);
        assert!(matches!(entry.undo, UndoStatus::NeedsReview(_)));
        assert!(!check_undo_safety(&entry).safe());
        let path = archivefs_core::dat::rename_apply::journal::journal_path(
            dir.path(),
            &child.transaction_id,
        )
        .unwrap()
        .with_extension("retrodeck-receipt");
        std::fs::write(path, b"corrupt parent").unwrap();
        let entry =
            HistoryEntry::from_transaction(&child, Source::PlayingLibrary, Some(dir.path()));
        assert_eq!(entry.outcome, Outcome::NeedsAttention);
    }
}

#[test]
fn ordinary_unavailable_undo_never_receives_retrodeck_guidance() {
    let child = tx("ordinary-history", TransactionState::Planned, vec![]);
    let entry = entry_of(&child, Source::CanonicalOrganisation);
    let preview = check_undo_safety(&entry);
    assert!(
        !preview
            .blockers
            .iter()
            .any(|b| matches!(b, Blocker::WorkflowOwned(_)))
    );
}

#[cfg(unix)]
#[test]
fn unavailable_ordinary_journal_namespace_never_invents_retrodeck_identity() {
    let root = tempfile::tempdir().unwrap();
    let real = root.path().join("real");
    let alias = root.path().join("alias");
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let child = tx("ordinary-alias", TransactionState::Applied, vec![]);
    let entry = HistoryEntry::from_transaction(&child, Source::CanonicalOrganisation, Some(&alias));
    assert!(!entry.summary.contains("RetroDECK"));
    assert_eq!(entry.outcome, Outcome::NeedsAttention);
    assert!(matches!(entry.undo, UndoStatus::NeedsReview(_)));
    assert!(!check_undo_safety(&entry).safe());
}

#[test]
fn history_shows_recorded_playlist_changes_read_only() {
    use archivefs_core::dat::rom_organisation::playlist_follow::{
        FollowKind, PlaylistEvent, PlaylistRecord, Target,
    };
    use std::path::PathBuf;
    let event = |kind, running, rewritten: Vec<(PathBuf, PathBuf)>, skipped| PlaylistEvent {
        target: Target::RetroArch,
        kind,
        at_unix: 1_700_000_000,
        moves: vec![(PathBuf::from("/g/Old.nes"), PathBuf::from("/g/New.nes"))],
        retroarch_running: running,
        items: rewritten.len(),
        rewritten,
        skipped,
        planned: false,
        identities: Vec::new(),
        moved_entries: Vec::new(),
        tag_steps: Vec::new(),
        romm: Vec::new(),
    };
    let record = Ok(PlaylistRecord {
        version: 1,
        history_id: "t1".into(),
        events: vec![
            event(
                FollowKind::Follow,
                false,
                vec![(
                    PathBuf::from("/ra/NES.lpl"),
                    PathBuf::from("/ra/NES.lpl.emuwiz-before-1"),
                )],
                vec![(
                    PathBuf::from("/ra/Old.lpl"),
                    "not a JSON playlist (legacy format)".into(),
                )],
            ),
            event(FollowKind::Undo, true, Vec::new(), Vec::new()),
        ],
    });
    let lines = playlist_lines(&record).join("\n");
    assert!(lines.contains("With the change"), "{lines}");
    assert!(
        lines.contains("1 playlist entry re-pointed in 1 playlist"),
        "{lines}"
    );
    assert!(lines.contains("Changed /ra/NES.lpl (backup kept: /ra/NES.lpl.emuwiz-before-1)"));
    assert!(lines.contains("Not changed /ra/Old.lpl: not a JSON playlist (legacy format)"));
    assert!(lines.contains("With its Undo"));
    assert!(lines.contains("RetroArch was open, so no playlist was changed"));
    assert!(lines.contains("1 backup kept beside the files"), "{lines}");
    assert!(playlist_lines(&Err("bad json".into()))[0].contains("could not be read: bad json"));
}

/// Step 2: ES-DE gamelist changes in the same record are named as such,
/// with the covers note, the ES-DE-open case and the backup count.
#[test]
fn history_names_es_de_gamelist_changes_and_counts_backups() {
    use archivefs_core::dat::rom_organisation::playlist_follow::{
        FollowKind, PlaylistEvent, PlaylistRecord, Target,
    };
    use std::path::PathBuf;
    let event = |target, kind, running, rewritten: Vec<(PathBuf, PathBuf)>| PlaylistEvent {
        target,
        kind,
        at_unix: 1_700_000_000,
        moves: Vec::new(),
        retroarch_running: running,
        items: rewritten.len(),
        rewritten,
        skipped: Vec::new(),
        planned: false,
        identities: Vec::new(),
        moved_entries: Vec::new(),
        tag_steps: Vec::new(),
        romm: Vec::new(),
    };
    let kept = |name: &str| (PathBuf::from(name), PathBuf::from(format!("{name}.b")));
    let record = Ok(PlaylistRecord {
        version: 1,
        history_id: "t".into(),
        events: vec![
            event(
                Target::RetroArch,
                FollowKind::Follow,
                false,
                vec![kept("/ra/a.lpl")],
            ),
            event(
                Target::EsDe,
                FollowKind::Follow,
                false,
                vec![kept("/es/snes/gamelist.xml")],
            ),
            event(Target::EsDe, FollowKind::Undo, true, Vec::new()),
            event(
                Target::RetroArch,
                FollowKind::Undo,
                false,
                vec![kept("/ra/a.lpl")],
            ),
        ],
    });
    let lines = playlist_lines(&record).join("\n");
    assert!(
        lines.contains("1 ES-DE gamelist entry re-pointed in 1 ES-DE gamelist"),
        "{lines}"
    );
    assert!(lines.contains("ES-DE may have been open, so no ES-DE gamelist was changed"));
    assert!(lines.contains("Changed /es/snes/gamelist.xml (backup kept: /es/snes/gamelist.xml.b)"));
    assert!(lines.contains("3 backups kept beside the files"), "{lines}");
}

#[test]
fn an_entry_reads_its_own_playlist_record_and_only_that() {
    use archivefs_core::dat::rom_organisation::playlist_follow::{FollowKind, record_event};
    use archivefs_core::retroarch_playlist_relink::RelinkReport;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    let temp = tempfile::tempdir().unwrap();
    let journal = temp.path().join("rename-transactions");
    std::fs::create_dir_all(&journal).unwrap();
    let recorded = tx(
        "tx-rec",
        TransactionState::Applied,
        renames(1, EntryState::Applied),
    );
    let other = tx(
        "tx-other",
        TransactionState::Applied,
        renames(1, EntryState::Applied),
    );
    let moves = BTreeMap::from([(PathBuf::from("/g/Old.nes"), PathBuf::from("/g/New.nes"))]);
    let report = RelinkReport {
        items: 1,
        rewritten: vec![(PathBuf::from("/ra/NES.lpl"), PathBuf::from("/ra/NES.lpl.b"))],
        ..RelinkReport::default()
    };
    assert_eq!(
        record_event(&journal, &["tx-rec"], FollowKind::Follow, &moves, &report),
        None
    );
    let shown =
        HistoryEntry::from_transaction(&recorded, Source::CanonicalOrganisation, Some(&journal));
    let lines = playlist_lines(shown.playlists.as_ref().expect("its record"));
    assert!(lines.iter().any(|line| line.contains("/ra/NES.lpl.b")));
    let none =
        HistoryEntry::from_transaction(&other, Source::CanonicalOrganisation, Some(&journal));
    assert!(none.playlists.is_none());
    assert!(
        entry_of(&recorded, Source::CanonicalOrganisation)
            .playlists
            .is_none()
    );
}

/// Owner 2026-12-03 (B22): History shows each RomM prediction, labelled as
/// predicted until an import after the change confirms what RomM did, and
/// then labelled as confirmed. RomM events add no backups.
#[test]
fn history_tells_rom_m_predictions_from_confirmed_results() {
    use archivefs_core::dat::rom_organisation::playlist_follow::{
        FollowKind, PlaylistEvent, PlaylistRecord, Target,
    };
    use archivefs_core::identity_source::romm::continuity::{Outcome, Prediction};
    use std::path::Path;
    let library = Path::new("/lib");
    let prediction = Prediction {
        old: library.join("snes/Game.sfc"),
        new: library.join("snes/Game (USA).sfc"),
        rom_id: "1".into(),
        server_id: Some("server".into()),
        outcome: Outcome::Continues,
        why: "RomM keeps its entry".into(),
    };
    let record = Ok(PlaylistRecord {
        version: 1,
        history_id: "t".into(),
        events: vec![PlaylistEvent {
            target: Target::Romm,
            kind: FollowKind::Follow,
            at_unix: 1_000,
            moves: vec![(prediction.old.clone(), prediction.new.clone())],
            retroarch_running: false,
            items: 0,
            rewritten: Vec::new(),
            skipped: Vec::new(),
            planned: false,
            identities: Vec::new(),
            moved_entries: Vec::new(),
            tag_steps: Vec::new(),
            romm: vec![prediction],
        }],
    });
    let none = playlist_lines_with(&record, None);
    assert!(none[0].contains("nothing was sent to RomM"), "{none:?}");
    assert!(none[1].starts_with("RomM (predicted)") && none[1].contains("not confirmed"));

    let before = crate::rom_organisation_page::external::romm_test_cache(
        library,
        &[(1, 10, "snes", "Game.sfc")],
        500,
    );
    let pending = playlist_lines_with(&record, Some(&before));
    assert!(pending[1].contains("not confirmed yet"), "{pending:?}");

    let after = crate::rom_organisation_page::external::romm_test_cache(
        library,
        &[(1, 10, "snes", "Game (USA).sfc")],
        2_000,
    );
    let confirmed = playlist_lines_with(&record, Some(&after));
    assert!(
        confirmed[1].starts_with("RomM (confirmed by the last import)")
            && confirmed[1].contains("kept its entry"),
        "{confirmed:?}"
    );
    assert!(!confirmed.iter().any(|l| l.contains("backup")));
}

/// One step of a bulk rename, as the engine marks it.
fn bulk_step(group: &str, id: &str, step: usize, state: EntryState) -> RenameTransaction {
    use archivefs_core::dat::rom_organisation::game_rename::RENAME_GROUP_KEY;
    let mut entry = item(
        &format!("/library/{id}.nes"),
        &format!("/library/{id}2.nes"),
        state,
    );
    entry.unknown.insert(
        RENAME_GROUP_KEY.into(),
        serde_json::json!({"id": group, "step": step, "of": 4, "games": 4}),
    );
    let whole = match state {
        EntryState::RolledBack => TransactionState::RolledBack,
        EntryState::Planned => TransactionState::Planned,
        _ => TransactionState::Applied,
    };
    tx(id, whole, vec![entry])
}

#[test]
fn a_partly_undone_or_stopped_bulk_rename_says_what_is_back() {
    let steps = [
        bulk_step("bulk-1", "a", 1, EntryState::Applied),
        bulk_step("bulk-1", "b", 2, EntryState::RolledBack),
        bulk_step("bulk-1", "c", 3, EntryState::Planned),
    ];
    let rows = build_entries(&sources(&steps, &[]), None);
    assert_eq!(rows.len(), 2, "the unfinished step keeps its own row");
    let bulk = rows
        .iter()
        .find(|row| row.summary.contains("bulk rename"))
        .expect("the grouped row");
    assert_eq!(bulk.outcome, Outcome::PartlyPutBack { back: 1, still: 1 });
    assert_eq!(bulk.undo, UndoStatus::Available);
    assert_eq!(bulk.transaction_id, "a", "Undo opens a step still renamed");
    assert!(
        bulk.summary.contains("stopped after 2 of 4 parts"),
        "{}",
        bulk.summary
    );
    assert!(
        bulk.summary.contains("1 step is listed separately"),
        "{}",
        bulk.summary
    );
}

/// Games that were put back were renamed once: an undone rename is not said to
/// have "not started".
#[test]
fn an_undone_bulk_rename_is_not_called_not_started() {
    let steps = ["a", "b", "c", "d"].map(|id| bulk_step("bulk-1", id, 1, EntryState::RolledBack));
    let rows = build_entries(&sources(&steps, &[]), None);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, Outcome::Undone);
    assert!(
        rows[0].summary.ends_with("in one bulk rename"),
        "{}",
        rows[0].summary
    );
}

/// Resume renames in a later part what the stopped part never reached or had
/// to put back first: each game counts once, renamed and undone.
#[test]
fn a_resumed_bulk_rename_counts_each_game_once() {
    let resumed = |last: EntryState| {
        let mut stopped = bulk_step("bulk-1", "a", 1, last);
        for (id, state) in [("b", EntryState::Skipped), ("c", EntryState::RolledBack)] {
            stopped
                .entries
                .extend(bulk_step("bulk-1", id, 1, state).entries);
        }
        let mut rest = bulk_step("bulk-1", "b", 2, last);
        rest.entries
            .extend(bulk_step("bulk-1", "c", 2, last).entries);
        let steps = [stopped, rest];
        let mut rows = build_entries(&sources(&steps, &[]), None);
        assert_eq!(rows.len(), 1);
        rows.remove(0)
    };
    let renamed = resumed(EntryState::Applied);
    assert!(renamed.summary.contains("3 files"), "{}", renamed.summary);
    assert_eq!(renamed.outcome, Outcome::Completed);
    let undone = resumed(EntryState::RolledBack);
    assert!(undone.summary.contains("3 files"), "{}", undone.summary);
    assert_eq!(undone.outcome, Outcome::Undone);
}

#[test]
fn unrelated_renames_are_never_grouped() {
    let apart = [
        tx(
            "a",
            TransactionState::Applied,
            renames(1, EntryState::Applied),
        ),
        tx(
            "b",
            TransactionState::Applied,
            renames(1, EntryState::Applied),
        ),
        bulk_step("bulk-1", "c", 1, EntryState::Applied),
        bulk_step("bulk-2", "d", 1, EntryState::Applied),
    ];
    assert_eq!(build_entries(&sources(&apart, &[]), None).len(), 4);
}

fn outlook(games: &[(&str, usize)], held: &[&str]) -> UndoSaveOutlook {
    UndoSaveOutlook {
        games: games
            .iter()
            .map(|(game, saves)| (game.to_string(), *saves))
            .collect(),
        held: held
            .iter()
            .map(|game| HeldGame {
                game: std::path::PathBuf::from(format!("/games/nes/{game}")),
                reason: format!("Not undone yet: an older save is in the way. {game} stays."),
                in_the_way: Some(std::path::PathBuf::from("/games/nes/Quest.srm")),
            })
            .collect(),
        ..Default::default()
    }
}

/// Reviewer C M2: the preview and confirm box cover the whole batch: only
/// the games that go back are named and counted, each held one says why,
/// and the button says how many of the games it undoes.
#[test]
fn an_undo_preview_counts_only_the_games_that_go_back() {
    let some = outlook(
        &[("A.nes", 0), ("B.nes", 1), ("C.nes", 0), ("D.nes", 2)],
        &["Quest (USA).nes"],
    );
    let lines = undo_outlook_lines(&some, &[]);
    assert_eq!(lines[0], "A.nes gets its old name back.");
    assert_eq!(
        lines[1],
        "B.nes gets its old name back, and 1 newer save comes with it."
    );
    assert_eq!(
        lines[3],
        "D.nes gets its old name back, and 2 newer saves come with it."
    );
    assert!(lines[4].starts_with("Not undone yet: an older save is in the way."));
    assert!(!lines.iter().take(4).any(|line| line.contains("Quest")));
    assert_eq!(
        confirm_button(Some(&Ok(some))).as_deref(),
        Some("Undo 4 of 5 games")
    );

    // Every game held: no Undo button, only Check again.
    assert_eq!(
        confirm_button(Some(&Ok(outlook(&[], &["Quest (USA).nes"])))),
        None
    );
    // A file still in flight from an interrupted Undo: it can be finished,
    // although every other game is held.
    let started = UndoSaveOutlook {
        in_flight: 1,
        ..outlook(&[], &["Quest (USA).nes"])
    };
    assert_eq!(
        confirm_button(Some(&Ok(started.clone()))).as_deref(),
        Some("Finish Undo")
    );
    assert_eq!(
        undo_outlook_lines(&started, &[])[0],
        "EmuWiz was interrupted while it moved 1 file. Undo finishes that first."
    );
    // Nothing held: the ordinary button.
    assert_eq!(
        confirm_button(Some(&Ok(outlook(&[("A.nes", 0)], &[])))).as_deref(),
        Some(ORGANISATION_UNDO_CONFIRM)
    );
    // Many games: five named, the rest counted.
    let many: Vec<(String, usize)> = (0..8).map(|n| (format!("G{n}.nes"), 0)).collect();
    let many = UndoSaveOutlook {
        games: many,
        ..Default::default()
    };
    let lines = undo_outlook_lines(&many, &[]);
    assert_eq!(lines.len(), 6);
    assert_eq!(lines[5], "And 3 more games get their old names back.");
}

/// Reviewer C small items: a failed check stops "Checking…", and an older
/// answer never replaces a newer one.
#[test]
fn an_older_undo_check_never_replaces_a_newer_one() {
    let preview = |operation: &str| UndoPreview {
        operation: operation.into(),
        target: None,
        will_change: Vec::new(),
        receipt: String::new(),
        checked: 0,
        not_checked: 0,
        blockers: Vec::new(),
        warnings: Vec::new(),
    };
    let mut view = HistoryViewState::default();
    view.request_check("t1");
    view.request_check("t1");
    let numbers: Vec<u64> = view.check_requests.iter().map(|(_, n)| *n).collect();
    assert_eq!(numbers, vec![1, 2]);
    view.check_received(
        "t1".into(),
        1,
        preview("old"),
        Some(Ok(outlook(&[], &["Q.nes"]))),
    );
    assert!(
        !view.previews.contains_key("t1"),
        "the older answer is dropped"
    );
    assert!(view.pending_checks.contains_key("t1"));
    view.check_received(
        "t1".into(),
        2,
        preview("new"),
        Some(Ok(outlook(&[("Q.nes", 0)], &[]))),
    );
    assert_eq!(view.previews["t1"].operation, "new");
    assert!(!view.pending_checks.contains_key("t1"));

    view.request_check("t2");
    view.check_failed("t2");
    assert!(
        !view.pending_checks.contains_key("t2"),
        "no endless Checking…"
    );
}

/// Reviewer C C2: after a restart, a rename an Undo put partly back (one
/// game held) reads "Partly undone" from its journal, never "Completed".
#[test]
fn a_partly_undone_rename_reads_so_after_a_restart() {
    let partly = [tx(
        "p",
        TransactionState::Applied,
        vec![
            item("/g/A_X.nes", "/g/A.nes", EntryState::RolledBack),
            item("/g/B_X.nes", "/g/B.nes", EntryState::Applied),
        ],
    )];
    let entries = build_entries(&sources(&partly, &[]), None);
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].outcome,
        Outcome::PartlyPutBack { back: 1, still: 1 }
    );
    assert_eq!(
        entries[0].outcome.label(),
        "Partly undone (1 of 2 games back)"
    );
    assert_eq!(entries[0].undo, UndoStatus::Available);
}

/// Reviewer C on 618cbec1, B5: an Undo that did not finish never reads
/// "Partly undone (0 of …)": with no game back yet it counts files.
#[test]
fn an_unfinished_undo_with_no_game_back_counts_files() {
    let nothing_back = [tx(
        "n",
        TransactionState::RollbackFailed,
        vec![
            item("/g/A_X.nes", "/g/A.nes", EntryState::RollbackFailed),
            item("/g/B_X.nes", "/g/B.nes", EntryState::Applied),
        ],
    )];
    let entries = build_entries(&sources(&nothing_back, &[]), None);
    assert_eq!(
        entries[0].outcome.label(),
        "Undo did not finish (2 of 2 files still to put back)"
    );
    let some_back = [tx(
        "s",
        TransactionState::RollbackFailed,
        vec![
            item("/g/A_X.nes", "/g/A.nes", EntryState::RolledBack),
            item("/g/B_X.nes", "/g/B.nes", EntryState::RollbackFailed),
        ],
    )];
    let entries = build_entries(&sources(&some_back, &[]), None);
    assert_eq!(
        entries[0].outcome.label(),
        "Partly undone (1 of 2 games back)"
    );
}

/// An Undo nobody finds is no Undo: a title change made after a hundred
/// renames stands above them all, and so does a clean-up made after that.
#[test]
fn the_newest_change_stands_on_top_whatever_its_kind() {
    use super::super::history_newest::{Newest, newest};
    use super::super::library_cleanup_ui::RunAt;
    use archivefs_core::library_titles::{TitleReceipt, TitleState};
    // 1_700_000_000 is 2023-11-14 22:13:20 UTC.
    let org: Vec<RenameTransaction> = (0..100)
        .map(|n| {
            let mut one = tx(
                &format!("rename-{n}"),
                TransactionState::Applied,
                renames(1, EntryState::Applied),
            );
            one.entries[0].applied_at_unix = Some(1_700_000_000 + n);
            one
        })
        .collect();
    let entries = build_entries(&sources(&org, &[]), None);
    let titles = [TitleReceipt {
        id: "titles".into(),
        created_at_unix: 1_700_000_500,
        state: TitleState::Applied,
        automatic: None,
        unfinished: false,
        changes: Vec::new(),
    }];
    let runs = vec![
        ("2023-11-14T22:30:00Z".to_owned(), RunAt::Older(0)),
        ("2023-11-14T20:00:00Z".to_owned(), RunAt::Folders(0)),
    ];
    // A repair of playlists stands among them; one with no time does not.
    let repairs = vec![(1_700_000_600, "pr-1".to_owned()), (0, "pr-0".to_owned())];
    let listed = |n: u32| Newest::Listed(format!("rename-{n}"));
    assert_eq!(
        newest(&titles, runs, repairs, &entries),
        [
            Newest::CleanUp(RunAt::Older(0)),
            Newest::Playlists("pr-1".into()),
            Newest::Titles("titles".into()),
            listed(99),
            listed(98),
        ]
    );
}

/// "Show" beside a newest change: no filter hides its row and the list is
/// long enough to hold it.
#[test]
fn an_entry_asked_for_is_in_the_list_whatever_was_filtered() {
    let org: Vec<RenameTransaction> = (0..PAGE_SIZE as u64 + 20)
        .map(|n| {
            let mut one = tx(
                &format!("rename-{n}"),
                TransactionState::Applied,
                renames(1, EntryState::Applied),
            );
            one.entries[0].applied_at_unix = Some(1_700_000_000 + n);
            one
        })
        .collect();
    let mut view = HistoryViewState {
        entries: build_entries(&sources(&org, &[]), None),
        status: StatusFilter::Failed,
        search: "nothing like it".into(),
        ..Default::default()
    };
    // The oldest: the last row of all.
    view.bring_in("rename-0");
    let rows = filter_entries(&view.entries, &view, None).unwrap();
    let at = rows.iter().position(|e| e.transaction_id == "rename-0");
    assert_eq!(at, Some(rows.len() - 1));
    assert_eq!(view.shown, rows.len());
}

/// Owner 2027-01-02: a change is found by an old or a new name, by the system
/// of its games and by when it was; what has no time is not "recent".
#[test]
fn history_is_narrowed_by_name_system_and_date() {
    let mut old = tx(
        "old",
        TransactionState::Applied,
        renames(3, EntryState::Applied),
    );
    old.created_at_unix = 1_000;
    for entry in &mut old.entries {
        entry.applied_at_unix = Some(1_060);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut recent = tx(
        "recent",
        TransactionState::Applied,
        vec![item(
            "/library/first.adf",
            "/library/Second.adf",
            EntryState::Applied,
        )],
    );
    recent.created_at_unix = now - 90;
    recent.entries[0].applied_at_unix = Some(now - 60);
    let org = vec![old, recent];
    let mut entries = build_entries(&sources(&org, &[]), None);
    for entry in &mut entries {
        let system = if entry.transaction_id == "old" {
            "Game Boy Advance"
        } else {
            "Amiga"
        };
        entry.systems = vec![system.into()];
    }
    let found = |state: HistoryViewState| -> Vec<String> {
        filter_entries(&entries, &state, None)
            .map(|rows| rows.iter().map(|row| row.transaction_id.clone()).collect())
            .unwrap_or_default()
    };
    for (words, id) in [("old2.gba", "old"), ("new 1", "old"), ("second", "recent")] {
        let state = HistoryViewState {
            search: words.into(),
            ..Default::default()
        };
        assert_eq!(found(state), [id], "{words}");
    }
    let state = HistoryViewState {
        system: Some("Amiga".into()),
        ..Default::default()
    };
    assert_eq!(found(state), ["recent"]);
    let state = HistoryViewState {
        days: Some(7),
        ..Default::default()
    };
    assert_eq!(found(state), ["recent"]);
    let old = entries.iter().find(|e| e.transaction_id == "old").unwrap();
    assert_eq!(old.ran, Some((1_000, 1_060)));
    assert_eq!(
        old.done.map(|done| (done.total, done.renamed)),
        Some((3, 3))
    );
}

/// A large history is made into entries on a worker. The list shown before
/// stays meanwhile, and an Undo about to be confirmed survives only when its
/// entry is still the same.
#[test]
fn the_list_is_made_on_a_worker_and_the_old_one_stays_until_then() {
    let mut app = crate::gui_v2::tests::fixture(&egui::Context::default());
    let one = tx(
        "one",
        TransactionState::Applied,
        renames(3, EntryState::Applied),
    );
    let two = tx(
        "two",
        TransactionState::Applied,
        renames(2, EntryState::Applied),
    );
    app.canonical_organisation_history = vec![one.clone(), two.clone()].into();
    app.start_history_build(1);
    assert!(
        app.history_not_there_yet(),
        "nothing to show is no answer yet"
    );
    app.wait_history_build();
    app.refresh_history_model();
    assert!(app.history_building.is_none());
    assert_eq!(app.history_view.entries.len(), 2);

    app.history_view.confirm_undo = Some("one".into());
    let mut undone = two.clone();
    undone.state = TransactionState::RolledBack;
    for entry in &mut undone.entries {
        entry.state = EntryState::RolledBack;
    }
    app.canonical_organisation_history = vec![one.clone(), undone].into();
    app.start_history_build(2);
    let outcome = |app: &crate::gui_v2::App, id: &str| {
        let entry = app
            .history_view
            .entries
            .iter()
            .find(|e| e.transaction_id == id);
        entry.map(|entry| entry.outcome)
    };
    assert_eq!(
        outcome(&app, "two"),
        Some(Outcome::Completed),
        "the old list"
    );
    app.wait_history_build();
    app.refresh_history_model();
    assert_eq!(outcome(&app, "two"), Some(Outcome::Undone));
    assert_eq!(app.history_view.confirm_undo.as_deref(), Some("one"));

    let mut undone = one;
    undone.state = TransactionState::RolledBack;
    for entry in &mut undone.entries {
        entry.state = EntryState::RolledBack;
    }
    app.canonical_organisation_history = vec![undone].into();
    app.start_history_build(3);
    app.wait_history_build();
    app.refresh_history_model();
    assert_eq!(app.history_view.confirm_undo, None, "it changed");
}

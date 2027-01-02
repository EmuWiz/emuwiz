use super::super::tests::{archive, fixture, frame, text};
use super::*;
use archivefs_core::repair::scan_exact_duplicates;
use archivefs_core::safe_read::TrustedRoots;
use std::collections::HashSet;

struct Bench {
    temp: tempfile::TempDir,
    games: Vec<Game>,
}

impl Bench {
    fn new() -> Self {
        Self {
            temp: tempfile::tempdir().unwrap(),
            games: Vec::new(),
        }
    }
    fn add(&mut self, name: &str, system: &str, body: &[u8]) -> PathBuf {
        let path = self.temp.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        let title = path.file_stem().unwrap().to_string_lossy().into_owned();
        let mut row = archive(self.games.len() as i64 + 1, &title, Some(system));
        row.absolute_path = path.clone();
        row.relative_path = name.into();
        let mut game = Game::from_archive(row);
        game.platform = system.into();
        self.games.push(game);
        path
    }
    fn report(&self) -> DuplicateReport {
        let files: Vec<PathBuf> = self
            .games
            .iter()
            .map(|game| game.archive.absolute_path.clone())
            .collect();
        let scan = scan_exact_duplicates(
            &files,
            &TrustedRoots::from_paths(vec![self.temp.path().to_path_buf()]),
            &[],
            &BTreeSet::new(),
            None,
        );
        build_report(scan, &self.games, &Ok(BTreeSet::new()))
    }
}

fn app_with(report: DuplicateReport, ignore_path: PathBuf) -> (egui::Context, App) {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Duplicates);
    app.duplicate_report = Some(report);
    app.duplicate_review.ignore_path = Some(ignore_path);
    (context, app)
}

const SIZE: [f32; 2] = [1280.0, 4000.0];

#[test]
fn a_switch_update_is_never_offered_as_a_copy_of_its_base_game() {
    let mut bench = Bench::new();
    bench.add("a/Game [0100AAAAAAAA8000][v0].nsp", "Switch", b"same");
    bench.add("b/Game [0100AAAAAAAA8800][v65536].nsp", "Switch", b"same");
    bench.add("a/Other [0100BBBBBBBB8800][v1].nsp", "Switch", b"an update");
    bench.add("b/Other [0100BBBBBBBB8800][v1].nsp", "Switch", b"an update");
    let report = bench.report();
    assert_eq!(report.exact_groups.len(), 2);
    for group in &report.exact_groups {
        let held = matches!(
            &group.readiness,
            GroupQuarantineReadiness::Blocked(why) if why.contains("title IDs")
        );
        assert_eq!(held, group.size_bytes == 4, "{:?}", group.readiness);
        assert!(!held || group.redundant_paths.is_empty());
    }
}

#[test]
fn arcade_and_published_copies_are_protected_and_verified_evidence_is_used() {
    let mut bench = Bench::new();
    bench.add("mame/a.zip", "Arcade", b"arcade set");
    bench.add("fbneo/a.zip", "Arcade", b"arcade set");
    let original = bench.add("n64/Game.z64", "N64", b"nintendo");
    bench.add("n64/Game (copy 1).z64", "N64", b"nintendo");
    bench.add("gb/Twin.gb", "Game Boy", b"two systems");
    bench.add("gbc/Twin.gb", "Game Boy Color", b"two systems");
    let report = bench.report();
    let by_size = |size: usize| {
        report
            .exact_groups
            .iter()
            .find(|group| group.size_bytes == size as u64)
            .unwrap()
    };
    let arcade = by_size(10);
    assert!(matches!(
        arcade.readiness,
        GroupQuarantineReadiness::Blocked(_)
    ));
    for member in &arcade.members {
        assert!(matches!(
            apply_user_choice(arcade, &member.path).unwrap().readiness,
            GroupQuarantineReadiness::Blocked(_)
        ));
    }
    assert_eq!(
        by_size(8).recommendation.retained_path(),
        Some(original.as_path())
    );
    assert!(by_size(11).recommendation.retained_path().is_none());

    // A published library's file is never the one that moves.
    let files: Vec<PathBuf> = bench
        .games
        .iter()
        .map(|g| g.archive.absolute_path.clone())
        .collect();
    let scan = scan_exact_duplicates(
        &files,
        &TrustedRoots::from_paths(vec![bench.temp.path().to_path_buf()]),
        &[],
        &BTreeSet::new(),
        None,
    );
    let copy = files[3].clone();
    let report = build_report(scan, &bench.games, &Ok(BTreeSet::from([copy])));
    let group = report
        .exact_groups
        .iter()
        .find(|g| g.size_bytes == 8)
        .unwrap();
    assert!(
        group.recommendation.retained_path().is_none(),
        "the published copy and the copy marker disagree"
    );
    assert!(matches!(
        apply_user_choice(group, &original).unwrap().readiness,
        GroupQuarantineReadiness::Blocked(_)
    ));
}

#[test]
fn ignored_groups_are_remembered_come_back_for_a_new_copy_and_never_overwrite_an_unknown_file() {
    let mut bench = Bench::new();
    bench.add("a/Game.z64", "N64", b"nintendo");
    bench.add("b/Game.z64", "N64", b"nintendo");
    let saved = bench.temp.path().join("settings").join(IGNORE_FILE);
    let report = bench.report();
    let (context, mut app) = app_with(report.clone(), saved.clone());
    frame(&context, &mut app, SIZE);
    app.duplicate_review.ignore(&report.exact_groups[0]);
    assert!(saved.is_file());
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s == "Ignored (1)"), "{strings:?}");
    assert!(strings.iter().any(|s| s == "All groups (0)"));
    assert!(
        strings
            .iter()
            .any(|s| s == "Found: stored more than once: 0 B")
    );

    // A new session reads the same choice back.
    let (context, mut app) = app_with(report.clone(), saved.clone());
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s == "Ignored (1)"));
    app.duplicate_review.show = Show::Ignored;
    app.duplicate_review.view = None;
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s == "Stop ignoring"));
    assert!(!strings.iter().any(|s| s.starts_with("Preview quarantine")));

    // A third copy is something the person has not seen.
    bench.add("c/Game.z64", "N64", b"nintendo");
    let (context, mut app) = app_with(bench.report(), saved.clone());
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s == "All groups (1)"));

    // A file this build cannot read is reported and left exactly as it is.
    std::fs::write(&saved, b"{\"version\":99,\"ignored\":[]}").unwrap();
    let (context, mut app) = app_with(report.clone(), saved.clone());
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s.contains("could not be read")));
    app.duplicate_review.ignore(&report.exact_groups[0]);
    assert!(!app.duplicate_review.is_ignored(&report.exact_groups[0]));
    assert_eq!(
        std::fs::read(&saved).unwrap(),
        b"{\"version\":99,\"ignored\":[]}"
    );
}

#[test]
fn the_page_totals_sorts_filters_and_pages_every_group() {
    let mut bench = Bench::new();
    for index in 0..PAGE_SIZE + 5 {
        let body = vec![index as u8 + 1; 1000 + index];
        bench.add(&format!("n64/Game {index:02}x.z64"), "N64", &body);
        bench.add(&format!("n64/Game {index:02}x (copy 1).z64"), "N64", &body);
    }
    bench.add("gb/Odd.gb", "Game Boy", &[9; 50]);
    bench.add("gb/Even.gb", "Game Boy", &[9; 50]);
    let report = bench.report();
    let redundant: u64 = (0..PAGE_SIZE as u64 + 5).map(|i| 1000 + i).sum::<u64>() + 50;
    let saved = bench.temp.path().join("settings.json");
    let (context, mut app) = app_with(report, saved);
    let strings = text(&frame(&context, &mut app, SIZE));
    let groups = PAGE_SIZE + 6;
    assert!(
        strings
            .iter()
            .any(|s| s == &format!("All groups ({groups})")),
        "{strings:?}"
    );
    assert!(
        strings
            .iter()
            .any(|s| s == &format!("Ready to preview ({})", groups - 1))
    );
    assert!(strings.iter().any(|s| s == "Choose a copy (1)"));
    assert!(
        strings
            .iter()
            .any(|s| s == &format!("{groups} groups · Page 1 of 2"))
    );
    assert!(
        strings
            .iter()
            .any(|s| s == "Storage actually reclaimed: 0 B")
    );
    let view = app.duplicate_review.view.as_ref().unwrap();
    assert_eq!(view.space.redundant, redundant);
    assert!(view.space.recoverable >= redundant - 50, "allocated blocks");
    let first = |app: &App| {
        let index = app.duplicate_review.view.as_ref().unwrap().shown[0];
        app.duplicate_report.as_ref().unwrap().groups[index].size_bytes
    };
    assert_eq!(first(&app), 1000 + PAGE_SIZE as u64 + 4, "largest first");

    let set = |app: &mut App, change: &dyn Fn(&mut State)| {
        change(&mut app.duplicate_review);
        app.duplicate_review.view = None;
    };
    set(&mut app, &|state| state.sort = Sort::Name);
    frame(&context, &mut app, SIZE);
    assert_eq!(first(&app), 50, "Even/Odd sorts before Game");
    set(&mut app, &|state| state.page = 1);
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s.contains("Page 2 of 2")));
    set(&mut app, &|state| state.query = "game 03X".into());
    let strings = text(&frame(&context, &mut app, SIZE));
    assert_eq!(app.duplicate_review.view.as_ref().unwrap().shown.len(), 1);
    assert_eq!(app.duplicate_review.page, 0, "an empty page is never shown");
    assert!(
        strings
            .iter()
            .any(|s| s == &format!("All groups ({groups})")),
        "totals cover all"
    );
    // A search ignores the open tab: "Ignored" does not hide the match.
    set(&mut app, &|state| state.show = Show::Ignored);
    frame(&context, &mut app, SIZE);
    assert_eq!(
        app.duplicate_review.view.as_ref().unwrap().shown.len(),
        1,
        "found across all groups whatever tab is open"
    );
    set(&mut app, &|state| state.show = Show::All);
    set(&mut app, &|state| {
        state.query.clear();
        state.system = Some("Game Boy".into());
    });
    frame(&context, &mut app, SIZE);
    assert_eq!(app.duplicate_review.view.as_ref().unwrap().shown.len(), 1);
    set(&mut app, &|state| {
        state.system = None;
        state.show = Show::NeedsChoice;
    });
    frame(&context, &mut app, SIZE);
    assert_eq!(app.duplicate_review.view.as_ref().unwrap().shown.len(), 1);
}

#[test]
fn the_suggested_copy_can_be_overridden_and_the_preview_uses_the_choice() {
    let mut bench = Bench::new();
    let original = bench.add("n64/Game.z64", "N64", b"nintendo");
    let copy = bench.add("n64/Game (copy 1).z64", "N64", b"nintendo");
    let (context, mut app) = app_with(bench.report(), bench.temp.path().join("i.json"));
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s == "Suggested"));
    assert!(strings.iter().any(|s| s == "Preview quarantine of 1 copy"));
    assert!(strings.iter().any(|s| s.contains("on this computer")));
    let exact = app.duplicate_report.as_ref().unwrap().exact_groups[0].clone();
    assert_eq!(
        app.duplicate_review.effective(&exact).redundant_paths,
        std::slice::from_ref(&copy)
    );

    app.duplicate_review
        .keepers
        .insert(exact.sha256.clone(), copy.clone());
    app.duplicate_review.view = None;
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(strings.iter().any(|s| s == "Your choice."));
    assert!(strings.iter().any(|s| s == "Undo my choice"));
    assert_eq!(
        app.duplicate_review.effective(&exact).redundant_paths,
        std::slice::from_ref(&original)
    );
    // A choice from an older check that no longer fits is not used.
    app.duplicate_review
        .keepers
        .insert(exact.sha256.clone(), "/gone".into());
    assert_eq!(app.duplicate_review.effective(&exact), exact);
    app.library = Arc::new(bench.library());
    app.start_duplicate_preview(0);
    assert!(
        app.activity
            .jobs
            .values()
            .any(|job| job.result == Route::Section(Section::Duplicates))
    );
    assert!(original.is_file() && copy.is_file());
}

#[test]
fn after_a_quarantine_only_groups_it_touched_leave_the_page() {
    let mut bench = Bench::new();
    bench.add("n64/A (copy 1).z64", "N64", b"aaaa");
    bench.add("n64/A.z64", "N64", b"aaaa");
    bench.add("n64/B (copy 1).z64", "N64", b"bbbbb");
    bench.add("n64/B.z64", "N64", b"bbbbb");
    let report = bench.report();
    // The group listed first leaves, so the other one's position changes.
    let moved = report.exact_groups[0].members[0].path.clone();
    let stays = report.exact_groups[1].size_bytes;
    let rest = report
        .clone()
        .without_groups_holding(&HashSet::from([moved.clone()]))
        .unwrap();
    assert_eq!(rest.groups.len(), 1);
    assert_eq!(rest.groups[0].size_bytes, stays);
    assert_eq!(rest.groups[0].exact_index, 0);
    assert_eq!(rest.exact_groups[0].size_bytes, stays);
    let all = bench
        .games
        .iter()
        .map(|g| g.archive.absolute_path.clone())
        .collect();
    assert!(report.without_groups_holding(&all).is_none());
}

#[test]
fn quarantined_space_counts_files_still_aside_and_nothing_else() {
    use super::super::quarantine_outcome::tests::partial_failure;
    let mut record = DuplicateRepairRecord {
        transaction: partial_failure(),
        trusted_root: "/games".into(),
        journal_dir: "/journal".into(),
    };
    let applied = record
        .transaction
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::Applied)
        .count();
    for entry in &mut record.transaction.entries {
        entry.identity.size_bytes = 100;
        entry.destination_path = PathBuf::from("/games")
            .join(QUARANTINE_DIRECTORY_NAME)
            .join("x");
    }
    assert_eq!(
        quarantined(std::slice::from_ref(&record)),
        (applied as u64 * 100, applied)
    );
    for entry in &mut record.transaction.entries {
        entry.state = EntryState::RolledBack;
    }
    assert_eq!(quarantined(&[record]), (0, 0));
}

#[test]
fn a_narrow_window_shows_the_page_without_panicking() {
    let mut bench = Bench::new();
    bench.add("n64/Game.z64", "N64", b"nintendo");
    bench.add("n64/Game (copy 1).z64", "N64", b"nintendo");
    let report = bench.report();
    for size in [[1920.0, 1080.0], [1024.0, 600.0], [640.0, 480.0]] {
        let (context, mut app) = app_with(report.clone(), bench.temp.path().join("i.json"));
        app.library = Arc::new(super::super::library::Library::default());
        frame(&context, &mut app, size);
        frame(&context, &mut app, size);
    }
}

// --- Night Watch S06-07: what stays after a move, and that it is proven again ---

use super::super::backend::{
    DuplicateRepairPreview, apply_duplicate_group, prove_duplicate_group_now,
};
use super::super::library::Library;
use archivefs_core::dat::rename_apply::model::{TransactionOperation, TransactionState};
use archivefs_core::repair::MultiFileProtection;
use std::sync::atomic::AtomicBool;

fn library_of(games: Vec<Game>) -> Library {
    Library {
        games,
        ..Library::default()
    }
}

fn none() -> Published {
    Ok(BTreeSet::new())
}

impl Bench {
    fn library(&self) -> Library {
        library_of(self.games.clone())
    }
    fn matched(&self) -> Vec<PathBuf> {
        self.games
            .iter()
            .map(|game| game.archive.absolute_path.clone())
            .collect()
    }
    fn trusted(&self) -> TrustedRoots {
        TrustedRoots::from_paths(vec![self.temp.path().to_path_buf()])
    }
    fn preview(&self, group: &ExactDuplicateGroup) -> Result<DuplicateRepairPreview, String> {
        Ok(DuplicateRepairPreview {
            proposals: prove_duplicate_group_now(
                group,
                self.temp.path(),
                &self.library(),
                &self.matched(),
                &self.trusted(),
                None,
                &none,
            )?,
            group: group.clone(),
            trusted_root: self.temp.path().to_path_buf(),
            matched: Arc::new(self.matched()),
            journal_dir: self.temp.path().join("journals"),
        })
    }
    fn apply(
        &self,
        preview: &DuplicateRepairPreview,
        published: &dyn Fn() -> Published,
    ) -> Result<DuplicateRepairRecord, String> {
        let (answers, _rx) = std::sync::mpsc::channel();
        apply_duplicate_group(
            1,
            preview,
            &self.library(),
            self.trusted(),
            &AtomicBool::new(false),
            published,
            &answers,
        )
    }
    fn pair(&mut self, name: &str, body: &[u8]) -> (PathBuf, PathBuf) {
        (
            self.add(&format!("n64/{name}.z64"), "N64", body),
            self.add(&format!("n64/{name} (copy 1).z64"), "N64", body),
        )
    }
}

/// Settles an Apply of the group with this size the way the worker's answer does.
fn settle(app: &mut App, preview: DuplicateRepairPreview, record: DuplicateRepairRecord) {
    let id = app
        .activity
        .queue("Applying", Route::Section(Section::History), true);
    app.activity.start(id);
    app.repair_job = Some(id);
    app.repair_preview = Some(preview);
    app.duplicate_applied(id, record);
}

fn of_size(app: &App, size: u64) -> Option<ExactDuplicateGroup> {
    app.duplicate_report
        .as_ref()?
        .exact_groups
        .iter()
        .find(|group| group.size_bytes == size)
        .cloned()
}

#[test]
fn consecutive_moves_use_previous_results_marked_as_such_and_undo_drops_them_all() {
    let mut bench = Bench::new();
    let (a, a_copy) = bench.pair("A", b"aaaa");
    let (b, b_copy) = bench.pair("B", b"bbbbb");
    bench.pair("C", b"cccccc");
    let (context, mut app) = app_with(bench.report(), bench.temp.path().join("i.json"));
    let fresh = "These are the results of the previous check";
    assert!(
        !text(&frame(&context, &mut app, SIZE))
            .iter()
            .any(|s| s.starts_with(fresh))
    );

    let first = bench.preview(&of_size(&app, 4).unwrap()).unwrap();
    let moved = bench.apply(&first, &none).unwrap();
    settle(&mut app, first, moved.clone());
    assert!(a.is_file() && !a_copy.exists());
    assert!(of_size(&app, 4).is_none(), "the moved group is gone");
    assert!(app.duplicate_report.as_ref().unwrap().from_previous_check);
    assert!(app.repair_preview.is_none());
    assert!(
        text(&frame(&context, &mut app, SIZE))
            .iter()
            .any(|s| s.starts_with(fresh))
    );

    // A second move straight from the retained results.
    let second = bench.preview(&of_size(&app, 5).unwrap()).unwrap();
    let record = bench.apply(&second, &none).unwrap();
    settle(&mut app, second, record);
    assert!(b.is_file() && !b_copy.exists());
    assert!(of_size(&app, 5).is_none() && of_size(&app, 6).is_some());

    // A problem built before the list changed still finds its own group, or none.
    let left = of_size(&app, 6).unwrap().sha256;
    assert_eq!(
        app.duplicate_index_of(&format!("duplicate-2-{left}")),
        Some(0)
    );
    assert_eq!(app.duplicate_index_of("duplicate-0-gone"), None);

    // Undo puts the file back; nothing from before it is offered again.
    let (answers, rx) = std::sync::mpsc::channel();
    let (requests, _keep) = std::sync::mpsc::channel();
    app.backend = super::super::backend::Backend::with_channels(requests, rx);
    let id = app
        .activity
        .queue("Undoing", Route::Section(Section::History), false);
    app.activity.start(id);
    app.undo_generation = 1;
    app.undo_job = Some(super::super::duplicate_undo::DuplicateUndoJob {
        id,
        generation: 1,
        before: moved.clone(),
        only: None,
    });
    let result = super::super::duplicate_undo::undo(moved, &AtomicBool::new(false), 1);
    answers
        .send(super::super::backend::Event::Finished {
            id,
            outcome: Ok(super::super::backend::Payload::DuplicateUndone(Box::new(
                result,
            ))),
        })
        .unwrap();
    app.poll(&context);
    assert_eq!(std::fs::read(&a_copy).unwrap(), b"aaaa");
    assert!(app.duplicate_report.is_none() && app.repair_preview.is_none());
}

#[test]
fn retained_groups_refuse_changed_missing_linked_and_published_files() {
    let mut bench = Bench::new();
    bench.pair("A", b"aaaa");
    let (changed_keep, _) = bench.pair("B", b"bbbbb");
    let (_, changed_copy) = bench.pair("C", b"cccccc");
    let (gone_keep, gone_copy) = bench.pair("D", b"ddddddd");
    let (_, linked) = bench.pair("E", b"eeeeeeee");
    let (_, published) = bench.pair("F", b"fffffffff");
    let (swap_keep, swap_copy) = bench.pair("G", b"gggggggggg");
    let (_, in_set) = bench.pair("H", b"hhhhhhhhhhh");
    let (_context, mut app) = app_with(bench.report(), bench.temp.path().join("i.json"));
    let first = bench.preview(&of_size(&app, 4).unwrap()).unwrap();
    let record = bench.apply(&first, &none).unwrap();
    settle(&mut app, first, record);
    let stale: Vec<_> = (5..=11).map(|size| of_size(&app, size).unwrap()).collect();

    // Previews taken while everything was still true, for the Apply checks.
    let previews: Vec<_> = stale.iter().map(|g| bench.preview(g).unwrap()).collect();
    std::fs::write(&changed_keep, b"BBBBB").unwrap();
    std::fs::write(&changed_copy, b"CCCCCC").unwrap();
    std::fs::remove_file(&gone_keep).unwrap();
    std::os::unix::fs::symlink(&linked, linked.with_file_name("Short.z64")).unwrap();
    let name = in_set.file_name().unwrap().to_str().unwrap();
    std::fs::write(
        in_set.with_file_name("Set.cue"),
        format!("FILE \"{name}\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n"),
    )
    .unwrap();
    let elected = published.clone();
    let publish = move || Ok(BTreeSet::from([elected.clone()]));

    for (group, preview) in stale.iter().zip(&previews) {
        let size = group.size_bytes;
        if size == 10 {
            continue;
        }
        let from_retained = prove_duplicate_group_now(
            group,
            bench.temp.path(),
            &bench.library(),
            &[],
            &bench.trusted(),
            None,
            &publish,
        );
        assert!(from_retained.is_err(), "size {size} must not be previewed");
        let applied = bench.apply(preview, &publish);
        assert!(applied.is_err(), "size {size} must not be moved");
    }
    for path in [&changed_copy, &gone_copy, &linked, &published, &in_set] {
        assert!(path.is_file(), "{} moved", path.display());
    }

    // Same bytes, but not the file that was previewed.
    let bytes = std::fs::read(&swap_copy).unwrap();
    std::fs::rename(&swap_copy, bench.temp.path().join("aside")).unwrap();
    std::fs::write(&swap_copy, bytes).unwrap();
    let swapped = previews.iter().find(|p| p.group.size_bytes == 10).unwrap();
    let error = bench.apply(swapped, &none).unwrap_err();
    assert!(error.contains("Preview again"), "{error}");
    assert!(swap_keep.is_file() && swap_copy.is_file());
}

#[test]
fn a_refusal_a_disc_set_or_an_unmatched_receipt_drops_every_result() {
    use super::super::quarantine_outcome::tests::partial_failure;
    let mut bench = Bench::new();
    bench.pair("A", b"aaaa");
    bench.pair("B", b"bbbbb");
    let report = bench.report();
    let (context, mut app) = app_with(report.clone(), bench.temp.path().join("i.json"));
    let group = of_size(&app, 4).unwrap();
    let preview = bench.preview(&group).unwrap();
    let record = bench.apply(&preview, &none).unwrap();

    let mut set = preview.clone();
    set.group.multi_file = MultiFileProtection::WholeReleaseDuplicate;
    settle(&mut app, set, record.clone());
    assert!(app.duplicate_report.is_none(), "a disc set");

    app.duplicate_report = Some(report.clone());
    let mut other = preview.clone();
    other.proposals[0].source_path = "/other".into();
    settle(&mut app, other, record.clone());
    assert!(app.duplicate_report.is_none(), "another group's preview");

    app.duplicate_report = Some(report.clone());
    let mut partial = record;
    partial.transaction = partial_failure();
    settle(&mut app, preview.clone(), partial);
    assert!(app.duplicate_report.is_none(), "a partial move");

    app.duplicate_report = Some(report.clone());
    app.repair_preview = Some(preview.clone());
    let (answers, rx) = std::sync::mpsc::channel();
    let (requests, _keep) = std::sync::mpsc::channel();
    app.backend = super::super::backend::Backend::with_channels(requests, rx);
    let id = app
        .activity
        .queue("Applying", Route::Section(Section::History), true);
    app.activity.start(id);
    app.repair_job = Some(id);
    answers
        .send(super::super::backend::Event::Finished {
            id,
            outcome: Err("refused".into()),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.duplicate_report.is_none() && app.repair_preview.is_none());

    // The library now calls one copy an arcade set: refused before any job.
    app.duplicate_report = Some(report);
    app.repair_preview = Some(preview);
    let mut game = bench.games[0].clone();
    game.platform = "Arcade".into();
    let mut library = super::super::library::Library::default();
    library.games.push(game);
    app.library = Arc::new(library);
    let jobs = app.activity.jobs.len();
    app.apply_duplicate_preview();
    assert!(app.repair_job.is_none());
    assert_eq!(app.activity.jobs.len(), jobs);
    assert!(app.duplicate_report.is_none() && app.repair_preview.is_none());
}

/// Presses Preview for a listed group and returns what the worker was asked.
fn asked(app: &mut App, listed: usize) -> Option<(u64, ExactDuplicateGroup)> {
    let (requests, seen) = std::sync::mpsc::channel();
    let (_answers, rx) = std::sync::mpsc::channel();
    app.backend = super::super::backend::Backend::with_channels(requests, rx);
    let index = app.duplicate_report.as_ref().unwrap().groups[listed].exact_index;
    app.start_duplicate_preview(index);
    match seen.try_recv() {
        Ok((id, super::super::backend::Command::PrepareDuplicateRepair { group, .. })) => {
            Some((id, *group))
        }
        _ => None,
    }
}

fn finish(app: &mut App, id: u64, outcome: Result<super::super::backend::Payload, String>) {
    let (answers, rx) = std::sync::mpsc::channel();
    let (requests, _keep) = std::sync::mpsc::channel();
    app.backend = super::super::backend::Backend::with_channels(requests, rx);
    answers
        .send(super::super::backend::Event::Finished { id, outcome })
        .unwrap();
    app.poll(&egui::Context::default());
}

#[test]
fn the_preview_button_acts_on_its_own_group_after_every_move() {
    let mut bench = Bench::new();
    for (name, body) in [
        ("A", &b"aaaa"[..]),
        ("B", b"bbbbb"),
        ("C", b"cccccc"),
        ("D", b"dd"),
    ] {
        bench.pair(name, body);
    }
    let (_context, mut app) = app_with(bench.report(), bench.temp.path().join("i.json"));
    app.library = Arc::new(bench.library());
    while let Some(report) = app.duplicate_report.clone() {
        for listed in 0..report.groups.len() {
            let (_, group) = asked(&mut app, listed).expect("a preview is asked for");
            assert_eq!(group.sha256, report.groups[listed].sha256);
        }
        // Always the first listed, so every remaining position changes.
        let (_, group) = asked(&mut app, 0).unwrap();
        let preview = bench.preview(&group).unwrap();
        let record = bench.apply(&preview, &none).unwrap();
        settle(&mut app, preview, record);
    }
    assert!(bench.games.len() == 8);
}

#[test]
fn a_library_change_drops_results_and_refuses_what_it_no_longer_supports() {
    let mut bench = Bench::new();
    let (keep, copy) = bench.pair("A", b"aaaa");
    bench.pair("B", b"bbbbb");
    let report = bench.report();
    let (_context, mut app) = app_with(report.clone(), bench.temp.path().join("i.json"));
    let group = of_size(&app, 4).unwrap();
    assert_eq!(group.recommendation.retained_path(), Some(keep.as_path()));
    let preview = bench.preview(&group).unwrap();

    let refuses = |games: Vec<Game>| {
        let library = library_of(games);
        let refused = prove_duplicate_group_now(
            &group,
            bench.temp.path(),
            &library,
            &[],
            &bench.trusted(),
            None,
            &none,
        );
        let (answers, _rx) = std::sync::mpsc::channel();
        let applied = apply_duplicate_group(
            1,
            &preview,
            &library,
            bench.trusted(),
            &AtomicBool::new(false),
            &none,
            &answers,
        );
        refused.is_err() && applied.is_err() && copy.is_file()
    };
    let changed = |change: &dyn Fn(&mut Game)| {
        let mut games = bench.games.clone();
        let game = games
            .iter_mut()
            .find(|game| game.archive.absolute_path == copy)
            .unwrap();
        change(game);
        games
    };
    assert!(
        refuses(changed(&|game| game.platform = "Game Boy".into())),
        "other system"
    );
    assert!(
        refuses(changed(&|game| game.platform = "NeoGeo".into())),
        "set-named"
    );
    let without = changed(&|_| {})
        .into_iter()
        .filter(|game| game.archive.absolute_path != copy)
        .collect();
    assert!(refuses(without), "no longer listed");

    // A loaded library drops what was checked against the one before, and the
    // Preview button refuses too.
    app.library = Arc::new(library_of(changed(&|game| game.platform = "NeoGeo".into())));
    let listed = (0..2)
        .find(|at| app.duplicate_report.as_ref().unwrap().groups[*at].size_bytes == 4)
        .unwrap();
    assert!(asked(&mut app, listed).is_none());
    app.repair_preview = Some(preview);
    let id = app
        .activity
        .queue("Loading", Route::Section(Section::Duplicates), false);
    app.activity.start(id);
    app.library_loaded(id, Arc::new(bench.library()));
    assert!(app.duplicate_report.is_none() && app.repair_preview.is_none());
}

fn link_receipt(
    target: &Path,
    state: EntryState,
) -> archivefs_core::dat::rename_apply::model::RenameTransaction {
    let mut made = super::super::quarantine_outcome::tests::partial_failure();
    made.state = TransactionState::Applied;
    made.entries.truncate(1);
    made.entries[0].state = state;
    made.entries[0].operation = TransactionOperation::CreateSymlink {
        expected_target: target.into(),
        destination_root: "/lib".into(),
    };
    made
}

#[test]
fn published_files_come_from_real_records_and_an_unreadable_one_protects_everything() {
    let temp = tempfile::tempdir().unwrap();
    let (journals, legacy, views) = (
        temp.path().join("journals"),
        temp.path().join("legacy"),
        temp.path().join("views"),
    );
    let read = || published_game_files_in(&journals, std::slice::from_ref(&legacy), &views);
    assert_eq!(read(), Ok(BTreeSet::new()), "nothing recorded yet");
    std::fs::create_dir_all(&legacy).unwrap();
    let file = legacy.join("dup-test.json");
    let target = PathBuf::from("/games/published.z64");
    for (state, used) in [
        (EntryState::Planned, false),
        (EntryState::RolledBack, false),
        (EntryState::Applying, true),
        (EntryState::Applied, true),
        (EntryState::ApplyFailed, true),
        (EntryState::RollingBack, true),
        (EntryState::RollbackFailed, true),
    ] {
        std::fs::write(
            &file,
            serde_json::to_vec(&link_receipt(&target, state)).unwrap(),
        )
        .unwrap();
        assert_eq!(read().unwrap().contains(&target), used, "{state:?}");
    }
    std::fs::write(&file, b"{ not a record").unwrap();
    assert!(read().is_err());
    std::fs::remove_file(&file).unwrap();
    std::fs::write(&journals, b"not a folder").unwrap();
    assert!(read().is_err());
    std::fs::remove_file(&journals).unwrap();

    // Library Views keep their own records, finished or not.
    std::fs::create_dir_all(&views).unwrap();
    let manifest = views.join("v.manifest.json");
    let record = |target: &str| {
        serde_json::json!({
            "view_id": "v", "destination_root": "/views/v",
            "entries": [{
                "relative_link_path": "N64/Game.z64", "target_path": target,
                "archive_identity": null, "created_at": "", "updated_at": "",
                "platform": "N64", "source_folder_path": "/games",
            }],
        })
        .to_string()
    };
    std::fs::write(&manifest, record("/games/viewed.z64")).unwrap();
    assert!(read().unwrap().contains(Path::new("/games/viewed.z64")));
    std::fs::write(&manifest, record("../../../games/relative.z64")).unwrap();
    assert!(read().unwrap().contains(Path::new("/games/relative.z64")));
    std::fs::write(&manifest, b"broken").unwrap();
    assert!(read().is_err());
    std::fs::remove_file(&manifest).unwrap();
    std::fs::write(views.join("v.intent.json"), b"broken").unwrap();
    assert!(read().is_err());

    // Not knowing protects at the check, the preview and the move.
    let mut bench = Bench::new();
    let (_, copy) = bench.pair("A", b"aaaa");
    let unknown = || -> Published { Err("unreadable".into()) };
    let files: Vec<PathBuf> = bench
        .games
        .iter()
        .map(|game| game.archive.absolute_path.clone())
        .collect();
    let scan = scan_exact_duplicates(&files, &bench.trusted(), &[], &BTreeSet::new(), None);
    let report = build_report(scan, &bench.games, &unknown());
    assert!(matches!(
        report.exact_groups[0].readiness,
        GroupQuarantineReadiness::Blocked(_)
    ));
    let group = bench.report().exact_groups.remove(0);
    let preview = bench.preview(&group).unwrap();
    assert!(
        prove_duplicate_group_now(
            &group,
            bench.temp.path(),
            &bench.library(),
            &[],
            &bench.trusted(),
            None,
            &unknown,
        )
        .is_err()
    );
    assert!(bench.apply(&preview, &unknown).is_err());
    assert!(copy.is_file());
}

#[test]
fn links_and_playlists_anywhere_in_the_library_are_read_again_for_a_retained_group() {
    let mut bench = Bench::new();
    bench.pair("A", b"aaaa");
    let (_, linked) = bench.pair("B", b"bbbbb");
    let (_, listed) = bench.pair("C", b"cccccc");
    let link = bench.add("far/away/deep/L.z64", "N64", b"link to be");
    let playlist = bench.add("far/away/deep/P.m3u", "N64", b"# empty\n");
    let (_context, mut app) = app_with(bench.report(), bench.temp.path().join("i.json"));
    let first = bench.preview(&of_size(&app, 4).unwrap()).unwrap();
    let record = bench.apply(&first, &none).unwrap();
    settle(&mut app, first, record);
    let (to_linked, to_listed) = (of_size(&app, 5).unwrap(), of_size(&app, 6).unwrap());
    let previews = [
        bench.preview(&to_linked).unwrap(),
        bench.preview(&to_listed).unwrap(),
    ];
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&linked, &link).unwrap();
    std::fs::write(&playlist, "../../../n64/C (copy 1).z64\n").unwrap();
    for (group, preview) in [&to_linked, &to_listed].into_iter().zip(&previews) {
        assert!(bench.preview(group).is_err());
        assert!(bench.apply(preview, &none).is_err());
    }
    assert!(linked.is_file() && listed.is_file());
}

#[test]
fn late_answers_and_failed_undo_leave_no_stale_result() {
    let mut bench = Bench::new();
    bench.pair("A", b"aaaa");
    bench.pair("B", b"bbbbb");
    let report = bench.report();
    let (_context, mut app) = app_with(report.clone(), bench.temp.path().join("i.json"));
    let group = of_size(&app, 4).unwrap();
    let preview = bench.preview(&group).unwrap();

    // A problem list asked for before the move, answered after it.
    let late = app
        .activity
        .queue("Problems", Route::Section(Section::Problems), false);
    app.activity.start(late);
    app.problem_summary_job = Some(late);
    let summary = super::super::problems::ProblemSummary::from_library(
        &bench.library(),
        app.duplicate_report.as_ref(),
    );
    let record = bench.apply(&preview, &none).unwrap();
    settle(&mut app, preview.clone(), record.clone());
    finish(
        &mut app,
        late,
        Ok(super::super::backend::Payload::ProblemSummary(Arc::new(
            summary,
        ))),
    );
    assert!(app.problem_summary.is_none());

    // Retained groups are not "current" to the problem list.
    let kept = super::super::problems::ProblemSummary::from_library(
        &bench.library(),
        app.duplicate_report.as_ref(),
    );
    assert!(
        kept.problems
            .iter()
            .filter(|problem| problem.id.starts_with("duplicate-"))
            .all(|problem| problem.state == super::super::problems::ProblemState::NeedsEvidence)
    );

    // An Undo that fails, and an answer for an Undo no longer expected.
    for outcome in [Err("failed".to_string()), Ok(())] {
        app.duplicate_report = Some(report.clone());
        app.repair_preview = Some(preview.clone());
        let id = app
            .activity
            .queue("Undoing", Route::Section(Section::History), false);
        app.activity.start(id);
        app.undo_generation = 1;
        match outcome {
            Err(error) => {
                app.undo_job = Some(super::super::duplicate_undo::DuplicateUndoJob {
                    id,
                    generation: 1,
                    before: record.clone(),
                    only: None,
                });
                finish(&mut app, id, Err(error));
            }
            Ok(()) => {
                app.undo_job = None;
                let result =
                    super::super::duplicate_undo::undo(record.clone(), &AtomicBool::new(false), 9);
                let answer = super::super::backend::Payload::DuplicateUndone(Box::new(result));
                finish(&mut app, id, Ok(answer));
            }
        }
        assert!(app.duplicate_report.is_none() && app.repair_preview.is_none());
    }
}

#[test]
fn a_sheet_added_beside_another_group_protects_a_retained_one() {
    let mut bench = Bench::new();
    bench.pair("A", b"aaaa");
    let (_, copy) = bench.pair("B", b"bbbbb");
    bench.add("x/one/C.z64", "N64", b"cccccc");
    bench.add("y/C.z64", "N64", b"cccccc");
    let (_context, mut app) = app_with(bench.report(), bench.temp.path().join("i.json"));
    app.library = Arc::new(bench.library());
    let first = bench.preview(&of_size(&app, 4).unwrap()).unwrap();
    let record = bench.apply(&first, &none).unwrap();
    settle(&mut app, first, record);
    let matched = app.duplicate_report.as_ref().unwrap().matched.clone();
    assert_eq!(matched.len(), 6, "also those of the group that left");

    let group = of_size(&app, 5).unwrap();
    let preview = bench.preview(&group).unwrap();
    let list = bench.temp.path().join("x/one/List.m3u");
    std::fs::write(&list, "../../n64/B (copy 1).z64\n").unwrap();
    // The button hands the worker every matched file.
    let listed = (0..2)
        .find(|at| app.duplicate_report.as_ref().unwrap().groups[*at].size_bytes == 5)
        .unwrap();
    let (requests, seen) = std::sync::mpsc::channel();
    let (_answers, rx) = std::sync::mpsc::channel();
    app.backend = super::super::backend::Backend::with_channels(requests, rx);
    app.start_duplicate_preview(listed);
    let Ok((_, super::super::backend::Command::PrepareDuplicateRepair { matched: sent, .. })) =
        seen.try_recv()
    else {
        panic!("a preview is asked for");
    };
    assert_eq!(sent, matched);
    let refused = prove_duplicate_group_now(
        &group,
        bench.temp.path(),
        &bench.library(),
        &sent,
        &bench.trusted(),
        None,
        &none,
    )
    .unwrap_err();
    assert!(refused.contains("List.m3u"), "{refused}");
    assert!(bench.apply(&preview, &none).is_err());
    assert!(copy.is_file());
}

#[test]
fn a_move_never_runs_against_a_library_that_is_being_replaced() {
    let mut bench = Bench::new();
    let (_, copy) = bench.pair("A", b"aaaa");
    let (_context, mut app) = app_with(bench.report(), bench.temp.path().join("i.json"));
    app.library = Arc::new(bench.library());
    let preview = bench.preview(&of_size(&app, 4).unwrap()).unwrap();
    let (requests, seen) = std::sync::mpsc::channel();
    let (_answers, rx) = std::sync::mpsc::channel();
    app.backend = super::super::backend::Backend::with_channels(requests, rx);

    // While the library is loading nothing can be confirmed.
    app.repair_preview = Some(preview.clone());
    app.load_job = Some(99);
    app.apply_duplicate_preview();
    assert!(app.repair_job.is_none() && seen.try_recv().is_err());

    // A move still waiting when a new library arrives is stopped.
    app.load_job = None;
    app.apply_duplicate_preview();
    let Ok((_, super::super::backend::Command::ApplyDuplicateRepair { cancel, .. })) =
        seen.try_recv()
    else {
        panic!("a move is asked for");
    };
    let id = app
        .activity
        .queue("Loading", Route::Section(Section::Duplicates), false);
    app.activity.start(id);
    app.library_loaded(id, Arc::new(bench.library()));
    assert!(cancel.load(std::sync::atomic::Ordering::Relaxed));
    let (answers, _rx) = std::sync::mpsc::channel();
    let stopped = apply_duplicate_group(
        1,
        &preview,
        &bench.library(),
        bench.trusted(),
        &cancel,
        &none,
        &answers,
    );
    assert!(stopped.is_err() && copy.is_file());
}

#[test]
fn a_group_whose_link_moved_leaves_the_report() {
    let mut bench = Bench::new();
    bench.pair("A", b"aaaa");
    bench.pair("B", b"bbbbb");
    let mut report = bench.report();
    let link = bench.temp.path().join("link");
    let at = report
        .exact_groups
        .iter()
        .position(|g| g.size_bytes == 5)
        .unwrap();
    report.exact_groups[at].members[0].linked_from = Some(link.clone());
    let rest = report
        .without_groups_holding(&HashSet::from([link]))
        .unwrap();
    assert!(rest.exact_groups.iter().all(|group| group.size_bytes == 4));
    assert_eq!(rest.exact_groups.len(), 1);
}

// --- several groups at once ---

/// One list, one confirmation: the approved groups move under one receipt and
/// after one reading of what the library depends on, a group that changed since the check is left alone and named, and
/// the whole selection goes back in one press.
#[test]
fn several_ready_groups_move_together_and_go_back_together() {
    use super::super::duplicates_bulk;
    let mut bench = Bench::new();
    for (name, body) in [
        ("Alpha", b"first body".as_slice()),
        ("Beta", b"second body..".as_slice()),
        ("Gamma", b"third body.....".as_slice()),
    ] {
        bench.pair(name, body);
    }
    let report = bench.report();
    let (context, mut app) = app_with(report, bench.temp.path().join("ignored.json"));
    let report = app.duplicate_report.clone().unwrap();
    app.duplicate_review.refresh(&report);
    let ready = app.duplicate_review.tickable_shown(&report);
    let groups: Vec<_> = report
        .exact_groups
        .iter()
        .map(|group| {
            // Whatever the page suggests, the person may have chosen.
            apply_user_choice(group, &group.members[0].path).unwrap()
        })
        .collect();
    for group in &groups {
        app.duplicate_review
            .keepers
            .insert(group.sha256.clone(), group.members[0].path.clone());
    }
    app.duplicate_review.view = None;
    app.duplicate_review.refresh(&report);
    assert!(ready.len() <= 3);
    let ready = app.duplicate_review.tickable_shown(&report);
    assert_eq!(ready.len(), 3);
    app.duplicate_review.bulk.tick_all(ready);
    let groups = app.duplicate_review.ticked_groups(&report);
    assert_eq!(groups.len(), 3);
    app.duplicate_review
        .bulk
        .open(groups.clone(), report.matched.clone());
    assert!(app.blue_confirmation_open());
    app.duplicate_review.bulk.cancel(&context);
    assert!(!app.blue_confirmation_open());

    // The second one's extra copy is no longer that copy.
    let changed = groups[1].redundant_paths[0].clone();
    std::fs::write(&changed, b"changed since the check").unwrap();
    let library = bench.library();
    let sources = [bench.temp.path().to_path_buf()];
    let journal_dir = bench.temp.path().join("journals");
    let readings = std::cell::Cell::new(0);
    let counted = || {
        readings.set(readings.get() + 1);
        none()
    };
    let ground = duplicates_bulk::Ground {
        library: &library,
        matched: &report.matched,
        sources: &sources,
        run: "one-selection",
        journal_dir: &journal_dir,
        published: &counted,
    };
    let (answers, _rx) = std::sync::mpsc::channel();
    let outcome = duplicates_bulk::apply(
        1,
        groups.clone(),
        &ground,
        &AtomicBool::new(false),
        &answers,
    )
    .unwrap();
    assert_eq!(readings.get(), 1, "one reading for the whole run");
    assert_eq!(outcome.records.len(), 1, "{outcome:?}");
    assert_eq!(outcome.groups_moved, 2);
    let receipt = &outcome.records[0].transaction;
    assert_eq!(receipt.entries.len(), 2);
    for (entry, group) in receipt.entries.iter().zip([&groups[0], &groups[2]]) {
        assert_eq!(
            archivefs_core::repair::kept_copy_of(entry).as_deref(),
            group.recommendation.retained_path()
        );
    }
    assert_eq!(outcome.refused.len(), 1);
    assert_eq!(outcome.failed, None);
    assert!(changed.exists());
    for group in [&groups[0], &groups[2]] {
        assert!(group.recommendation.retained_path().unwrap().exists());
        assert!(!group.redundant_paths[0].exists());
    }

    // Stopped before it started: nothing is touched, everything is counted.
    let stopped = duplicates_bulk::apply(
        2,
        vec![groups[1].clone()],
        &ground,
        &AtomicBool::new(true),
        &answers,
    )
    .unwrap();
    assert!(stopped.stopped && stopped.records.is_empty());
    assert_eq!(stopped.not_reached, 1);

    let id = app
        .activity
        .queue("Moving", Route::Section(Section::Duplicates), true);
    app.activity.start(id);
    app.repair_job = Some(id);
    app.duplicate_groups_applied(id, outcome);
    let said = app.repair_result.clone().unwrap();
    assert!(said.contains("2 file(s) of 2 group(s)"), "{said}");
    assert!(said.contains("1 group(s) no longer passed"), "{said}");
    assert!(app.repair_job.is_none() && app.duplicate_report.is_none());
    assert_eq!(app.repair_history.len(), 1);
    let shown = crate::gui_v2::tests::text(&crate::gui_v2::tests::frame(
        &context,
        &mut app,
        [1280.0, 1600.0],
    ));
    assert!(
        shown
            .iter()
            .any(|line| line.contains("Put the last selection back (2 files)")),
        "{shown:?}"
    );
}

/// An emulator whose saves nobody can look through appeared after the check:
/// the group still says nothing about it, and yet no copy moves.
#[test]
fn a_group_checked_before_a_new_emulator_appeared_does_not_move() {
    use super::super::duplicates_bulk;
    use archivefs_core::repair::duplicate_saves::SavePlaces;
    let mut bench = Bench::new();
    bench.pair("Alpha", b"first body");
    let report = bench.report();
    let group = &report.exact_groups[0];
    let stale = apply_user_choice(group, &group.members[0].path).unwrap();
    assert!(stale.members.iter().all(|m| m.saves_unchecked.is_none()));
    assert!(bench.preview(&stale).is_ok());

    let set = |unchecked: &[&str]| {
        let places = SavePlaces {
            unchecked: unchecked.iter().map(|name| (*name).to_owned()).collect(),
            ..SavePlaces::default()
        };
        TEST_SAVE_PLACES.with(|slot| *slot.borrow_mut() = Arc::new(places));
    };
    set(&["mGBA"]);
    let why = bench.preview(&stale).err().unwrap();
    assert!(why.contains("could not check its saves: mGBA"), "{why}");

    // Checked again, the page says so: it can go alone, never with others.
    let mut told = stale.clone();
    for member in &mut told.members {
        member.saves_unchecked = Some("mGBA".into());
    }
    assert!(bench.preview(&told).is_ok());
    let doubt = saves_doubt(&told).unwrap();
    assert!(doubt.contains("mGBA could not be checked"), "{doubt}");
    assert_eq!(saves_doubt(&stale), None);
    let library = bench.library();
    let sources = [bench.temp.path().to_path_buf()];
    let journal_dir = bench.temp.path().join("journals");
    let ground = duplicates_bulk::Ground {
        library: &library,
        matched: &report.matched,
        sources: &sources,
        run: "one-selection",
        journal_dir: &journal_dir,
        published: &none,
    };
    let (answers, _rx) = std::sync::mpsc::channel();
    let cancel = AtomicBool::new(false);
    let groups = vec![stale.clone(), told];
    let outcome = duplicates_bulk::apply(1, groups, &ground, &cancel, &answers).unwrap();
    assert!(outcome.records.is_empty(), "{outcome:?}");
    assert_eq!(outcome.refused.len(), 2);
    assert!(stale.members.iter().all(|member| member.path.exists()));
    set(&[]);
}

#[test]
fn the_file_with_its_whole_catalogue_name_is_suggested_over_one_with_another_name() {
    let mut bench = Bench::new();
    let right = bench.add("Game (World).gb", "gb", b"cartridge");
    let other = bench.add("Game.gb", "gb", b"cartridge");
    let none = bench.report();
    assert_eq!(none.exact_groups[0].recommendation.retained_path(), None);
    for game in &mut bench.games {
        game.verified_content = Some(Box::new(super::super::library::VerifiedContent {
            names: vec!["Game (World)".into()],
            sha1: None,
            sha256: None,
        }));
    }
    let report = bench.report();
    let group = &report.exact_groups[0];
    assert_eq!(group.recommendation.retained_path(), Some(right.as_path()));
    assert_eq!(group.redundant_paths, [other]);
}

#[test]
fn the_only_listed_copy_is_suggested_and_never_moved() {
    let mut bench = Bench::new();
    let listed = bench.add("gb/a/Game.gb", "gb", b"cartridge");
    let other = bench.add("gb/b/Game.gb", "gb", b"cartridge");
    let list = bench.temp.path().join("gb/gamelist.xml");
    let entry = |name: &str| format!("<game><path>./{name}</path></game>");
    std::fs::write(
        &list,
        format!("<gameList>{}</gameList>", entry("a/Game.gb")),
    )
    .unwrap();
    let group = bench.report().exact_groups.remove(0);
    assert_eq!(group.recommendation.retained_path(), Some(listed.as_path()));
    assert!(group.recommendation.reason().contains("game list"));
    let wrong = apply_user_choice(&group, &other).unwrap();
    assert!(wrong.readiness != GroupQuarantineReadiness::Safe);
    // The list changed after the check: the last look says so.
    let all: BTreeSet<PathBuf> = [listed, other].into();
    assert_eq!(list_refusal(&group, &front_end_lists(&all)), None);
    std::fs::write(
        &list,
        format!("<gameList>{}</gameList>", entry("b/Game.gb")),
    )
    .unwrap();
    let refused = list_refusal(&group, &front_end_lists(&all)).unwrap();
    assert!(refused.contains("gamelist.xml"), "{refused}");
}

#[test]
fn the_receipts_of_one_selection_are_one_history_row_and_one_undo() {
    use super::super::{duplicates_bulk, history_view};
    let mut bench = Bench::new();
    for (name, body) in [
        ("Alpha", b"first body".as_slice()),
        ("Beta", b"second body..".as_slice()),
        ("Gamma", b"third body.....".as_slice()),
    ] {
        bench.pair(name, body);
    }
    let report = bench.report();
    let library = bench.library();
    let sources = [bench.temp.path().to_path_buf()];
    let journal_dir = bench.temp.path().join("journals");
    let none = || Ok(Default::default());
    let (answers, _rx) = std::sync::mpsc::channel();
    let move_one = |index: usize, run: &str| {
        let group = &report.exact_groups[index];
        let ground = duplicates_bulk::Ground {
            library: &library,
            matched: &report.matched,
            sources: &sources,
            run,
            journal_dir: &journal_dir,
            published: &none,
        };
        let chosen = apply_user_choice(group, &group.members[0].path).unwrap();
        duplicates_bulk::apply(1, vec![chosen], &ground, &Default::default(), &answers)
            .unwrap()
            .records
            .remove(0)
    };
    let mut history = vec![move_one(0, "b"), move_one(1, "b"), move_one(2, "a")];
    let rows = |history: &[DuplicateRepairRecord]| {
        history_view::build_entries(
            &history_view::HistorySources {
                quarantine: history,
                playing_library: &[],
                organisation: &[],
                mame: &[],
                evidence: &[],
            },
            None,
        )
    };
    let shown = rows(&history);
    assert_eq!(shown.len(), 2);
    let whole = shown
        .iter()
        .find(|row| row.transaction.entries.len() == 2)
        .unwrap();
    assert_eq!(whole.undo, history_view::UndoStatus::Available);
    assert_eq!(duplicates_bulk::still_aside(&history, "b").len(), 2);

    // One receipt is back: the row says so, and its Undo goes on with the rest.
    let first = duplicates_bulk::still_aside(&history, "b")[0]
        .transaction_id
        .clone();
    let at = history
        .iter()
        .position(|one| one.transaction.transaction_id == first)
        .unwrap();
    let undone = super::super::duplicate_undo::undo(history[at].clone(), &Default::default(), 1);
    assert!(undone.outcome.is_ok());
    history[at] = undone.record;
    let left = duplicates_bulk::still_aside(&history, "b");
    assert_eq!(left.len(), 1);
    let shown = rows(&history);
    let whole = shown
        .iter()
        .find(|row| row.transaction.entries.len() == 2)
        .unwrap();
    assert_eq!(whole.transaction_id, left[0].transaction_id);
    assert_eq!(
        whole.outcome,
        history_view::Outcome::Quarantine {
            still: 1,
            back: 1,
            gone: 0
        }
    );
    // Read from the receipts, so also after a restart.
    assert!(duplicates_bulk::last_selection(&history).is_some());

    // With the last one done, the page asks once for the library again.
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library_reload_wanted = false;
    app.put_back_next();
    assert!(app.library_reload_wanted);
}

#[test]
fn one_file_of_a_receipt_is_put_back_and_the_rest_stays_in_quarantine() {
    use super::super::{duplicate_undo, duplicates_bulk, quarantine_page};
    let mut bench = Bench::new();
    bench.pair("Alpha", b"first body");
    bench.pair("Beta", b"second body..");
    let report = bench.report();
    let library = bench.library();
    let sources = [bench.temp.path().to_path_buf()];
    let none = || Ok(Default::default());
    let ground = duplicates_bulk::Ground {
        library: &library,
        matched: &report.matched,
        sources: &sources,
        run: "one",
        journal_dir: &bench.temp.path().join("journals"),
        published: &none,
    };
    let groups = report
        .exact_groups
        .iter()
        .map(|group| apply_user_choice(group, &group.members[0].path).unwrap())
        .collect();
    let (answers, _rx) = std::sync::mpsc::channel();
    let mut history = duplicates_bulk::apply(1, groups, &ground, &Default::default(), &answers)
        .unwrap()
        .records;
    assert_eq!(history.len(), 1);
    let all = quarantine_page::aside(&history);
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|one| one.kept.is_some() && one.now.exists()));

    let wanted = quarantine_page::by_receipt(&all, &[all[0].now.clone()].into());
    assert_eq!(wanted.len(), 1);
    let (_, only) = wanted[0].clone();
    assert_eq!(only.as_ref().map(BTreeSet::len), Some(1));
    let undone = duplicate_undo::undo_only(history.remove(0), only, &Default::default(), 1);
    assert!(undone.outcome.is_ok(), "{:?}", undone.outcome);
    assert!(all[0].from.exists() && !all[0].now.exists());
    assert!(!all[1].from.exists() && all[1].now.exists());

    // The other one is still offered, and goes back the same way.
    let history = vec![undone.record];
    let left = quarantine_page::aside(&history);
    assert_eq!(left, [all[1].clone()]);
    let wanted = quarantine_page::by_receipt(&left, &[left[0].now.clone()].into());
    assert_eq!(wanted[0].1, None);
    let undone = duplicate_undo::undo_only(history[0].clone(), None, &Default::default(), 2);
    assert!(undone.record.transaction.is_fully_rolled_back());
    assert!(all[1].from.exists());
}

#[test]
fn the_listed_copy_stays_over_a_better_name_and_lists_left_behind_are_said() {
    let mut bench = Bench::new();
    let (good, marked) = bench.pair("Alpha", b"cartridge");
    let entry = |path: &Path| {
        let name = path.file_name().unwrap().to_string_lossy();
        format!("<game><path>./{name}</path></game>")
    };
    let folder = good.parent().unwrap().to_path_buf();
    std::fs::write(
        folder.join("gamelist.xml"),
        format!("<gameList>{}{}</gameList>", entry(&good), entry(&marked)),
    )
    .unwrap();
    // Both are listed: the name decides, and the question says what is left.
    let group = bench.report().exact_groups.remove(0);
    assert_eq!(group.recommendation.retained_path(), Some(good.as_path()));
    let said = lists_left_behind(std::slice::from_ref(&group)).join(" ");
    assert!(said.starts_with("1 of these files"), "{said}");
    assert!(said.contains("gamelist.xml") && said.contains("show as missing"));
    // Another list knows only the copy with the worse name.
    std::fs::write(
        folder.join("metadata.pegasus.txt"),
        format!(
            "game: Alpha\nfile: {}\n",
            marked.file_name().unwrap().to_string_lossy()
        ),
    )
    .unwrap();
    let group = bench.report().exact_groups.remove(0);
    assert_eq!(group.recommendation.retained_path(), Some(marked.as_path()));
    assert!(group.recommendation.reason().contains("better name"));
}

#[test]
fn bios_files_are_kept_whatever_their_copies() {
    let mut bench = Bench::new();
    bench.add("gb/[BIOS] Boot ROM (World).gb", "gb", b"start");
    bench.add("gb/[BIOS] Boot ROM (World) (copy 1).gb", "gb", b"start");
    bench.add("ps1/bios/scph1001.bin", "ps1", b"another start");
    bench.add("ps1/scph1001.bin", "ps1", b"another start");
    bench.pair("Biosphere", b"a game");
    let report = bench.report();
    assert_eq!(report.exact_groups.len(), 3);
    for group in &report.exact_groups {
        let bios = group.members.iter().any(|member| is_bios(&member.path));
        let blocked = matches!(group.readiness, GroupQuarantineReadiness::Blocked(_));
        assert_eq!(bios, blocked, "{:?}", group.members[0].path);
    }
}

#[test]
fn a_file_removed_for_good_frees_space_and_the_rest_can_still_come_back() {
    use super::super::{duplicate_undo, duplicates_bulk, history_view, quarantine_page};
    let mut bench = Bench::new();
    bench.pair("Alpha", b"first body");
    bench.pair("Beta", b"second body..");
    let report = bench.report();
    let library = bench.library();
    let sources = [bench.temp.path().to_path_buf()];
    let none = || Ok(Default::default());
    let ground = duplicates_bulk::Ground {
        library: &library,
        matched: &report.matched,
        sources: &sources,
        run: "one",
        journal_dir: &bench.temp.path().join("journals"),
        published: &none,
    };
    let groups = report
        .exact_groups
        .iter()
        .map(|group| apply_user_choice(group, &group.members[0].path).unwrap())
        .collect();
    let (answers, _rx) = std::sync::mpsc::channel();
    let history = duplicates_bulk::apply(1, groups, &ground, &Default::default(), &answers)
        .unwrap()
        .records;
    let all = quarantine_page::aside(&history);
    let wanted = vec![(history[0].clone(), [all[0].now.clone()].into())];
    let gone = quarantine_page::remove(2, wanted, &sources, &Default::default(), &answers);
    assert!(!all[0].now.exists() && all[1].now.exists());
    assert!(all[0].kept.as_ref().unwrap().exists());

    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.repair_history = history.into();
    let id = app
        .activity
        .queue("Removing", Route::Section(Section::Duplicates), true);
    app.quarantined_removed(id, gone);
    assert_eq!(quarantined(&app.repair_history).1, 1);
    let (freed, files) = quarantine_page::removed_so_far(&app.repair_history);
    assert!(files == 1 && freed > 0);
    assert!(
        app.repair_result
            .as_ref()
            .unwrap()
            .contains("1 file(s) removed for good")
    );
    assert_eq!(
        quarantine_page::aside(&app.repair_history),
        [all[1].clone()]
    );
    let rows = history_view::build_entries(
        &history_view::HistorySources {
            quarantine: &app.repair_history,
            playing_library: &[],
            organisation: &[],
            mame: &[],
            evidence: &[],
        },
        None,
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].outcome.label(),
        "1 still in quarantine, 1 removed for good"
    );
    assert_eq!(rows[0].undo, history_view::UndoStatus::Available);

    let record = app.repair_history.remove(0);
    let undone = duplicate_undo::undo(record, &Default::default(), 1);
    assert!(undone.outcome.is_ok(), "{:?}", undone.outcome);
    assert!(all[1].from.exists() && !all[0].from.exists());
    let record = undone.record;
    assert!(quarantine_page::aside(std::slice::from_ref(&record)).is_empty());
    assert_eq!(quarantine_page::removed_so_far(&[record]).1, 1);
}

#[test]
fn dropped_results_are_looked_up_again_and_found_ones_come_before_another_search() {
    let mut bench = Bench::new();
    bench.add("a/Game.z64", "N64", b"nintendo");
    bench.add("b/Game.z64", "N64", b"nintendo");
    let saved = bench.temp.path().join(IGNORE_FILE);
    let (context, mut app) = app_with(bench.report(), saved);
    let strings = text(&frame(&context, &mut app, SIZE));
    let at = |wanted: &str| strings.iter().position(|s| s.starts_with(wanted));
    let groups = at("All groups (1)").expect("the groups are listed");
    assert!(at("Same game, different format").is_none_or(|other| groups < other));

    app.duplicate_review.asked_known = true;
    app.forget_duplicate_results();
    assert!(app.duplicate_report.is_none());
    assert!(!app.duplicate_review.asked_known);
}

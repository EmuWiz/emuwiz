//! Games that trade names: real files, a disposable library and its journals.
use super::*;
use crate::dat::rom_organisation::game_rename::{
    RetroArchSaveLocations, apply_game_rename_batch, undo_rename_group, undo_rename_groups,
};
use std::collections::BTreeMap;

struct Ring {
    temp: tempfile::TempDir,
    db: Database,
    folder: PathBuf,
}

impl Ring {
    /// Files named as `names`, each holding its own name as content.
    fn new(names: &[&str]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        let folder = root.join("nes");
        std::fs::create_dir_all(&folder).unwrap();
        let mut db = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let source = db.list_source_folders().unwrap()[0].id;
        for name in names {
            let path = folder.join(name);
            std::fs::write(&path, format!("content of {name}")).unwrap();
            let archive = crate::Archive::from_path_in_root(&path, &root).unwrap();
            let id = db
                .upsert_archive(source, &root, &archive)
                .unwrap()
                .archive_id;
            db.set_manual_platform(id, "nes").unwrap();
        }
        Self { temp, db, folder }
    }

    fn journal(&self) -> PathBuf {
        self.temp.path().join("journal")
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    /// Every file of the folder with its content.
    fn listing(&self) -> BTreeMap<String, String> {
        std::fs::read_dir(&self.folder)
            .unwrap()
            .flatten()
            .map(|entry| {
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    std::fs::read_to_string(entry.path()).unwrap(),
                )
            })
            .collect()
    }

    /// Previews of a ring: file `i` is to take the name of file `i + 1`.
    fn previews(&self, names: &[&str]) -> Vec<GameRenamePreview> {
        self.previews_of(names, &uuid_like())
    }

    fn previews_of(&self, names: &[&str], ring: &str) -> Vec<GameRenamePreview> {
        let ring = ring.to_string();
        (0..names.len())
            .map(|i| {
                let source = self.path(names[i]);
                let destination = self.path(names[(i + 1) % names.len()]);
                preview_in_ring(
                    &self.db,
                    &source,
                    &destination,
                    SwapRole {
                        ring: ring.clone(),
                        index: i,
                        size: names.len(),
                        seen: FileStamp::of(&source).unwrap(),
                    },
                    1,
                    &RetroArchSaveLocations::default(),
                )
                .unwrap()
            })
            .collect()
    }

    fn apply(&self, previews: &[GameRenamePreview]) -> Result<Vec<String>, String> {
        self.apply_in_chunks(previews, 1000)
    }

    fn apply_in_chunks(
        &self,
        previews: &[GameRenamePreview],
        chunk: usize,
    ) -> Result<Vec<String>, String> {
        let refs: Vec<&GameRenamePreview> = previews.iter().collect();
        let applied = apply_rings(
            &refs,
            &self.db,
            &self.journal(),
            &RetroArchSaveLocations::default(),
            chunk,
            &AtomicBool::new(false),
            Hooks {
                parent: "apply-test",
                after_batch: &mut |_| {},
                progress: &mut |_| {},
            },
        );
        match applied
            .results
            .iter()
            .find_map(|(_, result)| result.as_ref().err())
        {
            Some(why) => Err(why.clone()),
            None => Ok(applied.ids),
        }
    }
}

fn uuid_like() -> String {
    format!("ring-{}", std::process::id())
}

fn path(name: &str) -> PathBuf {
    PathBuf::from("/g").join(name)
}

fn wish(from: &str, to: &str) -> (PathBuf, PathBuf) {
    (path(from), path(to))
}

#[test]
fn rings_are_found_among_wishes_and_nothing_else_is_one() {
    // Two swaps, a ring of three, a chain that ends at a free name, a file
    // that waits for a ring without being in it.
    let wishes = [
        wish("a", "b"),
        wish("b", "a"),
        wish("c", "d"),
        wish("d", "e"),
        wish("e", "c"),
        wish("f", "g"),
        wish("g", "free"),
        wish("h", "a"),
    ];
    let mut found = rings(&wishes);
    found.sort();
    assert_eq!(found, [vec![0, 1], vec![2, 3, 4]]);
    assert!(rings(&[wish("x", "y")]).is_empty());
    assert!(rings(&[]).is_empty());
}

#[test]
fn a_ring_starts_at_its_smallest_path_whatever_the_order_given() {
    let wishes = [wish("c", "a"), wish("b", "c"), wish("a", "b")];
    assert_eq!(rings(&wishes), [vec![2, 1, 0]]);
}

#[test]
fn a_ring_is_renamed_in_steps_that_each_have_a_free_name() {
    let ring = [wish("a", "b"), wish("b", "c"), wish("c", "a")];
    let steps = steps(&ring, &path("tmp"));
    assert_eq!(
        steps,
        [
            wish("a", "tmp"),
            wish("c", "a"),
            wish("b", "c"),
            wish("tmp", "b")
        ]
    );
    // Played on a set of names, no step meets a taken name.
    let mut names: std::collections::BTreeSet<PathBuf> = ["a", "b", "c"].map(path).into();
    for (from, to) in steps {
        assert!(names.remove(&from), "{from:?} is there");
        assert!(names.insert(to.clone()), "{to:?} was free");
    }
}

#[test]
fn two_games_swap_names_with_one_undo() {
    let lib = Ring::new(&["Game [a].nes", "Game [a2].nes"]);
    let before = lib.listing();
    let previews = lib.previews(&["Game [a].nes", "Game [a2].nes"]);
    assert_eq!(lib.listing(), before, "a preview changes nothing");
    let ids = lib.apply(&previews).unwrap();
    assert_eq!(ids.len(), 3, "two games, one free name between");
    assert_eq!(
        lib.listing(),
        BTreeMap::from([
            ("Game [a].nes".into(), "content of Game [a2].nes".into()),
            ("Game [a2].nes".into(), "content of Game [a].nes".into()),
        ])
    );
    assert!(
        note_folder(&lib.journal())
            .read_dir()
            .is_ok_and(|mut left| left.next().is_none()),
        "the note is gone"
    );
    // One Undo from any step puts every name back.
    undo_rename_group(&lib.journal(), &ids[0], &AtomicBool::new(false)).unwrap();
    assert_eq!(lib.listing(), before);
    // The library follows the files each way.
    let id = lib
        .db
        .find_archive_id_by_absolute_path(&lib.path("Game [a].nes"));
    assert!(id.unwrap().is_some());
}

/// Each game's scan note goes round with it, also when a file that is gone
/// left a note at the free name the swap passes through.
#[test]
fn a_swap_and_its_undo_pass_a_left_over_scan_note_at_the_free_name() {
    let names = ["Game [a].nes", "Game [a2].nes"];
    let lib = Ring::new(&names);
    let sql = rusqlite::Connection::open(lib.db.path()).unwrap();
    let note = |place: &str, mark: i64| {
        sql.execute("INSERT INTO scan_fingerprints(source_folder_id,relative_path,size_bytes,modified_time_ns,archive_kind,display_name,normalized_name,scanner_version,parser_version,cache_version,updated_at) SELECT id,?1,1,?2,'direct_game_image','noted','noted','scanner','parser',1,'original' FROM source_folders", rusqlite::params![place.as_bytes(), mark]).unwrap();
    };
    let notes = || -> Vec<(String, i64)> {
        let mut stmt = sql.prepare("SELECT CAST(relative_path AS TEXT),modified_time_ns FROM scan_fingerprints ORDER BY modified_time_ns").unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    note("nes/Game [a].nes", 1);
    note("nes/Game [a2].nes", 2);
    let (before, noted) = (lib.listing(), notes());
    let ids = lib.apply(&lib.previews(&names)).unwrap();
    assert_eq!(
        notes(),
        [
            ("nes/Game [a2].nes".to_string(), 1),
            ("nes/Game [a].nes".to_string(), 2),
        ]
    );
    let record = crate::dat::rename_apply::read_journal(
        &crate::dat::rename_apply::journal_path(&lib.journal(), &ids[0]).unwrap(),
    )
    .unwrap();
    let free = record.entries[0].destination_path.file_name().unwrap();
    note(&format!("nes/{}", free.to_string_lossy()), 3);
    undo_rename_group(&lib.journal(), &ids[0], &AtomicBool::new(false)).unwrap();
    assert_eq!(lib.listing(), before);
    assert_eq!(notes(), noted);
}

#[test]
fn three_games_in_a_ring_take_each_others_names_and_undo_restores_them() {
    let names = ["T [a].nes", "T [a2].nes", "T [a3].nes"];
    let lib = Ring::new(&names);
    let before = lib.listing();
    let ids = lib.apply(&lib.previews(&names)).unwrap();
    assert_eq!(ids.len(), 4);
    let after = lib.listing();
    assert_eq!(after.len(), 3, "no file lost, no name twice");
    // Each game took the name of the next: the first one's name is now the
    // last one's file.
    assert_eq!(after["T [a2].nes"], "content of T [a].nes");
    assert_eq!(after["T [a3].nes"], "content of T [a2].nes");
    assert_eq!(after["T [a].nes"], "content of T [a3].nes");
    undo_rename_group(&lib.journal(), &ids[3], &AtomicBool::new(false)).unwrap();
    assert_eq!(lib.listing(), before);
}

/// A crash after `step` steps, then the settling that follows a restart.
fn crash_after(names: &[&str], step: usize) {
    let lib = Ring::new(names);
    let before = lib.listing();
    let previews = lib.previews(names);
    CRASH_AFTER.with(|crash| crash.set(Some(step)));
    let stopped = lib.apply(&previews);
    CRASH_AFTER.with(|crash| crash.set(None));
    assert!(stopped.is_err(), "step {step}");
    // Whatever moment it stopped at: every file is there once, under one name.
    let middle = lib.listing();
    assert_eq!(middle.len(), names.len(), "step {step}: {middle:?}");
    let mut contents: Vec<&String> = middle.values().collect();
    contents.sort();
    let mut expected: Vec<&String> = before.values().collect();
    expected.sort();
    assert_eq!(contents, expected, "step {step}: no file lost");
    assert!(
        note_path_exists(&lib),
        "step {step}: a ring left part-way is on record"
    );
    let settled = settle(&lib.journal(), false, false, None);
    assert_eq!(settled.len(), 1, "step {step}");
    if step == names.len() + 1 {
        assert!(matches!(settled[0], Settled::Finished(_)), "{settled:?}");
        assert_ne!(lib.listing(), before);
    } else {
        assert!(
            matches!(settled[0], Settled::PutBack(_)),
            "step {step}: {settled:?}"
        );
        assert_eq!(lib.listing(), before, "step {step}: every name is back");
    }
    assert!(!note_path_exists(&lib), "step {step}: settled once");
    assert!(settle(&lib.journal(), false, false, None).is_empty());
}

fn note_path_exists(lib: &Ring) -> bool {
    note_folder(&lib.journal())
        .read_dir()
        .is_ok_and(|mut found| found.next().is_some())
}

#[test]
fn a_crash_at_any_step_of_a_swap_leaves_every_file_once_and_is_put_back() {
    for step in 1..=3 {
        crash_after(&["S [a].nes", "S [a2].nes"], step);
    }
}

#[test]
fn a_crash_at_any_step_of_a_ring_of_three_is_put_back() {
    for step in 1..=4 {
        crash_after(&["R [a].nes", "R [a2].nes", "R [a3].nes"], step);
    }
}

#[test]
fn a_game_changed_after_the_preview_stops_the_whole_ring_before_anything_moves() {
    let lib = Ring::new(&["C [a].nes", "C [a2].nes"]);
    let previews = lib.previews(&["C [a].nes", "C [a2].nes"]);
    std::fs::write(lib.path("C [a2].nes"), "edited in between and longer").unwrap();
    let before = lib.listing();
    let why = lib.apply(&previews).unwrap_err();
    assert!(why.contains("changed after it was checked"), "{why}");
    assert_eq!(lib.listing(), before);
    assert!(!note_path_exists(&lib));
}

#[test]
fn a_ring_with_a_game_left_out_is_refused() {
    let lib = Ring::new(&["L [a].nes", "L [a2].nes"]);
    let previews = lib.previews(&["L [a].nes", "L [a2].nes"]);
    let before = lib.listing();
    let why = lib.apply(&previews[..1]).unwrap_err();
    assert!(why.contains("must all be renamed together"), "{why}");
    assert_eq!(lib.listing(), before);
}

#[test]
fn a_playlist_that_names_a_game_of_the_ring_stops_it_before_anything_moves() {
    let lib = Ring::new(&["P [a].nes", "P [a2].nes"]);
    let previews = lib.previews(&["P [a].nes", "P [a2].nes"]);
    std::fs::write(lib.path("P.m3u"), "P [a].nes\n").unwrap();
    let before = lib.listing();
    let why = lib.apply(&previews).unwrap_err();
    assert!(why.contains("Nothing was changed"), "{why}");
    assert_eq!(lib.listing(), before);
    assert!(!note_path_exists(&lib));
}

#[test]
fn a_preview_of_a_swap_is_never_applied_by_the_one_batch_apply() {
    let lib = Ring::new(&["B [a].nes", "B [a2].nes"]);
    let previews = lib.previews(&["B [a].nes", "B [a2].nes"]);
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    let before = lib.listing();
    let why = apply_game_rename_batch(
        &refs,
        &approval,
        &lib.db,
        &lib.journal(),
        &AtomicBool::new(false),
        &RetroArchSaveLocations::default(),
    )
    .map(|_| ())
    .unwrap_err();
    assert!(why.contains("swaps names"), "{why}");
    assert_eq!(lib.listing(), before);
}

#[test]
fn the_notes_of_rings_are_beside_the_journal_folder_not_in_it() {
    let lib = Ring::new(&["N [a].nes", "N [a2].nes"]);
    CRASH_AFTER.with(|crash| crash.set(Some(1)));
    let _ = lib.apply(&lib.previews(&["N [a].nes", "N [a2].nes"]));
    CRASH_AFTER.with(|crash| crash.set(None));
    let (_, problems) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    assert!(problems.is_empty(), "{problems:?}");
    assert!(note_folder(&lib.journal()).starts_with(lib.temp.path()));
    assert_ne!(note_folder(&lib.journal()), lib.journal());
}

/// A swap and a ring of three in one folder, previewed as two rings.
fn two_rings(lib: &Ring) -> Vec<GameRenamePreview> {
    let mut previews = lib.previews_of(&["W [a].nes", "W [a2].nes"], "ring-one");
    previews.extend(lib.previews_of(&["X [a].nes", "X [a2].nes", "X [a3].nes"], "ring-two"));
    previews
}

const TWO_RINGS: [&str; 5] = [
    "W [a].nes",
    "W [a2].nes",
    "X [a].nes",
    "X [a2].nes",
    "X [a3].nes",
];

#[test]
fn rings_of_different_lengths_are_renamed_in_rounds_and_undone_with_one_undo() {
    for (chunk, batches) in [(1000, 4), (1, 7)] {
        let lib = Ring::new(&TWO_RINGS);
        let before = lib.listing();
        let ids = lib.apply_in_chunks(&two_rings(&lib), chunk).unwrap();
        assert_eq!(ids.len(), batches, "chunk {chunk}");
        let after = lib.listing();
        assert_eq!(after.len(), 5, "no file lost, no name twice");
        assert_eq!(after["W [a].nes"], "content of W [a2].nes");
        assert_eq!(after["W [a2].nes"], "content of W [a].nes");
        assert_eq!(after["X [a2].nes"], "content of X [a].nes");
        assert_eq!(after["X [a].nes"], "content of X [a3].nes");
        undo_rename_group(&lib.journal(), &ids[0], &AtomicBool::new(false)).unwrap();
        assert_eq!(lib.listing(), before, "chunk {chunk}");
    }
}

#[test]
fn a_crash_in_the_middle_of_two_rings_puts_every_name_back() {
    for step in 1..=3 {
        let lib = Ring::new(&TWO_RINGS);
        let before = lib.listing();
        let previews = two_rings(&lib);
        CRASH_AFTER.with(|crash| crash.set(Some(step)));
        let stopped = lib.apply(&previews);
        CRASH_AFTER.with(|crash| crash.set(None));
        assert!(stopped.is_err());
        assert_eq!(lib.listing().len(), 5, "step {step}: every file once");
        let settled = settle(&lib.journal(), false, false, None);
        assert!(matches!(settled[..], [Settled::PutBack(_)]), "{settled:?}");
        assert_eq!(lib.listing(), before, "step {step}");
    }
}

#[test]
fn a_ring_that_changed_is_left_out_and_the_other_ring_is_renamed() {
    let lib = Ring::new(&TWO_RINGS);
    let previews = two_rings(&lib);
    std::fs::write(lib.path("X [a2].nes"), "edited, so a different file").unwrap();
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let applied = apply_rings(
        &refs,
        &lib.db,
        &lib.journal(),
        &RetroArchSaveLocations::default(),
        1000,
        &AtomicBool::new(false),
        Hooks {
            parent: "apply-test",
            after_batch: &mut |_| {},
            progress: &mut |_| {},
        },
    );
    let ok = |name: &str| {
        applied
            .results
            .iter()
            .find(|(path, _)| path.ends_with(name))
            .is_some_and(|(_, result)| result.is_ok())
    };
    assert!(ok("W [a].nes") && ok("W [a2].nes"));
    assert!(!ok("X [a].nes") && !ok("X [a2].nes") && !ok("X [a3].nes"));
    let after = lib.listing();
    assert_eq!(after["W [a2].nes"], "content of W [a].nes");
    assert_eq!(after["X [a].nes"], "content of X [a].nes", "left as it was");
    assert_eq!(applied.net_moves.len(), 2);
}

/// The window test (kill by process id after the first step, then a start):
/// the program that was renaming is gone, so the start settles it; one that
/// is still running is left alone.
#[test]
fn a_swap_of_a_program_that_is_gone_is_settled_at_start_and_one_running_is_not() {
    let names = ["S [a].nes", "S [a2].nes", "S [a3].nes"];
    let lib = Ring::new(&names);
    let before = lib.listing();
    let previews = lib.previews(&names);
    CRASH_AFTER.with(|crash| crash.set(Some(1)));
    assert!(lib.apply(&previews).is_err());
    CRASH_AFTER.with(|crash| crash.set(None));
    assert_ne!(lib.listing(), before, "left part-way");
    let note = std::fs::read_dir(note_folder(&lib.journal()))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    // A program is still running it (it holds the lock): left alone.
    let running = take(&lib.journal(), &group_of(&note)).unwrap();
    assert!(settle_unfinished(&lib.journal()).is_empty());
    assert_ne!(lib.listing(), before);
    drop(running);
    // The program that wrote it is gone: nobody holds the lock.
    let settled = settle_unfinished(&lib.journal());
    assert!(
        matches!(settled.as_slice(), [Settled::PutBack(_)]),
        "{settled:?}"
    );
    assert_eq!(lib.listing(), before, "every name is back");
}

/// A rename the person was offered a choice about on the Rename Games card is
/// not put back behind their back when EmuWiz starts; once they have chosen,
/// it is settled.
#[test]
fn a_ring_whose_rename_waits_on_the_card_is_settled_only_after_the_choice() {
    let names = ["C [a].nes", "C [a2].nes", "C [a3].nes"];
    let lib = Ring::new(&names);
    let before = lib.listing();
    let previews = lib.previews(&names);
    CRASH_AFTER.with(|crash| crash.set(Some(2)));
    assert!(lib.apply(&previews).is_err());
    CRASH_AFTER.with(|crash| crash.set(None));
    let middle = lib.listing();
    assert_ne!(middle, before, "left part-way");
    let note = std::fs::read_dir(note_folder(&lib.journal()))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let group = group_of(&note);
    // The run's request is open: the card offers Undo it / Leave it.
    super::super::bulk_request::BulkRequest::new(group.clone(), &previews)
        .save(&lib.journal())
        .unwrap();
    let waiting = settle_unfinished(&lib.journal());
    assert!(
        matches!(waiting.as_slice(), [Settled::Waiting(..)]),
        "{waiting:?}"
    );
    assert_eq!(lib.listing(), middle, "nothing changed before the choice");
    assert!(note_path_exists(&lib), "the ring stays on record");
    // The person chose: the ring is settled.
    let settled = settle_after_choice(&lib.journal(), &group);
    assert!(
        matches!(settled.as_slice(), [Settled::PutBack(_)]),
        "{settled:?}"
    );
    assert_eq!(lib.listing(), before, "every name is back");
    assert!(!note_path_exists(&lib));
}

fn group_of(note: &Path) -> String {
    note.file_stem().unwrap().to_string_lossy().into_owned()
}

/// What the owner reads in History and in the Undo preview: three rings of
/// three games are nine games, with no temporary name anywhere, and every one
/// of them goes back. The journal itself is untouched.
#[test]
fn three_rings_of_three_read_as_nine_games_with_no_temporary_names() {
    use crate::dat::rename_apply::model::EntryState;
    let sets: [[&str; 3]; 3] = [
        ["A [a].nes", "A [a2].nes", "A [a3].nes"],
        ["B [a].nes", "B [a2].nes", "B [a3].nes"],
        ["C [a].nes", "C [a2].nes", "C [a3].nes"],
    ];
    let all: Vec<&str> = sets.iter().flatten().copied().collect();
    let lib = Ring::new(&all);
    let mut previews = Vec::new();
    for (i, set) in sets.iter().enumerate() {
        previews.extend(lib.previews_of(set, &format!("ring-{i}")));
    }
    lib.apply(&previews).unwrap();
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(&lib.journal());
    let mut merged = journals
        .iter()
        .find(|j| rename_group_of(j).is_some())
        .unwrap()
        .clone();
    merged.entries = journals
        .iter()
        .filter(|j| rename_group_of(j).is_some())
        .flat_map(|j| j.entries.clone())
        .collect();
    assert_eq!(merged.entries.len(), 12, "three rings: 3 x (3 + 1) steps");
    assert!(
        merged
            .entries
            .iter()
            .any(|e| { e.destination_path.to_string_lossy().contains("(swapping") })
    );
    let shown = netted_for_display(&merged);
    assert_eq!(shown.entries.len(), 9, "nine games");
    assert!(shown.entries.iter().all(|e| {
        !e.destination_path.to_string_lossy().contains("(swapping")
            && !e.source_path.to_string_lossy().contains("(swapping")
            && e.state == EntryState::Applied
    }));
    // Each game's line reads from the name it had to the name it has.
    for e in &shown.entries {
        assert!(
            lib.path(e.destination_path.file_name().unwrap().to_str().unwrap())
                .exists()
        );
        assert!(e.source_path != e.destination_path);
    }
    assert_eq!(
        merged.entries.len(),
        12,
        "the journal itself is not changed"
    );
    // A large bulk rename, which froze History: every game once, in the order
    // of the journal, and in no time.
    let pattern = merged.entries[0].clone();
    let step = |from: String, to: String| {
        let mut entry = pattern.clone();
        entry.source_path = from.into();
        entry.destination_path = to.into();
        entry
    };
    let mut large = merged.clone();
    large.entries = (0..3_500)
        .flat_map(|n| {
            [
                step(format!("/g/a{n}"), format!("/g/a{n} (swapping {n})")),
                step(format!("/g/b{n}"), format!("/g/a{n}")),
                step(format!("/g/c{n}"), format!("/g/d{n}")),
            ]
        })
        .collect();
    large
        .entries
        .extend((0..3_500).map(|n| step(format!("/g/a{n} (swapping {n})"), format!("/g/b{n}"))));
    let started = std::time::Instant::now();
    let shown = netted_for_display(&large);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
    assert_eq!(shown.entries.len(), 10_500);
    for (n, three) in shown.entries.chunks(3).enumerate() {
        let is = |at: usize, from: String, to: String| {
            three[at].source_path == Path::new(&from)
                && three[at].destination_path == Path::new(&to)
        };
        assert!(is(0, format!("/g/a{n}"), format!("/g/b{n}")));
        assert!(is(1, format!("/g/b{n}"), format!("/g/a{n}")));
        assert!(is(2, format!("/g/c{n}"), format!("/g/d{n}")));
    }
    // An ordinary rename (no group) is shown as it is.
    let mut plain = merged.clone();
    for e in &mut plain.entries {
        e.unknown.clear();
    }
    assert!(matches!(
        netted_for_display(&plain),
        std::borrow::Cow::Borrowed(_)
    ));
}

#[test]
fn rings_are_renamed_block_by_block_so_few_files_wait_under_a_temporary_name() {
    let names = [
        "A [a].nes",
        "A [b].nes",
        "B [a].nes",
        "B [b].nes",
        "C [a].nes",
        "C [b].nes",
        "D [a].nes",
        "D [b].nes",
    ];
    let lib = Ring::new(&names);
    let before = lib.listing();
    let mut previews = Vec::new();
    for (i, pair) in names.chunks(2).enumerate() {
        previews.extend(lib.previews_of(pair, &format!("ring-{i}")));
    }
    // Two rings to a block: three rounds each. Stopped after the first
    // round of the second block (4 steps), only that block's two files
    // wear a temporary name and the first block is finished.
    CRASH_AFTER.with(|crash| crash.set(Some(4)));
    let stopped = lib.apply_in_chunks(&previews, 2);
    CRASH_AFTER.with(|crash| crash.set(None));
    assert!(stopped.is_err());
    let middle = lib.listing();
    assert_eq!(middle.len(), 8, "every file once");
    let waiting = middle.keys().filter(|n| n.contains("(swapping")).count();
    assert_eq!(waiting, 2, "{middle:?}");
    assert_eq!(middle["A [a].nes"], "content of A [b].nes");
    assert_eq!(middle["B [b].nes"], "content of B [a].nes");
    let settled = settle(&lib.journal(), false, false, None);
    assert!(matches!(settled[..], [Settled::PutBack(_)]), "{settled:?}");
    assert_eq!(lib.listing(), before);
}

#[test]
fn thousands_of_plain_renames_and_chains_never_get_a_ring_only_real_pairs_do() {
    let mut wishes = Vec::new();
    for i in 0..3000 {
        wishes.push(wish(&format!("p{i}.nes"), &format!("q{i}.nes")));
    }
    // A chain that ends on a free name: not a ring.
    for i in 0..500 {
        wishes.push(wish(&format!("c{i}.nes"), &format!("c{}.nes", i + 1)));
    }
    for i in 0..300 {
        wishes.push(wish(&format!("s{i} a.nes"), &format!("s{i} b.nes")));
        wishes.push(wish(&format!("s{i} b.nes"), &format!("s{i} a.nes")));
    }
    let found = rings(&wishes);
    assert_eq!(found.len(), 300);
    assert!(found.iter().all(|ring| ring.len() == 2));
    assert_eq!(found.iter().map(Vec::len).sum::<usize>(), 600);
}

#[test]
fn a_batch_reads_the_journal_the_batch_before_it_sealed() {
    let names = ["A [a].nes", "A [b].nes"];
    let lib = Ring::new(&names);
    let previews = lib.previews(&names);
    let seen_before = crate::dat::rom_organisation::run_cache::scoped(|| {
        crate::dat::rom_organisation::run_cache::journals(&lib.journal())
            .0
            .len()
    });
    assert_eq!(seen_before, 0);
    // The first batch alone, as a run stopped after it.
    CRASH_AFTER.with(|crash| crash.set(Some(1)));
    let stopped = lib.apply_in_chunks(&previews, 1);
    CRASH_AFTER.with(|crash| crash.set(None));
    assert!(stopped.is_err());
    // The next batch's scope is new: it reads the sealed journal, and a scope
    // that is still open keeps what it read when it began.
    let seen_after = crate::dat::rom_organisation::run_cache::scoped(|| {
        crate::dat::rom_organisation::run_cache::journals(&lib.journal())
            .0
            .len()
    });
    assert_eq!(seen_after, 1);
    let held = crate::dat::rom_organisation::run_cache::scoped(|| {
        let first = crate::dat::rom_organisation::run_cache::journals(&lib.journal())
            .0
            .len();
        let again = crate::dat::rom_organisation::run_cache::journals(&lib.journal())
            .0
            .len();
        (first, again)
    });
    assert_eq!(held, (1, 1));
}

#[test]
fn a_stop_ends_the_run_after_the_block_under_way_and_undo_puts_that_part_back() {
    let names = [
        "A [a].nes",
        "A [b].nes",
        "B [a].nes",
        "B [b].nes",
        "C [a].nes",
        "C [b].nes",
        "D [a].nes",
        "D [b].nes",
    ];
    let lib = Ring::new(&names);
    let before = lib.listing();
    let mut previews = Vec::new();
    for (i, pair) in names.chunks(2).enumerate() {
        previews.extend(lib.previews_of(pair, &format!("ring-{i}")));
    }
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let stop = AtomicBool::new(false);
    let mut stages = Vec::new();
    let applied = apply_rings(
        &refs,
        &lib.db,
        &lib.journal(),
        &RetroArchSaveLocations::default(),
        2,
        &stop,
        Hooks {
            parent: "apply-test",
            after_batch: &mut |_| {},
            progress: &mut |now| {
                stages.push((now.step, now.stage, now.games_done));
                // Stop pressed while the first block is under way.
                if now.step == 2 {
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            },
        },
    );
    let after = lib.listing();
    assert!(
        after.keys().all(|name| !name.contains("(swapping")),
        "no file waits under a temporary name: {after:?}"
    );
    // The first block (two pairs) is done, the rest is untouched.
    assert_eq!(after["A [a].nes"], "content of A [b].nes");
    assert_eq!(after["B [a].nes"], "content of B [b].nes");
    assert_eq!(after["C [a].nes"], "content of C [a].nes");
    assert_eq!(after["D [b].nes"], "content of D [b].nes");
    let ok = applied.results.iter().filter(|(_, r)| r.is_ok()).count();
    let refused: Vec<_> = applied
        .results
        .iter()
        .filter_map(|(_, r)| r.as_ref().err())
        .collect();
    assert_eq!((ok, refused.len()), (4, 4));
    assert!(refused[0].contains("4 of 8"), "{}", refused[0]);
    assert!(
        !note_path_exists(&lib),
        "a stopped run leaves nothing to settle"
    );
    assert!(stages.iter().any(|(_, stage, _)| *stage == Stage::Parking));
    assert!(stages.iter().any(|(_, stage, _)| *stage == Stage::Renaming));
    assert!(stages.iter().any(|(_, stage, _)| *stage == Stage::Updating));
    assert_eq!(stages.last().map(|(_, _, done)| *done), Some(2 * 2));
    // One Undo puts the part done back.
    undo_rename_group(&lib.journal(), &applied.ids[0], &AtomicBool::new(false)).unwrap();
    assert_eq!(lib.listing(), before);
}

#[test]
fn one_undo_of_an_apply_that_made_a_swap_group_and_a_plain_rename_puts_back_both() {
    let names = ["A [a].nes", "A [b].nes", "P.nes"];
    let lib = Ring::new(&names);
    let before = lib.listing();
    let swaps = lib.previews(&names[..2]);
    let mut ids = lib.apply(&swaps).unwrap();
    // The ordinary rename of the same Apply comes after the swaps.
    let plain = crate::dat::rom_organisation::game_rename::preview_game_rename(
        &lib.db,
        &lib.path("P.nes"),
        "Q.nes",
        1,
        &RetroArchSaveLocations::default(),
    )
    .unwrap();
    let refs = [&plain];
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    let outcome = apply_game_rename_batch(
        &refs,
        &approval,
        &lib.db,
        &lib.journal(),
        &AtomicBool::new(false),
        &RetroArchSaveLocations::default(),
    )
    .unwrap();
    ids.push(outcome.transaction.transaction_id);
    assert_ne!(lib.listing(), before);
    // The page used to undo only the last journal's group and say all was
    // back. The Undo of the whole Apply puts every group back.
    let said = undo_rename_groups(&lib.journal(), &ids, &AtomicBool::new(false)).unwrap();
    assert_eq!(lib.listing(), before, "{said}");
}

#[test]
fn history_and_the_page_undo_the_same_whole_apply_from_any_of_its_journals() {
    let names = ["A [a].nes", "A [b].nes", "P.nes"];
    for from_swap_part in [true, false] {
        let lib = Ring::new(&names);
        let before = lib.listing();
        let swaps = lib.previews(&names[..2]);
        let swap_ids = lib.apply(&swaps).unwrap();
        let plain = crate::dat::rom_organisation::game_rename::preview_game_rename(
            &lib.db,
            &lib.path("P.nes"),
            "Q.nes",
            1,
            &RetroArchSaveLocations::default(),
        )
        .unwrap();
        let refs = [&plain];
        let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
        let group = RenameGroup {
            id: "apply-test".into(),
            step: 1,
            of: 1,
            games: 1,
            parent: Some("apply-test".into()),
        };
        let outcome = apply_game_rename_batch_in_group(
            &refs,
            &approval,
            &lib.db,
            &lib.journal(),
            &AtomicBool::new(false),
            &RetroArchSaveLocations::default(),
            Some(&group),
        )
        .unwrap();
        assert_ne!(lib.listing(), before);
        // One id is enough: History names one entry of the Apply.
        let one = if from_swap_part {
            swap_ids[0].clone()
        } else {
            outcome.transaction.transaction_id
        };
        let said = undo_rename_groups(&lib.journal(), &[one], &AtomicBool::new(false)).unwrap();
        assert_eq!(
            lib.listing(),
            before,
            "from a swap part: {from_swap_part}: {said}"
        );
    }
}

#[test]
fn the_artwork_of_a_ring_follows_each_step_forward_and_back_whatever_files_hold_the_names() {
    use crate::dat::rom_organisation::playlist_follow::ring_moves;
    let names = ["A [a].nes", "A [b].nes"];
    let lib = Ring::new(&names);
    let ids = lib.apply(&lib.previews(&names)).unwrap();
    let journals = crate::dat::rename_apply::journal::list_journals(&lib.journal()).0;
    // Finished: every step's own move forward, although the files at the
    // names say otherwise (each name holds the other game's file).
    let forward: Vec<_> = journals
        .iter()
        .map(|journal| ring_moves(journal, &journals).unwrap().0.len())
        .collect();
    assert_eq!(forward, vec![1, 1, 1], "{forward:?}");
    undo_rename_group(&lib.journal(), &ids[0], &AtomicBool::new(false)).unwrap();
    let journals = crate::dat::rename_apply::journal::list_journals(&lib.journal()).0;
    // Put back: every step's own move back, not only the one whose new name
    // is gone (the others' names hold the originals again).
    let back: Vec<_> = journals
        .iter()
        .map(|journal| ring_moves(journal, &journals).unwrap().1.len())
        .collect();
    assert_eq!(back, vec![1, 1, 1], "{back:?}");
}

/// Rings of three and four, a cover and a screenshot each, followed batch by
/// batch as the page does: every picture must end with its game, and none
/// may stay under a temporary name (the owner's live run left over a
/// thousand so).
#[test]
fn the_pictures_of_longer_rings_follow_their_games_batch_by_batch() {
    use crate::dat::rom_organisation::playlist_follow as follow;
    let rings: [&[&str]; 3] = [
        &["T [a].nes", "T [a2].nes", "T [a3].nes"],
        &["U [a].nes", "U [a2].nes", "U [a3].nes", "U [a4].nes"],
        &["V [a].nes", "V [b].nes"],
    ];
    for chunk in [1000, 1, 2] {
        let names: Vec<&str> = rings.iter().flat_map(|ring| ring.iter().copied()).collect();
        let lib = Ring::new(&names);
        for folder in ["covers", "screenshots"] {
            std::fs::create_dir_all(lib.folder.join(folder)).unwrap();
            for name in &names {
                let stem = name.trim_end_matches(".nes");
                std::fs::write(
                    lib.folder.join(folder).join(format!("{stem}.png")),
                    format!("{folder} of {stem}"),
                )
                .unwrap();
            }
        }
        let mut previews = Vec::new();
        for (number, ring) in rings.iter().enumerate() {
            previews.extend(lib.previews_of(ring, &format!("ring-{number}-{chunk}")));
        }
        let refs: Vec<&GameRenamePreview> = previews.iter().collect();
        let journal = lib.journal();
        let applied = apply_rings(
            &refs,
            &lib.db,
            &journal,
            &RetroArchSaveLocations::default(),
            chunk,
            &AtomicBool::new(false),
            Hooks {
                parent: "pictures-test",
                after_batch: &mut |id| {
                    let journals = crate::dat::rename_apply::journal::list_journals(&journal).0;
                    let moves: BTreeMap<PathBuf, PathBuf> = journals
                        .iter()
                        .filter(|journal| journal.transaction_id == id)
                        .flat_map(follow::applied_moves)
                        .collect();
                    follow::follow_in_home_stage(
                        follow::FollowStage::Artwork,
                        None,
                        &journal,
                        &[id],
                        follow::FollowKind::Follow,
                        &moves,
                    );
                },
                progress: &mut |_| {},
            },
        );
        assert!(
            applied.results.iter().all(|(_, result)| result.is_ok()),
            "{:?}",
            applied.results
        );
        for folder in ["covers", "screenshots"] {
            let mut found = BTreeMap::new();
            for entry in std::fs::read_dir(lib.folder.join(folder))
                .unwrap()
                .flatten()
            {
                found.insert(
                    entry.file_name().to_string_lossy().into_owned(),
                    std::fs::read_to_string(entry.path()).unwrap(),
                );
            }
            // Each ring: the game that held a name before now holds the next
            // one's, so the picture of name i is now named for name i + 1.
            let mut want = BTreeMap::new();
            for ring in rings {
                for (i, name) in ring.iter().enumerate() {
                    let next = ring[(i + 1) % ring.len()].trim_end_matches(".nes");
                    want.insert(
                        format!("{next}.png"),
                        format!("{folder} of {}", name.trim_end_matches(".nes")),
                    );
                }
            }
            assert_eq!(found, want, "chunk {chunk}, {folder}");
        }
    }
}

/// A ring of three with a cover each, renamed step by step with each step's
/// pictures followed as the page does. Returns the library, its journal
/// folder, the steps' ids and the covers as the follows left them.
fn followed_ring(prefix: &str) -> (Ring, PathBuf, Vec<String>, BTreeMap<String, String>) {
    use crate::dat::rom_organisation::playlist_follow as follow;
    let names = [
        format!("{prefix} [a].nes"),
        format!("{prefix} [a2].nes"),
        format!("{prefix} [a3].nes"),
    ];
    let ring: Vec<&str> = names.iter().map(String::as_str).collect();
    let lib = Ring::new(&ring);
    std::fs::create_dir_all(lib.folder.join("covers")).unwrap();
    for name in &ring {
        let stem = name.trim_end_matches(".nes");
        std::fs::write(
            lib.folder.join("covers").join(format!("{stem}.png")),
            format!("cover of {stem}"),
        )
        .unwrap();
    }
    let previews = lib.previews_of(&ring, &format!("ring-catch-up-{prefix}"));
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let journal = lib.journal();
    let mut ids: Vec<String> = Vec::new();
    let applied = apply_rings(
        &refs,
        &lib.db,
        &journal,
        &RetroArchSaveLocations::default(),
        1,
        &AtomicBool::new(false),
        Hooks {
            parent: "catch-up-test",
            after_batch: &mut |id| {
                ids.push(id.to_string());
                let journals = crate::dat::rename_apply::journal::list_journals(&journal).0;
                let moves: BTreeMap<PathBuf, PathBuf> = journals
                    .iter()
                    .filter(|journal| journal.transaction_id == id)
                    .flat_map(follow::applied_moves)
                    .collect();
                follow::follow_in_home_stage(
                    follow::FollowStage::Artwork,
                    None,
                    &journal,
                    &[id],
                    follow::FollowKind::Follow,
                    &moves,
                );
            },
            progress: &mut |_| {},
        },
    );
    assert!(applied.results.iter().all(|(_, result)| result.is_ok()));
    let followed = covers_of(&lib);
    assert!(
        followed.keys().all(|name| !name.contains("(swapping")),
        "{followed:?}"
    );
    (lib, journal, ids, followed)
}

fn covers_of(lib: &Ring) -> BTreeMap<String, String> {
    std::fs::read_dir(lib.folder.join("covers"))
        .unwrap()
        .flatten()
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read_to_string(entry.path()).unwrap(),
            )
        })
        .collect()
}

/// The catch-up that runs when a mark's reason ends (RetroArch closed) must not
/// work the pictures of a finished ring out from names a second time: each
/// name then holds another game's picture, and the picture would move again.
#[test]
fn the_catch_up_of_a_finished_ring_does_not_move_its_followed_pictures_again() {
    use crate::dat::rom_organisation::playlist_follow as follow;
    let (lib, journal, ids, followed) = followed_ring("K");
    for id in &ids {
        follow::mark_follow_pending(&journal, id);
    }
    // The reason that held the mark is over: the catch-up runs.
    follow::finish_follows(None, &journal, Some(&ids[..]));
    assert_eq!(covers_of(&lib), followed, "no picture moved a second time");
    assert!(
        follow::pending_follows(&journal).is_empty(),
        "nothing is owed: the marks are gone"
    );
}

/// A step whose earlier pass left a picture alone (a shared name): the
/// catch-up still does not plan it from names, and the mark stays until the
/// picture repair records it done.
#[test]
fn a_picture_left_alone_in_a_finished_ring_keeps_the_mark_and_is_not_planned_by_name() {
    use crate::dat::rom_organisation::playlist_follow as follow;
    let (lib, journal, ids, followed) = followed_ring("L");
    let journals = crate::dat::rename_apply::journal::list_journals(&journal).0;
    // A step of the finished ring, with the moves the catch-up takes for it.
    let (step, moves) = journals
        .iter()
        .find_map(|journal| {
            follow::ring_moves(journal, &journals)
                .filter(|(forward, _)| !forward.is_empty())
                .map(|(forward, _)| (journal.transaction_id.clone(), forward))
        })
        .expect("a finished ring has steps");
    follow::record_event_for(
        follow::Target::RomMedia,
        &journal,
        &[step.as_str()],
        follow::FollowKind::Follow,
        &moves,
        &crate::retroarch_playlist_relink::RelinkReport {
            skipped: vec![(
                lib.folder.join("covers").join("L [a].png"),
                "two renamed games share this name".into(),
            )],
            ..Default::default()
        },
    );
    follow::mark_follow_pending(&journal, &step);
    let say = |what: &str| {
        format!(
            "{what}: step {step}, batch ids {ids:?}, pending {:?}, events {:?}",
            follow::pending_follows(&journal),
            follow::events_of(&journal, &step)
                .iter()
                .map(|event| (event.target, event.kind, event.planned, event.skipped.len()))
                .collect::<Vec<_>>()
        )
    };
    follow::finish_follows(None, &journal, Some(std::slice::from_ref(&step)));
    assert_eq!(
        covers_of(&lib),
        followed,
        "a skipped picture is not planned by name"
    );
    assert!(
        follow::pending_follows(&journal).contains(&step),
        "{}",
        say("the mark stays while a picture is left for the repair")
    );
    // The picture repair has dealt with it and records a later done follow
    // with nothing left: the next catch-up lets the mark go, and still moves
    // no picture.
    follow::record_event_for(
        follow::Target::RomMedia,
        &journal,
        &[step.as_str()],
        follow::FollowKind::Follow,
        &moves,
        &crate::retroarch_playlist_relink::RelinkReport::default(),
    );
    follow::finish_follows(None, &journal, Some(std::slice::from_ref(&step)));
    assert!(
        !follow::pending_follows(&journal).contains(&step),
        "{}",
        say("the mark goes once the repair has recorded its follow")
    );
    assert_eq!(covers_of(&lib), followed, "no picture moved meanwhile");
}

/// Renames caught up together are each judged on their own moves: the
/// picture one step leaves is its mark's reason, and another step with
/// nothing left clears, whatever the first one's file is (window 2026-12-31:
/// one Spectrum manual was written into all 48 waiting marks, 8 of them of
/// other systems).
#[test]
fn renames_caught_up_together_each_keep_only_their_own_leftover() {
    use crate::dat::rom_organisation::follow_waiting::{Waiting, note_of};
    use crate::dat::rom_organisation::playlist_follow as follow;
    let (lib, journal, _ids, followed) = followed_ring("T");
    let journals = crate::dat::rename_apply::journal::list_journals(&journal).0;
    let mut steps: Vec<(String, BTreeMap<PathBuf, PathBuf>)> = journals
        .iter()
        .filter_map(|journal| {
            follow::ring_moves(journal, &journals)
                .filter(|(forward, _)| !forward.is_empty())
                .map(|(forward, _)| (journal.transaction_id.clone(), forward))
        })
        .collect();
    steps.sort();
    assert!(steps.len() >= 2, "a ring has several steps");
    let left = lib.folder.join("covers").join("T [a].png");
    for (number, (step, moves)) in steps.iter().take(2).enumerate() {
        let skipped = if number == 0 {
            vec![(left.clone(), "two renamed games share this name".into())]
        } else {
            Vec::new()
        };
        follow::record_event_for(
            follow::Target::RomMedia,
            &journal,
            &[step.as_str()],
            follow::FollowKind::Follow,
            moves,
            &crate::retroarch_playlist_relink::RelinkReport {
                skipped,
                ..Default::default()
            },
        );
        follow::mark_follow_pending(&journal, step);
    }
    let both: Vec<String> = steps.iter().take(2).map(|(step, _)| step.clone()).collect();
    follow::finish_follows(None, &journal, Some(&both));
    let pending = follow::pending_follows(&journal);
    assert!(
        pending.contains(&both[0]),
        "its picture is left: {pending:?}"
    );
    assert!(
        !pending.contains(&both[1]),
        "the other has nothing left and is not held by it: {pending:?}"
    );
    assert_eq!(
        note_of(&journal, &both[0]).map(|note| note.why),
        Some(Waiting::Artwork(left))
    );
    assert_eq!(covers_of(&lib), followed, "no picture moved");
}

/// What a repair left on purpose holds no mark and blocks nothing, but stays
/// listed for as long as the files are there; a skipped file with any other
/// reason is still a warning.
#[test]
fn files_a_repair_left_on_purpose_hold_no_mark_but_stay_listed() {
    use crate::dat::rom_organisation::follow_left::{Left, left_of_step};
    use crate::dat::rom_organisation::follow_waiting::{Waiting, note_of};
    use crate::dat::rom_organisation::playlist_follow as follow;
    let (lib, journal, _ids, followed) = followed_ring("P");
    let journals = crate::dat::rename_apply::journal::list_journals(&journal).0;
    let (step, moves) = journals
        .iter()
        .find_map(|journal| {
            follow::ring_moves(journal, &journals)
                .filter(|(forward, _)| !forward.is_empty())
                .map(|(forward, _)| (journal.transaction_id.clone(), forward))
        })
        .expect("a finished ring has steps");
    let covers = lib.folder.join("covers");
    let shared = covers.join("P [a].png");
    let broken = covers.join("P [a2].png");
    let record = |skipped: Vec<(PathBuf, String)>| {
        follow::record_event_for(
            follow::Target::RomMedia,
            &journal,
            &[step.as_str()],
            follow::FollowKind::Follow,
            &moves,
            &crate::retroarch_playlist_relink::RelinkReport {
                skipped,
                ..Default::default()
            },
        );
        follow::mark_follow_pending(&journal, &step);
        follow::finish_follows(None, &journal, Some(std::slice::from_ref(&step)));
    };
    record(vec![(shared.clone(), Left::SharedName.recorded().into())]);
    assert!(
        !follow::pending_follows(&journal).contains(&step),
        "only files left on purpose: no pending update"
    );
    let left = left_of_step(&journal, &step).expect("it is listed");
    assert_eq!(left.left, vec![(shared.clone(), Left::SharedName)]);
    assert!(left.other.is_empty());
    assert_eq!(left.still_there().left.len(), usize::from(shared.exists()));
    // A file that could not be handled is a warning that holds the mark.
    record(vec![
        (shared, Left::SharedName.recorded().into()),
        (broken.clone(), "it could not be renamed".into()),
    ]);
    assert!(follow::pending_follows(&journal).contains(&step));
    assert_eq!(
        note_of(&journal, &step).map(|note| note.why),
        Some(Waiting::Artwork(broken))
    );
    assert_eq!(covers_of(&lib), followed, "no picture moved");
}

/// One title in two formats (the same name as .nes and as .sfc) with one
/// picture between them, each file in a ring of its own: the picture must not
/// be left under a temporary name, whatever is done with it.
#[test]
fn a_picture_shared_by_two_formats_of_a_title_is_never_left_under_a_temporary_name() {
    use crate::dat::rom_organisation::playlist_follow as follow;
    let rings: [&[&str]; 2] = [
        &["Game [a].nes", "Game [a2].nes"],
        &["Game [a].sfc", "Game [a3].sfc"],
    ];
    let names: Vec<&str> = rings.iter().flat_map(|ring| ring.iter().copied()).collect();
    let lib = Ring::new(&names);
    std::fs::create_dir_all(lib.folder.join("covers")).unwrap();
    for stem in ["Game [a]", "Game [a2]", "Game [a3]"] {
        std::fs::write(
            lib.folder.join("covers").join(format!("{stem}.png")),
            format!("cover of {stem}"),
        )
        .unwrap();
    }
    let mut previews = Vec::new();
    for (number, ring) in rings.iter().enumerate() {
        previews.extend(lib.previews_of(ring, &format!("shared-{number}")));
    }
    let hold = PictureHold::of(&previews, &[]);
    assert!(!hold.is_empty());
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let journal = lib.journal();
    let applied = apply_rings(
        &refs,
        &lib.db,
        &journal,
        &RetroArchSaveLocations::default(),
        1000,
        &AtomicBool::new(false),
        Hooks {
            parent: "shared-test",
            after_batch: &mut |id| {
                let journals = crate::dat::rename_apply::journal::list_journals(&journal).0;
                let moves: BTreeMap<PathBuf, PathBuf> = journals
                    .iter()
                    .filter(|journal| journal.transaction_id == id)
                    .flat_map(follow::applied_moves)
                    .filter(|(from, to)| !hold.holds(from, to))
                    .collect();
                follow::follow_in_home_stage(
                    follow::FollowStage::Artwork,
                    None,
                    &journal,
                    &[id],
                    follow::FollowKind::Follow,
                    &moves,
                );
            },
            progress: &mut |_| {},
        },
    );
    assert!(applied.results.iter().all(|(_, result)| result.is_ok()));
    let left: Vec<String> = std::fs::read_dir(lib.folder.join("covers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("(swapping"))
        .collect();
    assert!(left.is_empty(), "left under a temporary name: {left:?}");
    // Left exactly where they were, for the person to choose.
    for stem in ["Game [a]", "Game [a2]", "Game [a3]"] {
        let cover = lib.folder.join("covers").join(format!("{stem}.png"));
        assert_eq!(
            std::fs::read_to_string(&cover).unwrap(),
            format!("cover of {stem}")
        );
    }
}

/// The two formats in two different rings, or one of them not renamed at all,
/// or an ordinary rename of the same Apply: the stem is shared all the same.
#[test]
fn a_stem_shared_with_a_game_outside_the_ring_holds_the_ring() {
    let ring = ["Game [a].nes", "Game [a2].nes"];
    // A game of the same title in another format, not renamed.
    let lib = Ring::new(&["Game [a].nes", "Game [a2].nes", "Game [a].sfc", "Lone.nes"]);
    let previews = lib.previews(&ring);
    let hold = PictureHold::of(&previews, &[]);
    assert!(!hold.is_empty(), "{:?}", hold.titles());
    assert!(hold.holds(&lib.path("Game [a].nes"), &lib.path("Game [a2].nes")));
    // Its own saves are not another game.
    let lib = Ring::new(&["Game [a].nes", "Game [a2].nes"]);
    std::fs::write(lib.path("Game [a].srm"), "save").unwrap();
    let previews = lib.previews(&ring);
    assert!(PictureHold::of(&previews, &[]).is_empty());
    // Another game of that stem renamed in the same Apply (any kind).
    let lib = Ring::new(&[
        "Game [a].nes",
        "Game [a2].nes",
        "Game [a].sfc",
        "Game [a3].sfc",
    ]);
    let tzx = lib.previews_of(&ring, "ring-tzx");
    let z80 = lib.previews_of(&["Game [a].sfc", "Game [a3].sfc"], "ring-z80");
    assert!(!PictureHold::of(&tzx, &z80).is_empty());
    assert!(
        !PictureHold::of(&tzx, &[]).is_empty(),
        "or found in the folder"
    );
}

/// The listing of where the pictures of a finished ring lie, read only: a
/// ring whose pictures were all followed lists nothing to move, and one whose
/// cover was left under a temporary name lists it with its place.
#[test]
fn the_picture_listing_names_a_cover_left_under_a_temporary_name() {
    use crate::dat::rom_organisation::picture_listing::list_pictures;
    let names = ["Game [a].nes", "Game [a2].nes"];
    let lib = Ring::new(&names);
    std::fs::create_dir_all(lib.folder.join("covers")).unwrap();
    for stem in ["Game [a]", "Game [a2]"] {
        std::fs::write(
            lib.folder.join("covers").join(format!("{stem}.png")),
            format!("cover of {stem}"),
        )
        .unwrap();
    }
    let previews = lib.previews(&names);
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let journal = lib.journal();
    // Games only: no picture follows at all, as if every follow was held.
    let applied = apply_rings(
        &refs,
        &lib.db,
        &journal,
        &RetroArchSaveLocations::default(),
        1000,
        &AtomicBool::new(false),
        Hooks {
            parent: "listing-test",
            after_batch: &mut |_| {},
            progress: &mut |_| {},
        },
    );
    assert!(applied.results.iter().all(|(_, result)| result.is_ok()));
    let listing = list_pictures(&journal, "listing-test");
    let covers = lib.folder.join("covers");
    assert_eq!(listing.moves.len(), 2, "{listing:?}");
    assert!(
        listing
            .moves
            .contains(&(covers.join("Game [a].png"), covers.join("Game [a2].png")))
    );
    assert!(
        listing
            .moves
            .contains(&(covers.join("Game [a2].png"), covers.join("Game [a].png")))
    );
    // Nothing was written.
    assert!(covers.join("Game [a].png").exists());
    assert!(
        listing.blocked.is_empty(),
        "each place is freed by the other"
    );
}

/// A picture shared by two formats: copied for each, never over a different
/// file, and kept while another game file carries its stem.
#[test]
fn the_picture_listing_proposes_copies_for_a_shared_picture_and_keeps_both_when_unsure() {
    use crate::dat::rom_organisation::picture_listing::{Action, Evidence, list_pictures};
    let lib = Ring::new(&[
        "Game [a].nes",
        "Game [a2].nes",
        "Game [a].sfc",
        "Game [a3].sfc",
    ]);
    let covers = lib.folder.join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    std::fs::write(covers.join("Game [a].png"), "shared").unwrap();
    std::fs::write(covers.join("Game [a2].png"), "different").unwrap();
    let mut previews = lib.previews_of(&["Game [a].nes", "Game [a2].nes"], "tzx-ring");
    previews.extend(lib.previews_of(&["Game [a].sfc", "Game [a3].sfc"], "z80-ring"));
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let applied = apply_rings(
        &refs,
        &lib.db,
        &lib.journal(),
        &RetroArchSaveLocations::default(),
        1000,
        &AtomicBool::new(false),
        Hooks {
            parent: "shared-listing",
            after_batch: &mut |_| {},
            progress: &mut |_| {},
        },
    );
    assert!(applied.results.iter().all(|(_, result)| result.is_ok()));
    let listing = list_pictures(&lib.journal(), "shared-listing");
    let line = |action: Action, to: &str| {
        listing.lines.iter().any(|line| {
            line.action == action
                && line.from == covers.join("Game [a].png")
                && line.to.as_ref() == Some(&covers.join(to))
                && line.evidence == Evidence::Inferred
        })
    };
    assert!(line(Action::Copy, "Game [a3].png"), "{listing:?}");
    assert!(line(Action::Conflict, "Game [a2].png"), "{listing:?}");
    // The stem is still carried by a game file after the rename.
    assert!(
        listing
            .lines
            .iter()
            .any(|line| line.action == Action::Retain && line.from == covers.join("Game [a].png"))
    );
    assert!(
        listing
            .lines
            .iter()
            .all(|line| line.action != Action::Remove)
    );
    // Nothing was written.
    assert_eq!(
        std::fs::read_to_string(covers.join("Game [a2].png")).unwrap(),
        "different"
    );
}

/// Pending artwork of a ring that finished: every step waits, and the count
/// said is the games once each, not the games times the steps.
#[test]
fn pending_updates_of_a_ring_count_each_game_once() {
    use crate::dat::rom_organisation::follow_waiting::{Waiting, note, waiting_words};
    use crate::dat::rom_organisation::playlist_follow::mark_follow_pending;
    let names = ["A [a].nes", "A [a2].nes", "A [a3].nes"];
    let lib = Ring::new(&names);
    let ids = lib.apply(&lib.previews(&names)).unwrap();
    let journal = lib.journal();
    let every: BTreeMap<PathBuf, PathBuf> = BTreeMap::from([
        (lib.path("A [a].nes"), lib.path("A [a2].nes")),
        (lib.path("A [a2].nes"), lib.path("A [a3].nes")),
        (lib.path("A [a3].nes"), lib.path("A [a].nes")),
    ]);
    for id in &ids {
        mark_follow_pending(&journal, id);
        note(&journal, id, &Waiting::EsDeOpen, &every);
    }
    let said = waiting_words(&journal);
    assert!(said.contains("3 renamed files"), "{said}");
}

/// A ring leaves no waiting mark of its own making: the old name of one game is
/// the new name of another, which a rewritten list names too.
#[test]
fn a_finished_ring_is_not_kept_waiting_by_the_names_it_traded() {
    use crate::dat::rom_organisation::playlist_follow::finish_follows;
    let names = ["A [a].nes", "A [a2].nes", "A [a3].nes"];
    let lib = Ring::new(&names);
    let ids = lib.apply(&lib.previews(&names)).unwrap();
    let journal = lib.journal();
    for id in &ids {
        crate::dat::rom_organisation::playlist_follow::mark_follow_pending(&journal, id);
    }
    let _ = finish_follows(None, &journal, None);
    assert_eq!(
        crate::dat::rom_organisation::playlist_follow::pending_follow_count(&journal),
        0
    );
}

/// The listing of a big library costs a lookup per picture, not a walk of the
/// folder per game: 600 pairs and 1,200 pictures plus 20,000 other pictures
/// finish in seconds (a walk per game would be 1,200 x 21,200 entries).
#[test]
fn the_picture_listing_of_a_big_folder_is_not_quadratic() {
    use crate::dat::rom_organisation::picture_listing::list_pictures;
    let names: Vec<String> = (0..600)
        .flat_map(|i| [format!("T{i:04} [a].nes"), format!("T{i:04} [a2].nes")])
        .collect();
    let refs_names: Vec<&str> = names.iter().map(String::as_str).collect();
    let lib = Ring::new(&refs_names);
    let covers = lib.folder.join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    for name in &names {
        let stem = name.trim_end_matches(".nes");
        std::fs::write(covers.join(format!("{stem}.png")), stem).unwrap();
    }
    for i in 0..20_000 {
        std::fs::write(covers.join(format!("Other {i}.png")), "x").unwrap();
    }
    let previews = lib.previews(&refs_names);
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let journal = lib.journal();
    let applied = apply_rings(
        &refs,
        &lib.db,
        &journal,
        &RetroArchSaveLocations::default(),
        1000,
        &AtomicBool::new(false),
        Hooks {
            parent: "listing-big",
            after_batch: &mut |_| {},
            progress: &mut |_| {},
        },
    );
    assert!(applied.results.iter().all(|(_, result)| result.is_ok()));
    let began = std::time::Instant::now();
    let listing = list_pictures(&journal, "listing-big");
    let spent = began.elapsed();
    assert_eq!(listing.moves.len(), 1200, "{}", listing.lines.len());
    assert!(spent.as_secs() < 20, "took {spent:?}");
}

/// The Undo says in numbers whether every part is back: a page may show
/// "Undone" only when `all_back`.
#[test]
fn the_undo_report_counts_the_parts_it_put_back() {
    use crate::dat::rom_organisation::game_rename::undo_rename_groups_report;
    let names = ["A [a].nes", "A [a2].nes"];
    let lib = Ring::new(&names);
    let ids = lib.apply(&lib.previews(&names)).unwrap();
    let report = undo_rename_groups_report(&lib.journal(), &ids, &AtomicBool::new(false));
    assert!(report.all_back && !report.failed, "{report:?}");
    assert_eq!(report.parts_back, report.parts_total, "{report:?}");
    assert!(report.parts_total >= 1);
    assert!(report.words.starts_with("Undone: all"), "{}", report.words);
}

/// A game outside a ring whose name differs from a new name only by case, on
/// a drive that ignores case, leaves THAT ring out alone; the other ring is
/// renamed and the group is not rolled back.
#[test]
fn a_case_clash_leaves_its_ring_out_and_the_other_rings_go_on() {
    let _insensitive = crate::dat::rename_apply::preflight::ForcedCase::insensitive();
    let names = ["A [a].nes", "A [a2].nes", "B [a].nes", "B [a2].nes"];
    let lib = Ring::new(&names);
    // Outside both rings: it differs from "B [a2].nes" only by case.
    let intruder = lib.folder.join("b [A2].NES");
    std::fs::write(&intruder, b"someone else").unwrap();
    let mut previews = lib.previews_of(&["A [a].nes", "A [a2].nes"], "ring-a");
    previews.extend(lib.previews_of(&["B [a].nes", "B [a2].nes"], "ring-b"));
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let applied = apply_rings(
        &refs,
        &lib.db,
        &lib.journal(),
        &RetroArchSaveLocations::default(),
        1000,
        &AtomicBool::new(false),
        Hooks {
            parent: "case-clash",
            after_batch: &mut |_| {},
            progress: &mut |_| {},
        },
    );
    let outcome = |name: &str| {
        applied
            .results
            .iter()
            .find(|(path, _)| path.ends_with(name))
            .map(|(_, result)| result.is_ok())
    };
    assert_eq!(outcome("A [a].nes"), Some(true), "{:?}", applied.results);
    assert_eq!(outcome("B [a].nes"), Some(false), "{:?}", applied.results);
    assert_eq!(applied.conflicts.len(), 1, "{:?}", applied.conflicts);
    assert_eq!(applied.conflicts[0].existing, intruder);
    assert!(intruder.exists(), "nothing of the other game was touched");
    assert!(lib.folder.join("B [a].nes").exists(), "B ring unchanged");
}

/// The owner's interrupted run: several parts of rings finished and followed
/// (pictures renamed with their games), then the program stopped. Undo of the
/// whole operation, then the "finish what followed" the page runs after it,
/// must put every picture back, and leave no update pending.
#[test]
fn undo_of_an_interrupted_ring_run_takes_back_the_pictures_of_every_part_that_ran() {
    use crate::dat::rom_organisation::playlist_follow as follow;
    let rings: [&[&str]; 3] = [
        &["T [a].nes", "T [a2].nes", "T [a3].nes"],
        &["U [a].nes", "U [a2].nes", "U [a3].nes", "U [a4].nes"],
        &["V [a].nes", "V [b].nes"],
    ];
    for (stop_after, mid_part, skipped) in [
        (2_usize, false, false),
        (3, false, false),
        (4, false, false),
        (3, true, false),
        // The last part also has games left out as conflicts (Skipped), as
        // the real 8,000-game run had.
        (3, false, true),
    ] {
        let names: Vec<&str> = rings.iter().flat_map(|ring| ring.iter().copied()).collect();
        let lib = Ring::new(&names);
        let pictures = |lib: &Ring| {
            let mut found = BTreeMap::new();
            for folder in ["covers", "screenshots"] {
                for entry in std::fs::read_dir(lib.folder.join(folder))
                    .unwrap()
                    .flatten()
                {
                    found.insert(
                        format!("{folder}/{}", entry.file_name().to_string_lossy()),
                        std::fs::read_to_string(entry.path()).unwrap(),
                    );
                }
            }
            found
        };
        for folder in ["covers", "screenshots"] {
            std::fs::create_dir_all(lib.folder.join(folder)).unwrap();
            for name in &names {
                let stem = name.trim_end_matches(".nes");
                std::fs::write(
                    lib.folder.join(folder).join(format!("{stem}.png")),
                    format!("{folder} of {stem}"),
                )
                .unwrap();
            }
        }
        // The games only: the folder also holds the picture folders.
        let games = |lib: &Ring| -> BTreeMap<String, String> {
            std::fs::read_dir(&lib.folder)
                .unwrap()
                .flatten()
                .filter(|entry| entry.path().is_file())
                .map(|entry| {
                    (
                        entry.file_name().to_string_lossy().into_owned(),
                        std::fs::read_to_string(entry.path()).unwrap(),
                    )
                })
                .collect()
        };
        let games_before = games(&lib);
        let pictures_before = pictures(&lib);
        let mut previews = Vec::new();
        for (number, ring) in rings.iter().enumerate() {
            previews.extend(lib.previews_of(ring, &format!("ring-{number}-{stop_after}")));
        }
        let refs: Vec<&GameRenamePreview> = previews.iter().collect();
        let journal = lib.journal();
        CRASH_AFTER.with(|crash| crash.set(Some(stop_after)));
        let applied = apply_rings(
            &refs,
            &lib.db,
            &journal,
            &RetroArchSaveLocations::default(),
            2,
            &AtomicBool::new(false),
            Hooks {
                parent: "interrupted-test",
                after_batch: &mut |id| {
                    let journals = crate::dat::rename_apply::journal::list_journals(&journal).0;
                    let moves: BTreeMap<PathBuf, PathBuf> = journals
                        .iter()
                        .filter(|journal| journal.transaction_id == id)
                        .flat_map(follow::applied_moves)
                        .collect();
                    follow::follow_in_home_stage(
                        follow::FollowStage::Artwork,
                        None,
                        &journal,
                        &[id],
                        follow::FollowKind::Follow,
                        &moves,
                    );
                },
                progress: &mut |_| {},
            },
        );
        CRASH_AFTER.with(|crash| crash.set(None));
        assert!(
            !applied.ids.is_empty(),
            "stop {stop_after} mid {mid_part}: some parts finished"
        );
        assert_ne!(
            pictures(&lib),
            pictures_before,
            "stop {stop_after} mid {mid_part}: followed"
        );
        if skipped {
            // The last part also has a game left out as a conflict (Skipped),
            // as the real 8,000-game run had: never moved, so nothing to put
            // back, and it must not stop the pictures of the others coming back.
            let mut last = crate::dat::rename_apply::journal::list_journals(&journal)
                .0
                .into_iter()
                .max_by_key(|transaction| transaction.created_at_unix)
                .expect("a journal");
            let mut left_out = last.entries[0].clone();
            left_out.state = crate::dat::rename_apply::model::EntryState::Skipped;
            left_out.source_path = lib.folder.join("never-moved-a.nes");
            left_out.destination_path = lib.folder.join("never-moved-b.nes");
            last.entries.push(left_out);
            crate::dat::rename_apply::journal::write_journal(&journal, &last).unwrap();
        }
        if mid_part {
            // The kill came inside the last finished part: its final moves
            // were being made (journal says Applying, the files are there).
            let mut last = crate::dat::rename_apply::journal::list_journals(&journal)
                .0
                .into_iter()
                .max_by_key(|transaction| transaction.created_at_unix)
                .expect("a journal");
            let count = last.entries.len();
            for entry in last.entries.iter_mut().skip(count / 2) {
                entry.state = crate::dat::rename_apply::model::EntryState::Applying;
            }
            crate::dat::rename_apply::journal::write_journal(&journal, &last).unwrap();
        }
        // What the page does: undo the whole operation, then follow back
        // every part of it.
        let all: Vec<String> = crate::dat::rename_apply::journal::list_journals(&journal)
            .0
            .iter()
            .map(|transaction| transaction.transaction_id.clone())
            .collect();
        let report = crate::dat::rom_organisation::game_rename::undo_rename_groups_report(
            &journal,
            &all,
            &AtomicBool::new(false),
        );
        assert!(
            report.all_back,
            "stop {stop_after} mid {mid_part}: {}",
            report.words
        );
        assert_eq!(
            games(&lib),
            games_before,
            "stop {stop_after} mid {mid_part}: games"
        );
        let all_parts: Vec<String> = follow::bulk_transactions(&journal, &all)
            .iter()
            .map(|transaction| transaction.transaction_id.clone())
            .collect();
        follow::finish_follows(None, &journal, Some(&all_parts));
        assert_eq!(
            pictures(&lib),
            pictures_before,
            "stop {stop_after} mid {mid_part}: every picture is back with its game"
        );
        assert!(
            follow::pending_follows(&journal).is_empty(),
            "stop {stop_after} mid {mid_part}: nothing is left pending: {:?}",
            follow::pending_follows(&journal)
        );
    }
}

/// A run stopped part-way and put back leaves the moved entries RolledBack and
/// the ones the stop never reached Planned: the pictures still go back from
/// the journals (the owner's interrupted 8,000 run left two thirds of them).
#[test]
fn a_run_put_back_after_a_stop_part_way_still_says_which_pictures_go_back() {
    use crate::dat::rename_apply::model::EntryState;
    use crate::dat::rom_organisation::playlist_follow::ring_moves;
    let names = ["A [a].nes", "A [b].nes", "A [c].nes"];
    let lib = Ring::new(&names);
    let ids = lib.apply(&lib.previews(&names)).unwrap();
    undo_rename_group(&lib.journal(), &ids[0], &AtomicBool::new(false)).unwrap();
    let mut journals = crate::dat::rename_apply::journal::list_journals(&lib.journal()).0;
    let whole: Vec<usize> = journals
        .iter()
        .map(|journal| ring_moves(journal, &journals).unwrap().1.len())
        .collect();
    assert!(whole.iter().all(|n| *n >= 1), "{whole:?}");
    // The last step never moved: its entries are still planned.
    let last = journals.len() - 1;
    for entry in &mut journals[last].entries {
        entry.state = EntryState::Planned;
    }
    let partial = ring_moves(&journals[0], &journals).expect("a stop put back is settled");
    assert!(partial.0.is_empty());
    assert_eq!(partial.1.len(), whole[0]);
    let none_moved = ring_moves(&journals[last], &journals).expect("settled too");
    assert!(none_moved.1.is_empty() && none_moved.0.is_empty());
}

/// Both names of a trade are in every list before and after it, so an Undo
/// has to know whether a list followed: one that did goes back, one that did
/// not (RetroArch was open, or the follow never ran) still names both games
/// rightly and stays as it is.
#[test]
fn undoing_a_trade_turns_round_only_the_lists_that_followed_it() {
    use crate::dat::rom_organisation::playlist_follow as follow;
    use crate::retroarch_playlist_relink::PRETEND_RUNNING;
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Lists {
        Followed,
        /// Followed, and the Undo is stopped once after its first step.
        PutBackInTwoGoes,
        PlaylistHeld,
        Never,
    }
    for lists in [
        Lists::Followed,
        Lists::PutBackInTwoGoes,
        Lists::PlaylistHeld,
        Lists::Never,
    ] {
        let names = ["A [a].nes", "A [b].nes"];
        let lib = Ring::new(&names);
        let home = lib.temp.path().join("home");
        let playlists = home.join(".config/retroarch/playlists");
        std::fs::create_dir_all(&playlists).unwrap();
        let playlist = playlists.join("NES.lpl");
        let items: Vec<_> = (names.iter())
            .map(|name| serde_json::json!({"path": lib.path(name), "label": name}))
            .collect();
        let text = serde_json::json!({"version": "1.5", "items": items}).to_string();
        std::fs::write(&playlist, text).unwrap();
        let gamelist = lib.folder.join("gamelist.xml");
        std::fs::write(
            &gamelist,
            "<gameList><game><path>./A [a].nes</path><name>First</name></game>\
             <game><path>./A [b].nes</path><name>Second</name></game></gameList>",
        )
        .unwrap();
        let read = || {
            let items: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&playlist).unwrap()).unwrap();
            (items, std::fs::read_to_string(&gamelist).unwrap())
        };
        let before = read();
        let ids = lib.apply(&lib.previews(&names)).unwrap();
        let steps: Vec<&str> = ids.iter().map(String::as_str).collect();
        if lists != Lists::Never {
            let [a, b] = names.map(|name| lib.path(name));
            PRETEND_RUNNING.with(|open| open.set(lists == Lists::PlaylistHeld));
            follow::follow_in_home_stage(
                follow::FollowStage::Lists,
                Some(&home),
                &lib.journal(),
                &steps,
                follow::FollowKind::Follow,
                &BTreeMap::from([(a.clone(), b.clone()), (b, a)]),
            );
            PRETEND_RUNNING.with(|open| open.set(false));
        }
        let now = read();
        let playlist_followed = matches!(lists, Lists::Followed | Lists::PutBackInTwoGoes);
        assert_eq!(now.0 != before.0, playlist_followed, "{lists:?}");
        assert_eq!(now.1 != before.1, lists != Lists::Never, "{lists:?}");
        let journals = || crate::dat::rename_apply::journal::list_journals(&lib.journal()).0;
        if lists == Lists::PutBackInTwoGoes {
            // Another file under the second game's new name holds all but the
            // last step.
            let was = journals();
            let (at, aside) = (lib.path(names[0]), lib.temp.path().join("aside"));
            std::fs::rename(&at, &aside).unwrap();
            std::fs::write(&at, "another file").unwrap();
            undo_rename_group(&lib.journal(), &ids[0], &AtomicBool::new(false)).unwrap_err();
            follow::follow_undone_steps(Some(&home), &lib.journal(), &was, &journals());
            let half = read();
            assert!(half.0 != now.0 && half.0 != before.0, "{half:?}");
            assert!(half.1 != now.1 && half.1 != before.1, "{half:?}");
            std::fs::remove_file(&at).unwrap();
            std::fs::rename(&aside, &at).unwrap();
        }
        let was = journals();
        undo_rename_group(&lib.journal(), &ids[0], &AtomicBool::new(false)).unwrap();
        follow::follow_undone_steps(Some(&home), &lib.journal(), &was, &journals());
        assert_eq!(read(), before, "{lists:?}");
        // Asked again, as Rename Games does: nothing is turned round twice.
        let all: Vec<String> = was.iter().map(|one| one.transaction_id.clone()).collect();
        follow::finish_follows(Some(&home), &lib.journal(), Some(&all));
        assert_eq!(read(), before, "{lists:?}, asked again");
    }
}

/// Two games traded names in one rename with a third game, and the Undo could
/// not put the third back: the pair is back all the same, and its pictures
/// are told so.
#[test]
fn a_game_an_undo_left_behind_does_not_hold_the_pictures_of_a_traded_pair() {
    use crate::dat::rename_apply::model::EntryState;
    use crate::dat::rom_organisation::playlist_follow::ring_moves;
    let names = ["A [a].nes", "A [b].nes"];
    let lib = Ring::new(&names);
    let ids = lib.apply(&lib.previews(&names)).unwrap();
    undo_rename_group(&lib.journal(), &ids[0], &AtomicBool::new(false)).unwrap();
    let mut journals = crate::dat::rename_apply::journal::list_journals(&lib.journal()).0;
    let mut other = journals[0].clone();
    other.transaction_id = "1-99".into();
    for entry in &mut other.entries {
        entry.source_path = lib.path("Other old.nes");
        entry.destination_path = lib.path("Other.nes");
        entry.state = EntryState::RollbackFailed;
    }
    journals.push(other);
    let pair: Vec<_> = (journals[..3].iter())
        .map(|journal| ring_moves(journal, &journals).map(|(_, back)| back.len()))
        .collect();
    assert_eq!(pair, [Some(1), Some(1), Some(1)]);
    assert_eq!(ring_moves(&journals[3], &journals), None);
}

#[test]
fn the_counts_of_a_run_come_from_its_journals_and_never_go_negative() {
    use crate::dat::rename_apply::model::EntryState;
    use crate::dat::rom_organisation::game_rename::{RunCounts, rename_group_of, run_counts};
    let names = ["K [a].nes", "K [a2].nes", "K [a3].nes", "K [a4].nes"];
    let lib = Ring::new(&names);
    lib.apply_in_chunks(&lib.previews(&names), 1).unwrap();
    let journals = crate::dat::rename_apply::journal::list_journals(&lib.journal()).0;
    let group = rename_group_of(&journals[0]).expect("a group").id;
    // A complete run: every game renamed, none left.
    let whole = run_counts(&journals, &group, None);
    assert_eq!(whole.total, names.len(), "{whole:?}");
    assert_eq!(whole.renamed, names.len(), "{whole:?}");
    assert_eq!((whole.in_flight, whole.not_started), (0, 0), "{whole:?}");
    assert_eq!(whole.parts_done, whole.parts_total, "{whole:?}");
    // Stopped: the last parts never ran (planned), one was in flight.
    let mut stopped = journals.clone();
    let count = stopped.len();
    for (at, journal) in stopped.iter_mut().enumerate() {
        for entry in &mut journal.entries {
            entry.state = match at {
                at if at + 2 < count => EntryState::Applied,
                at if at + 1 < count => EntryState::Applying,
                _ => EntryState::Planned,
            };
        }
    }
    let part = run_counts(&stopped, &group, None);
    assert_eq!(part.total, names.len(), "{part:?}");
    assert_eq!(
        part.renamed + part.in_flight + part.not_started,
        part.total,
        "{part:?}"
    );
    assert!(part.renamed < part.total && part.parts_done < part.parts_total);
    // Journals missing (never journaled in full): the request's total stands.
    let none = run_counts(&[], &group, Some(740));
    assert_eq!(
        none,
        RunCounts {
            total: 740,
            not_started: 740,
            ..RunCounts::default()
        }
    );
    // A bigger count than the total never makes "not started" negative.
    let shrunk = run_counts(&journals, &group, Some(1));
    assert_eq!(shrunk.not_started, 0);
}

/// The proven-only repair: a picture wanting a name that a game outside the
/// rename shares is left exactly where it is, and the picture that wanted its
/// place is kept beside it. Undo puts everything back.
#[test]
fn a_repair_leaves_a_shared_name_picture_alone_and_keeps_the_one_wanting_its_place_beside_it() {
    use crate::dat::rom_organisation::picture_listing::{Approved, list_pictures};
    use crate::dat::rom_organisation::picture_repair::{repair, undo};
    use crate::dat::rom_organisation::playlist_follow::{
        FollowKind, PlaylistEvent, Target, append_event, events_of, pending_follow_ids,
        record_folder,
    };
    let lib = Ring::new(&["A [a].nes", "A [a2].nes", "A [a3].nes", "A [a2].sfc"]);
    let covers = lib.folder.join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    let at = |name: &str| covers.join(name);
    let read = |name: &str| std::fs::read_to_string(at(name)).ok();
    std::fs::write(at("A [a].png"), "first game's").unwrap();
    std::fs::write(at("A [a2].png"), "the unrenamed game's").unwrap();
    std::fs::write(at("A [a3] (swapping).png"), "third game's").unwrap();
    std::fs::write(at("Clash.png"), "since put right").unwrap();
    std::fs::write(at("Failed.png"), "never moved").unwrap();
    // The third game's ordinary name holds the same picture already.
    std::fs::write(at("A [a3].png"), "the unrenamed game's").unwrap();
    // There since before the rename.
    std::fs::File::options()
        .write(true)
        .open(at("A [a].png"))
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
        .unwrap();
    let previews = lib.previews(&["A [a].nes", "A [a2].nes", "A [a3].nes"]);
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let journal = lib.journal();
    let applied = apply_rings(
        &refs,
        &lib.db,
        &journal,
        &RetroArchSaveLocations::default(),
        1000,
        &AtomicBool::new(false),
        Hooks {
            parent: "shared-left",
            after_batch: &mut |_| {},
            progress: &mut |_| {},
        },
    );
    assert!(applied.results.iter().all(|(_, result)| result.is_ok()));
    // History says the follow left these two behind.
    // Applying leaves every step marked; this one begins with none.
    for id in &applied.ids {
        std::fs::remove_file(record_folder(&journal).join(format!("{id}.pending"))).unwrap();
    }
    let id = applied.ids[0].clone();
    let left_by_follow = PlaylistEvent {
        target: Target::RomMedia,
        kind: FollowKind::Follow,
        at_unix: 1,
        moves: Vec::new(),
        retroarch_running: false,
        items: 0,
        rewritten: Vec::new(),
        skipped: vec![
            (at("A [a].png"), "two renamed games share this name".into()),
            (
                at("A [a3] (swapping).png"),
                "two renamed games share this name".into(),
            ),
            (at("Clash.png"), "B [a].nes shares the name".into()),
            (at("Failed.png"), "it could not be renamed".into()),
            (at("A [a2].png"), "two renamed games share this name".into()),
        ],
        planned: false,
        identities: Vec::new(),
        moved_entries: Vec::new(),
        romm: Vec::new(),
        tag_steps: Vec::new(),
    };
    append_event(&record_folder(&journal), &id, &left_by_follow).unwrap();
    let listing = list_pictures(&journal, "shared-left");
    assert!(
        listing.name_shared.contains(&at("A [a].png")),
        "{listing:?}"
    );
    let report = repair(&journal, "shared-left", &Approved::none()).unwrap();
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(report.same_size_there, 1, "{report:?}");
    let note = record_folder(&journal).join(format!("{id}.untouched"));
    assert!(
        std::fs::read_to_string(&note)
            .unwrap()
            .contains("same-size")
    );
    assert_eq!(read("A [a].png").as_deref(), Some("first game's"));
    assert_eq!(read("A [a2].png").as_deref(), Some("the unrenamed game's"));
    assert_eq!(read("A [a2] (alternative).png"), None);
    assert_eq!(
        read("A [a] (alternative).png").as_deref(),
        Some("third game's")
    );
    assert_eq!(read("A [a3] (swapping).png"), None);
    // What the repair left is still said to be left; the other is not.
    let latest = events_of(&journal, &id).pop().unwrap();
    assert_eq!(
        latest.skipped,
        vec![
            (
                at("A [a].png"),
                "its name is also the name of a game that was not renamed".to_string()
            ),
            (at("Failed.png"), "it could not be renamed".to_string()),
        ]
    );

    let report = undo(&journal, "shared-left").unwrap();
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(
        read("A [a3] (swapping).png").as_deref(),
        Some("third game's")
    );
    assert_eq!(read("A [a].png").as_deref(), Some("first game's"));
    assert_eq!(read("A [a] (alternative).png"), None);
    // It had no waiting mark before the repair and has none after Undo.
    assert!(pending_follow_ids(&journal).is_empty());
    assert!(!note.exists());
    assert_eq!(
        events_of(&journal, &id).pop().unwrap().skipped,
        left_by_follow.skipped
    );
}

/// A repair never settles away a file that failed for a reason of its own: its
/// rename keeps a mark naming it, the others are settled, and Undo puts the
/// earlier mark back.
#[test]
fn a_repair_keeps_the_mark_of_a_rename_with_a_failed_file() {
    use crate::dat::rom_organisation::follow_waiting::{Waiting, note, note_of};
    use crate::dat::rom_organisation::picture_listing::Approved;
    use crate::dat::rom_organisation::picture_repair::{repair, undo};
    use crate::dat::rom_organisation::playlist_follow::{
        FollowKind, PlaylistEvent, Target, append_event, mark_follow_pending, pending_follow_ids,
        record_folder,
    };
    let lib = Ring::new(&["A [a].nes", "A [a2].nes", "A [a3].nes"]);
    let covers = lib.folder.join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    let at = |name: &str| covers.join(name);
    std::fs::write(at("A [a3] (swapping).png"), "third game's").unwrap();
    std::fs::write(at("Failed.png"), "never moved").unwrap();
    let previews = lib.previews(&["A [a].nes", "A [a2].nes", "A [a3].nes"]);
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let journal = lib.journal();
    let applied = apply_rings(
        &refs,
        &lib.db,
        &journal,
        &RetroArchSaveLocations::default(),
        1000,
        &AtomicBool::new(false),
        Hooks {
            parent: "failed-kept",
            after_batch: &mut |_| {},
            progress: &mut |_| {},
        },
    );
    assert!(applied.results.iter().all(|(_, result)| result.is_ok()));
    // Applying leaves every step marked; this one begins with none.
    for id in &applied.ids {
        std::fs::remove_file(record_folder(&journal).join(format!("{id}.pending"))).unwrap();
    }
    let id = applied.ids[0].clone();
    let event = PlaylistEvent {
        target: Target::RomMedia,
        kind: FollowKind::Follow,
        at_unix: 1,
        moves: vec![(lib.path("A [a].nes"), lib.path("A [a2].nes"))],
        retroarch_running: false,
        items: 0,
        rewritten: Vec::new(),
        skipped: vec![(at("Failed.png"), "it could not be renamed".into())],
        planned: false,
        identities: Vec::new(),
        moved_entries: Vec::new(),
        romm: Vec::new(),
        tag_steps: Vec::new(),
    };
    append_event(&record_folder(&journal), &id, &event).unwrap();
    mark_follow_pending(&journal, &id);
    let before = Waiting::Artwork(at("Failed.png"));
    note(&journal, &id, &before, &BTreeMap::new());

    let report = repair(&journal, "failed-kept", &Approved::none()).unwrap();
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(pending_follow_ids(&journal), vec![id.clone()]);
    let kept = note_of(&journal, &id).unwrap();
    assert_eq!(
        kept.why,
        Waiting::Failed {
            file: at("Failed.png"),
            why: "it could not be renamed".into()
        }
    );
    assert_eq!(kept.places.len(), 1, "{kept:?}");

    let report = undo(&journal, "failed-kept").unwrap();
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(note_of(&journal, &id).unwrap().why, before);
}

/// A folder's times settle two seconds after its last change; only then is a
/// listing kept.
fn let_times_settle() {
    std::thread::sleep(std::time::Duration::from_millis(3_100));
}

#[test]
fn a_kept_folder_listing_never_hides_a_file_that_came_or_went() {
    use crate::dat::rom_organisation::run_cache::{folder_names, scoped, with_operation_folders};
    let lib = Ring::new(&["A [a].nes", "A [b].nes"]);
    let names = || {
        scoped(|| {
            let mut all: Vec<String> = (folder_names(&lib.folder).unwrap().values())
                .flatten()
                .cloned()
                .collect();
            all.sort();
            all
        })
    };
    let_times_settle();
    with_operation_folders(|| {
        assert_eq!(names(), ["A [a].nes", "A [b].nes"]);
        assert_eq!(
            names(),
            ["A [a].nes", "A [b].nes"],
            "kept or read, the same"
        );
        // Another program adds a save, renames a game and removes one.
        std::fs::write(lib.path("A [a].srm"), "save").unwrap();
        assert_eq!(names(), ["A [a].nes", "A [a].srm", "A [b].nes"]);
        std::fs::rename(lib.path("A [b].nes"), lib.path("Z.nes")).unwrap();
        assert_eq!(names(), ["A [a].nes", "A [a].srm", "Z.nes"]);
        std::fs::remove_file(lib.path("A [a].srm")).unwrap();
        assert_eq!(names(), ["A [a].nes", "Z.nes"]);
    });
}

#[test]
fn a_record_that_becomes_unfinished_during_the_run_still_refuses() {
    use crate::dat::rename_apply::{journal::list_journals, model::TransactionState};
    use crate::dat::rom_organisation::game_rename::{
        preview_game_rename, refuse_if_unfinished_rename,
    };
    use crate::dat::rom_organisation::run_cache::{scoped, with_operation_folders};
    let lib = Ring::new(&["A.nes"]);
    let none = RetroArchSaveLocations::default();
    let plan =
        |from: &str, to: &str| preview_game_rename(&lib.db, &lib.path(from), to, 1, &none).unwrap();
    let first = plan("A.nes", "B");
    let refs = [&first];
    apply_game_rename_batch(
        &refs,
        &approve_preview(&refs, ApprovalSurface::RenamePageButton),
        &lib.db,
        &lib.journal(),
        &AtomicBool::new(false),
        &none,
    )
    .unwrap();
    let next = plan("B.nes", "C");
    let check = || scoped(|| refuse_if_unfinished_rename(&next, &lib.journal()));
    let_times_settle();
    with_operation_folders(|| {
        check().unwrap();
        check().unwrap();
        let mut record = list_journals(&lib.journal()).0.remove(0);
        record.state = TransactionState::Applying;
        let file = lib
            .journal()
            .join(format!("{}.json", record.transaction_id));
        std::fs::write(&file, serde_json::to_string(&record).unwrap()).unwrap();
        let why = check().unwrap_err();
        assert!(why.contains("did not finish"), "{why}");
    });
}

#[test]
fn the_progress_says_what_is_checked_and_counts_both_games_of_a_pair() {
    let names = ["A [a].nes", "A [b].nes", "B [a].nes", "B [b].nes"];
    let lib = Ring::new(&names);
    let mut previews = lib.previews_of(&names[..2], "ring-0");
    previews.extend(lib.previews_of(&names[2..], "ring-1"));
    let refs: Vec<&GameRenamePreview> = previews.iter().collect();
    let mut seen = Vec::new();
    let applied = apply_rings(
        &refs,
        &lib.db,
        &lib.journal(),
        &RetroArchSaveLocations::default(),
        1000,
        &AtomicBool::new(false),
        Hooks {
            parent: "apply-test",
            after_batch: &mut |_| {},
            progress: &mut |now| {
                let moved = now.moved.load(std::sync::atomic::Ordering::Relaxed);
                seen.push((now.step, now.stage, now.checked, now.games_done, moved));
                assert_eq!(now.moves, 2);
            },
        },
    );
    assert!(applied.results.iter().all(|(_, result)| result.is_ok()));
    for step in 1..=3 {
        assert!(seen.contains(&(
            step,
            Stage::Preparing,
            1,
            (step - 1).saturating_sub(1) * 2,
            0
        )));
    }
    let after: Vec<_> = (seen.iter())
        .filter(|(_, stage, ..)| *stage == Stage::Updating)
        .map(|(step, _, _, done, moved)| (*step, *done, *moved))
        .collect();
    assert_eq!(after, [(1, 0, 2), (2, 2, 2), (3, 4, 2)]);
    // The times of each step are kept, without a name in them.
    let kept = std::fs::read_to_string(crate::dat::rom_organisation::rename_timings::file_for(
        &lib.journal(),
    ))
    .unwrap();
    assert!(kept.contains("rename part 3 of 3: 2 games"), "{kept}");
    assert!(!kept.contains(".nes") && !kept.contains("games/"), "{kept}");
}

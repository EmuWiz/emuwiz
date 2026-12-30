//! Disc sets in a bulk Move: detection, planning, approval, Apply/Undo and
//! the carry of whole-disc checks. Disposable folders and database only.
use super::disc_sets::{SheetKind, is_plain_reference, parse_references};
use super::game_rename::RetroArchSaveLocations;
use super::model::{OrganisationMode, OrganisationPlan, OrganisationStatus};
use super::plan::{
    OrganisationCandidate, OrganisationPlanRequest, build_organisation_plan_reporting,
};
use super::rename_guard::guard_bulk_rename_plan;
use super::transaction::{
    apply_organisation_transaction, build_organisation_transaction, live_resolution_for,
    prepare_organisation_catalogue, rollback_organisation_transaction,
};
use crate::dat::classification::ContentSelectionPolicy;
use crate::dat::library_identity_summary::DiscFileState;
use crate::dat::rename_apply::{RenameTransaction, RollbackResult, TransactionState};
use crate::identity_source::hashing::FileFingerprint;
use crate::safe_read::TrustedRoots;
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

struct Lib {
    temp: tempfile::TempDir,
    db: crate::Database,
    root: PathBuf,
}

impl Lib {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        std::fs::create_dir_all(root.join("incoming").join("psx")).unwrap();
        let mut db = crate::Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        Self { temp, db, root }
    }

    /// A file in `incoming/` with no library row.
    fn file(&self, name: &str, text: &str) -> PathBuf {
        let path = self.root.join("incoming").join("psx").join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    /// A file in `incoming/` with a library row and a manual platform.
    fn game(&mut self, name: &str, text: &str, platform: &str) -> PathBuf {
        let path = self.file(name, text);
        let id = self.row(&path);
        self.db.set_manual_platform(id, platform).unwrap();
        path
    }

    fn row(&mut self, path: &Path) -> i64 {
        let source = self.db.list_source_folders().unwrap()[0].id;
        // A loose sheet is catalogued only after strict disc inspection;
        // these synthetic files are stored as plain game images.
        let archive = crate::Archive::from_path_in_root(path, &self.root).unwrap_or_else(|| {
            let metadata = std::fs::symlink_metadata(path).unwrap();
            crate::Archive {
                path: path.to_path_buf(),
                kind: crate::ArchiveKind::DirectGameImage,
                identity: crate::ArchiveIdentity::from_path(path, &self.root, Some(&metadata)),
                health: crate::ArchiveHealth::Pending,
            }
        });
        self.db
            .upsert_archive(source, &self.root, &archive)
            .unwrap()
            .archive_id
    }

    fn id(&self, path: &Path) -> i64 {
        self.db
            .find_archive_id_by_absolute_path(path)
            .unwrap()
            .unwrap()
    }

    fn sql(&self) -> Connection {
        Connection::open(self.db.path()).unwrap()
    }

    fn journal(&self) -> PathBuf {
        self.temp.path().join("journal")
    }

    /// The bulk preview as the page builds it: plan (verified names would
    /// rename), guard, catalogue binding.
    fn preview(&self, mode: OrganisationMode, sources: &[&Path]) -> OrganisationPlan {
        let candidates: Vec<OrganisationCandidate> = sources
            .iter()
            .map(|source| OrganisationCandidate {
                source_path: source.to_path_buf(),
                resolution: live_resolution_for(&self.db, source, 1),
                canonical_name: Some(format!(
                    "Verified {}",
                    source.file_name().unwrap().to_string_lossy()
                )),
                content_classification: None,
                original_metadata: Default::default(),
            })
            .collect();
        let mut ignore = |_: crate::job_progress::JobProgress| {};
        let mut reporter = crate::job_progress::ProgressReporter::new(&mut ignore);
        let mut plan = build_organisation_plan_reporting(
            &OrganisationPlanRequest {
                master_root: &self.root,
                mode,
                content_policy: ContentSelectionPolicy::AllEntries,
                candidates: &candidates,
                generation: 1,
                unknown_folder: None,
                preferred_folders: None,
                link_target_roots: None,
            },
            None,
            &mut reporter,
        )
        .unwrap();
        guard_bulk_rename_plan(&self.db, &mut plan, &RetroArchSaveLocations::default());
        super::rename_guard::block_split_disc_sets(&mut plan, &self.journal());
        prepare_organisation_catalogue(&mut plan, &self.db).unwrap();
        plan
    }

    fn apply(
        &self,
        plan: &OrganisationPlan,
        approved: &BTreeSet<String>,
    ) -> Result<RenameTransaction, String> {
        let mut tx = build_organisation_transaction(plan, approved, 1)?;
        let result = apply_organisation_transaction(
            &mut tx,
            approved,
            1,
            TrustedRoots::from_paths([self.root.clone()]),
            &self.journal(),
            &AtomicBool::new(false),
            plan.mode,
            &self.root,
            &self.db,
        );
        result.map(|_| tx).map_err(|error| error.to_string())
    }

    fn undo(&self, tx: &mut RenameTransaction) -> RollbackResult {
        let path =
            crate::dat::rename_apply::journal_path(&self.journal(), &tx.transaction_id).unwrap();
        *tx = crate::dat::rename_apply::read_journal(&path).unwrap();
        rollback_organisation_transaction(tx, &self.journal(), &AtomicBool::new(false), &self.root)
            .unwrap()
            .rollback
            .result
    }
}

fn rows_of(plan: &OrganisationPlan) -> BTreeMap<String, (OrganisationStatus, String)> {
    plan.entries
        .iter()
        .map(|entry| {
            (
                entry
                    .source_path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                (entry.status, entry.reason.clone().unwrap_or_default()),
            )
        })
        .collect()
}

fn all_of(plan: &OrganisationPlan) -> BTreeSet<String> {
    plan.suggested()
        .map(|entry| entry.source_path.to_string_lossy().into_owned())
        .collect()
}

/// A PSX disc: `Game.cue` (in the library) naming two tracks (not).
fn cue_set(lib: &mut Lib) -> (PathBuf, PathBuf, PathBuf) {
    let cue = lib.game(
        "Game.cue",
        "FILE \"Game (Track 1).bin\" BINARY\n  TRACK 01 MODE2/2352\nFILE Game_2.bin BINARY\n",
        "PSX",
    );
    let one = lib.file("Game (Track 1).bin", "track one");
    let two = lib.file("Game_2.bin", "track two");
    (cue, one, two)
}

#[test]
fn sheets_are_parsed_by_kind() {
    assert_eq!(
        parse_references(
            SheetKind::Cue,
            "\u{feff}REM x\nFILE \"Game (Track 1).bin\" BINARY\n  TRACK 01 AUDIO\nfile track2.bin WAVE\nFILE noType.bin\n"
        ),
        ["Game (Track 1).bin", "track2.bin", "noType.bin"]
    );
    assert_eq!(
        parse_references(
            SheetKind::Playlist,
            "#EXTM3U\n\nSaga (Disc 1).chd\r\n  # a comment\nSaga (Disc 2).chd\n"
        ),
        ["Saga (Disc 1).chd", "Saga (Disc 2).chd"]
    );
    assert_eq!(
        parse_references(
            SheetKind::Gdi,
            "3\n1 0 4 2352 track01.bin 0\n2 600 0 2352 \"track 02.raw\" 0\n\n3 45000 4 2352 track03.bin 0\n"
        ),
        ["track01.bin", "track 02.raw", "track03.bin"]
    );
    for unsafe_name in [
        "../x.bin",
        "a/b.bin",
        "/abs/x.bin",
        "a\\b.bin",
        "",
        "..",
        ".",
    ] {
        assert!(!is_plain_reference(unsafe_name), "{unsafe_name:?}");
    }
    assert!(is_plain_reference("Game (Track 1).bin"));
}

#[test]
fn a_cue_and_its_tracks_move_together_into_one_folder_with_names_unchanged() {
    let mut lib = Lib::new();
    let (cue, one, two) = cue_set(&mut lib);
    let plan = lib.preview(OrganisationMode::MoveRealFile, &[&cue, &one, &two]);
    let folder = plan.entries[0]
        .destination_path
        .parent()
        .unwrap()
        .to_path_buf();
    assert_ne!(folder, lib.root.join("incoming").join("psx"));
    for entry in &plan.entries {
        assert_eq!(entry.status, OrganisationStatus::Suggested, "{entry:?}");
        assert_eq!(entry.disc_set.as_deref(), Some(cue.as_path()));
        assert_eq!(entry.platform.as_deref(), Some("PSX"));
        assert_eq!(
            entry.destination_path,
            folder.join(entry.source_path.file_name().unwrap()),
            "names unchanged, one folder"
        );
    }
    let track = plan.entries.iter().find(|e| e.source_path == one).unwrap();
    assert_eq!(track.platform_source, "Disc set: same as Game.cue");
}

#[test]
fn a_playlist_and_its_discs_move_together() {
    let mut lib = Lib::new();
    let m3u = lib.file(
        "Saga.m3u",
        "#EXTM3U\nSaga (Disc 1).chd\nSaga (Disc 2).chd\n",
    );
    let one = lib.game("Saga (Disc 1).chd", "disc one", "PSX");
    let two = lib.game("Saga (Disc 2).chd", "disc two", "PSX");
    let plan = lib.preview(OrganisationMode::MoveRealFile, &[&m3u, &one, &two]);
    let folder = plan.entries[0]
        .destination_path
        .parent()
        .unwrap()
        .to_path_buf();
    for entry in &plan.entries {
        assert_eq!(entry.status, OrganisationStatus::Suggested, "{entry:?}");
        assert_eq!(entry.disc_set.as_deref(), Some(m3u.as_path()));
        assert_eq!(
            entry.destination_path,
            folder.join(entry.source_path.file_name().unwrap())
        );
    }
    // The playlist has no library row: it moves as a set file, unbound.
    let mut tx = lib.apply(&plan, &all_of(&plan)).unwrap();
    for path in [&m3u, &one, &two] {
        assert!(!path.exists());
        assert!(folder.join(path.file_name().unwrap()).exists());
    }
    assert!(
        lib.db
            .find_archive_id_by_absolute_path(&folder.join("Saga (Disc 1).chd"))
            .unwrap()
            .is_some()
    );
    assert_eq!(lib.undo(&mut tx), RollbackResult::FullyRolledBack);
    for path in [&m3u, &one, &two] {
        assert!(path.exists());
    }
}

#[test]
fn an_incomplete_or_unsafe_set_is_blocked_as_a_whole() {
    // A missing track.
    let mut lib = Lib::new();
    let cue = lib.game(
        "Lost.cue",
        "FILE \"Lost 1.bin\" BINARY\nFILE \"Lost 2.bin\" BINARY\n",
        "PSX",
    );
    let one = lib.file("Lost 1.bin", "one");
    let plan = lib.preview(OrganisationMode::MoveRealFile, &[&cue, &one]);
    let rows = rows_of(&plan);
    assert_eq!(rows["Lost.cue"].0, OrganisationStatus::Blocked);
    assert!(
        rows["Lost.cue"]
            .1
            .contains("Lost 2.bin, named by Lost.cue, is missing"),
        "{rows:?}"
    );
    assert_eq!(rows["Lost 1.bin"].0, OrganisationStatus::Blocked);

    // A track that is a link.
    let mut lib = Lib::new();
    let cue = lib.game(
        "Link.cue",
        "FILE \"Link 1.bin\" BINARY\nFILE \"Link 2.bin\" BINARY\n",
        "PSX",
    );
    let one = lib.file("Link 1.bin", "one");
    let real = lib.temp.path().join("elsewhere.bin");
    std::fs::write(&real, "two").unwrap();
    let two = lib.root.join("incoming").join("psx").join("Link 2.bin");
    std::os::unix::fs::symlink(&real, &two).unwrap();
    let plan = lib.preview(OrganisationMode::MoveRealFile, &[&cue, &one, &two]);
    let rows = rows_of(&plan);
    assert!(
        rows.values()
            .all(|(status, _)| *status == OrganisationStatus::Blocked),
        "{rows:?}"
    );
    assert!(rows["Link.cue"].1.contains("shortcut (symlink)"));

    // A reference outside the sheet's folder.
    let mut lib = Lib::new();
    let cue = lib.game("Up.cue", "FILE \"../Up.bin\" BINARY\n", "PSX");
    std::fs::write(lib.root.join("Up.bin"), "up").unwrap();
    let plan = lib.preview(
        OrganisationMode::MoveRealFile,
        &[&cue, &lib.root.join("Up.bin")],
    );
    let rows = rows_of(&plan);
    assert_eq!(rows["Up.cue"].0, OrganisationStatus::Blocked);
    assert!(
        rows["Up.cue"].1.contains("not a plain file name"),
        "{rows:?}"
    );
}

#[test]
fn a_sheet_is_never_moved_without_its_files() {
    let mut lib = Lib::new();
    let (cue, _one, _two) = cue_set(&mut lib);
    let plan = lib.preview(OrganisationMode::MoveRealFile, &[&cue]);
    let rows = rows_of(&plan);
    assert_eq!(rows["Game.cue"].0, OrganisationStatus::Blocked);
    assert!(
        rows["Game.cue"].1.contains("not in this preview"),
        "{rows:?}"
    );
    assert!(plan.suggested().next().is_none());
}

#[test]
fn files_of_one_set_on_different_systems_block_the_set() {
    let mut lib = Lib::new();
    let cue = lib.game(
        "Mixed.cue",
        "FILE \"Mixed 1.bin\" BINARY\nFILE \"Mixed 2.bin\" BINARY\n",
        "PSX",
    );
    let one = lib.game("Mixed 1.bin", "one", "Saturn");
    let two = lib.file("Mixed 2.bin", "two");
    let plan = lib.preview(OrganisationMode::MoveRealFile, &[&cue, &one, &two]);
    for (name, (status, reason)) in rows_of(&plan) {
        assert_eq!(status, OrganisationStatus::Blocked, "{name}");
        assert!(
            reason.contains("resolve to different systems"),
            "{name}: {reason}"
        );
    }
}

#[test]
fn a_sheet_outside_the_set_still_blocks_and_the_set_stays_together() {
    let mut lib = Lib::new();
    let (cue, one, two) = cue_set(&mut lib);
    // Not part of the preview, but it names a track of the set.
    lib.file("Other.m3u", "Game (Track 1).bin\n");
    let plan = lib.preview(OrganisationMode::MoveRealFile, &[&cue, &one, &two]);
    let rows = rows_of(&plan);
    assert!(
        rows["Game (Track 1).bin"].1.contains("Other.m3u"),
        "{rows:?}"
    );
    assert!(
        rows.values()
            .all(|(status, _)| *status == OrganisationStatus::Blocked)
    );
    assert!(
        rows["Game.cue"]
            .1
            .contains("moves only with its whole disc set")
    );
}

#[test]
fn rename_mode_still_refuses_files_a_sheet_names_with_a_clear_reason() {
    let mut lib = Lib::new();
    let (cue, one, two) = cue_set(&mut lib);
    // Tracks that are library games themselves (so only the guard refuses).
    for track in [&one, &two] {
        let id = lib.row(track);
        lib.db.set_manual_platform(id, "PSX").unwrap();
    }
    let plan = lib.preview(OrganisationMode::RenameInPlace, &[&cue, &one, &two]);
    let rows = rows_of(&plan);
    for track in ["Game (Track 1).bin", "Game_2.bin"] {
        assert_eq!(rows[track].0, OrganisationStatus::Blocked);
        assert!(
            rows[track].1.contains("Game.cue names this file, so renaming it would stop the game launching. Disc-set files are not renamed in bulk; use Move"),
            "{rows:?}"
        );
    }
    assert!(plan.entries.iter().all(|entry| entry.disc_set.is_none()));
}

#[test]
fn part_of_a_set_is_refused_before_any_change_and_the_whole_set_moves_and_goes_back() {
    let mut lib = Lib::new();
    let (cue, one, two) = cue_set(&mut lib);
    let plan = lib.preview(OrganisationMode::MoveRealFile, &[&cue, &one, &two]);
    let mut part = all_of(&plan);
    part.remove(two.to_string_lossy().as_ref());
    let refused = lib.apply(&plan, &part).unwrap_err();
    assert_eq!(
        refused,
        "Move the whole disc set together: Game.cue and its 2 files must all be selected. Nothing was changed."
    );
    assert!(cue.exists() && one.exists() && two.exists());
    assert!(!lib.journal().exists() || std::fs::read_dir(lib.journal()).unwrap().next().is_none());

    let mut tx = lib.apply(&plan, &all_of(&plan)).unwrap();
    assert_eq!(tx.state, TransactionState::Applied);
    let folder = plan.entries[0].destination_path.parent().unwrap();
    for path in [&cue, &one, &two] {
        assert!(!path.exists());
        assert!(folder.join(path.file_name().unwrap()).exists());
    }
    assert!(
        lib.db
            .find_archive_id_by_absolute_path(&folder.join("Game.cue"))
            .unwrap()
            .is_some()
    );
    assert_eq!(lib.undo(&mut tx), RollbackResult::FullyRolledBack);
    for path in [&cue, &one, &two] {
        assert!(path.exists());
    }
    assert!(
        lib.db
            .find_archive_id_by_absolute_path(&cue)
            .unwrap()
            .is_some()
    );
}

/// Whole-disc checks follow a complete set move (owner decision 2026-11-23).
mod carried_disc_checks {
    use super::*;

    fn disc_check(lib: &Lib, files: &[&Path]) -> i64 {
        let members: Vec<FileFingerprint> = files
            .iter()
            .map(|path| FileFingerprint::observe(path).unwrap())
            .collect();
        let facts = serde_json::json!({
            "audit_file": members[0],
            "disc_members": members,
            "untouched": "every other fact stays as it was",
        });
        let c = lib.sql();
        c.execute(
            "INSERT INTO library_dat_identities(archive_id,dat_source_id,verification_state,completeness,audited_at,facts_json,created_at,updated_at) \
             VALUES(?1,'dat-fixture-'||(SELECT COUNT(*) FROM library_dat_identities),'verified_single_match','exhaustive','t',?2,'t','t')",
            params![lib.id(files[0]), serde_json::to_vec(&facts).unwrap()],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    fn stored(lib: &Lib, row: i64) -> Vec<u8> {
        lib.sql()
            .query_row(
                "SELECT facts_json FROM library_dat_identities WHERE id=?1",
                [row],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn members(lib: &Lib, row: i64) -> (Vec<FileFingerprint>, FileFingerprint) {
        let facts: serde_json::Value = serde_json::from_slice(&stored(lib, row)).unwrap();
        assert_eq!(facts["untouched"], "every other fact stays as it was");
        (
            serde_json::from_value(facts["disc_members"].clone()).unwrap(),
            serde_json::from_value(facts["audit_file"].clone()).unwrap(),
        )
    }

    fn moved_to(plan: &OrganisationPlan, source: &Path) -> PathBuf {
        plan.entries
            .iter()
            .find(|entry| entry.source_path == source)
            .unwrap()
            .destination_path
            .clone()
    }

    fn rewrite_keeping_size_and_time(path: &Path, text: &str) {
        let meta = std::fs::metadata(path).unwrap();
        std::fs::write(path, text).unwrap();
        let times = std::fs::FileTimes::new()
            .set_modified(meta.modified().unwrap())
            .set_accessed(meta.accessed().unwrap());
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(times)
            .unwrap();
    }

    #[test]
    fn a_current_disc_check_moves_with_its_set_on_apply_and_back_on_undo() {
        let mut lib = Lib::new();
        let (cue, one, two) = cue_set(&mut lib);
        let row = disc_check(&lib, &[&cue, &one, &two]);
        let plan = lib.preview(OrganisationMode::MoveRealFile, &[&cue, &one, &two]);
        let mut tx = lib.apply(&plan, &all_of(&plan)).unwrap();
        let (moved, audit) = members(&lib, row);
        let expected: Vec<PathBuf> = [&cue, &one, &two]
            .iter()
            .map(|path| moved_to(&plan, path))
            .collect();
        assert_eq!(
            moved.iter().map(|m| m.path.clone()).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(audit.path, expected[0]);
        assert!(
            moved
                .iter()
                .all(|m| DiscFileState::of(m) == DiscFileState::Unchanged)
        );

        assert_eq!(lib.undo(&mut tx), RollbackResult::FullyRolledBack);
        let (back, audit) = members(&lib, row);
        assert_eq!(
            back.iter().map(|m| m.path.clone()).collect::<Vec<_>>(),
            vec![cue.clone(), one.clone(), two.clone()]
        );
        assert_eq!(audit.path, cue);
        assert!(
            back.iter()
                .all(|m| DiscFileState::of(m) == DiscFileState::Unchanged)
        );
    }

    /// Another game held back does not cost the set that moved its check.
    #[test]
    fn a_disc_check_moves_with_its_set_when_another_game_is_held_back() {
        let mut lib = Lib::new();
        let (cue, one, two) = cue_set(&mut lib);
        let other = lib.game("Other.nes", "other", "nes");
        let row = disc_check(&lib, &[&cue, &one, &two]);
        let plan = lib.preview(OrganisationMode::MoveRealFile, &[&cue, &one, &two, &other]);
        let approved = all_of(&plan);
        assert_eq!(approved.len(), 4, "{:?}", plan.entries);
        let held = other.clone();
        let tx = {
            let _hold = crate::dat::rename_apply::executor::HoldBack::enter(Box::new(
                move |entry: &crate::dat::rename_apply::TransactionEntry| {
                    (entry.source_path == held).then(|| "held".to_string())
                },
            ));
            lib.apply(&plan, &approved).unwrap()
        };
        assert!(other.exists() && tx.applied_count() == 3);
        let (moved, audit) = members(&lib, row);
        assert_eq!(audit.path, moved_to(&plan, &cue));
        assert!(
            moved
                .iter()
                .all(|m| DiscFileState::of(m) == DiscFileState::Unchanged)
        );
    }

    #[test]
    fn a_member_changed_after_the_preview_carries_nothing() {
        let mut lib = Lib::new();
        let (cue, one, two) = cue_set(&mut lib);
        let row = disc_check(&lib, &[&cue, &one, &two]);
        let plan = lib.preview(OrganisationMode::MoveRealFile, &[&cue, &one, &two]);
        let before = stored(&lib, row);
        // Same size and modification time, other content.
        rewrite_keeping_size_and_time(&two, "TRACK TWO");
        let _ = lib.apply(&plan, &all_of(&plan));
        assert_eq!(stored(&lib, row), before);
    }

    #[test]
    fn a_member_touched_after_the_preview_moves_but_its_check_stays_stale() {
        let mut lib = Lib::new();
        let (cue, one, two) = cue_set(&mut lib);
        let row = disc_check(&lib, &[&cue, &one, &two]);
        let plan = lib.preview(OrganisationMode::MoveRealFile, &[&cue, &one, &two]);
        let before = stored(&lib, row);
        std::thread::sleep(std::time::Duration::from_millis(20));
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&one, std::fs::Permissions::from_mode(0o600)).unwrap();
        lib.apply(&plan, &all_of(&plan)).unwrap();
        assert!(moved_to(&plan, &one).exists(), "the set moved");
        assert_eq!(stored(&lib, row), before, "the check was not current");
    }

    #[test]
    fn a_stale_disc_check_at_the_preview_is_not_carried() {
        let mut lib = Lib::new();
        let (cue, one, two) = cue_set(&mut lib);
        let row = disc_check(&lib, &[&cue, &one, &two]);
        let mut facts: serde_json::Value = serde_json::from_slice(&stored(&lib, row)).unwrap();
        facts["disc_members"][2]["object"]["changed_seconds"] = serde_json::json!(1);
        lib.sql()
            .execute(
                "UPDATE library_dat_identities SET facts_json=?1 WHERE id=?2",
                params![serde_json::to_vec(&facts).unwrap(), row],
            )
            .unwrap();
        let before = stored(&lib, row);
        let plan = lib.preview(OrganisationMode::MoveRealFile, &[&cue, &one, &two]);
        let mut tx = lib.apply(&plan, &all_of(&plan)).unwrap();
        assert_eq!(stored(&lib, row), before);
        assert_eq!(lib.undo(&mut tx), RollbackResult::FullyRolledBack);
        assert_eq!(stored(&lib, row), before);
    }

    #[test]
    fn a_failed_apply_carries_nothing() {
        let mut lib = Lib::new();
        let (cue, one, two) = cue_set(&mut lib);
        let row = disc_check(&lib, &[&cue, &one, &two]);
        let plan = lib.preview(OrganisationMode::MoveRealFile, &[&cue, &one, &two]);
        let before = stored(&lib, row);
        lib.sql()
            .execute_batch("CREATE TRIGGER fail_move BEFORE UPDATE OF absolute_path_cached ON archives BEGIN SELECT RAISE(ABORT,'fixture database failure'); END;")
            .unwrap();
        assert!(lib.apply(&plan, &all_of(&plan)).is_err());
        assert_eq!(stored(&lib, row), before);
    }

    #[test]
    fn an_unverified_disc_check_moves_but_is_never_made_verified() {
        let mut lib = Lib::new();
        let (cue, one, two) = cue_set(&mut lib);
        let row = disc_check(&lib, &[&cue, &one, &two]);
        lib.sql()
            .execute(
                "UPDATE library_dat_identities SET verification_state='no_match' WHERE id=?1",
                [row],
            )
            .unwrap();
        let plan = lib.preview(OrganisationMode::MoveRealFile, &[&cue, &one, &two]);
        lib.apply(&plan, &all_of(&plan)).unwrap();
        assert_eq!(members(&lib, row).0[0].path, moved_to(&plan, &cue));
        let (state, count): (String, i64) = lib
            .sql()
            .query_row(
                "SELECT verification_state,(SELECT COUNT(*) FROM library_dat_identities) FROM library_dat_identities WHERE id=?1",
                [row],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((state.as_str(), count), ("no_match", 1));
    }
}

/// Build linked library: a complete disc set is linked together into one
/// folder with every name unchanged, so the sheet's references resolve
/// beside its links; only an incomplete or unsafe set is refused, and only
/// that set (owner decision 2026-11-23).
mod linked {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn linked_root(lib: &Lib) -> PathBuf {
        let root = lib.temp.path().join("linked");
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// The bulk linked preview as the page builds it (verified names for
    /// rows that have one, the set's own names for disc sets).
    fn preview(lib: &Lib, sources: &[&Path]) -> OrganisationPlan {
        let root = linked_root(lib);
        let candidates: Vec<OrganisationCandidate> = sources
            .iter()
            .map(|source| OrganisationCandidate {
                source_path: source.to_path_buf(),
                resolution: live_resolution_for(&lib.db, source, 1),
                canonical_name: Some(format!(
                    "Verified {}",
                    source.file_name().unwrap().to_string_lossy()
                )),
                content_classification: None,
                original_metadata: Default::default(),
            })
            .collect();
        let mut ignore = |_: crate::job_progress::JobProgress| {};
        let mut reporter = crate::job_progress::ProgressReporter::new(&mut ignore);
        let mut plan = build_organisation_plan_reporting(
            &OrganisationPlanRequest {
                master_root: &root,
                mode: OrganisationMode::BuildLinkedLibrary,
                content_policy: ContentSelectionPolicy::AllEntries,
                candidates: &candidates,
                generation: 1,
                unknown_folder: None,
                preferred_folders: None,
                link_target_roots: None,
            },
            None,
            &mut reporter,
        )
        .unwrap();
        guard_bulk_rename_plan(&lib.db, &mut plan, &RetroArchSaveLocations::default());
        prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
        plan
    }

    fn apply(
        lib: &Lib,
        plan: &OrganisationPlan,
        approved: &BTreeSet<String>,
    ) -> Result<RenameTransaction, String> {
        let mut tx = build_organisation_transaction(plan, approved, 1)?;
        apply_organisation_transaction(
            &mut tx,
            approved,
            1,
            TrustedRoots::from_paths([lib.root.clone(), plan.master_root.clone()]),
            &lib.journal(),
            &AtomicBool::new(false),
            plan.mode,
            &plan.master_root,
            &lib.db,
        )
        .map(|_| tx)
        .map_err(|error| error.to_string())
    }

    fn undo(lib: &Lib, plan: &OrganisationPlan, tx: &mut RenameTransaction) -> RollbackResult {
        let path =
            crate::dat::rename_apply::journal_path(&lib.journal(), &tx.transaction_id).unwrap();
        *tx = crate::dat::rename_apply::read_journal(&path).unwrap();
        rollback_organisation_transaction(
            tx,
            &lib.journal(),
            &AtomicBool::new(false),
            &plan.master_root,
        )
        .unwrap()
        .rollback
        .result
    }

    /// Inode, size and bytes of each original: links never change them.
    fn originals(paths: &[&PathBuf]) -> Vec<(u64, Vec<u8>)> {
        paths
            .iter()
            .map(|p| {
                let m = std::fs::symlink_metadata(p).unwrap();
                assert!(m.is_file(), "{} is still a regular file", p.display());
                (m.ino(), std::fs::read(p).unwrap())
            })
            .collect()
    }

    /// Every file of the set is linked, under its own name, in one folder,
    /// and every reference the sheet makes resolves beside the link.
    fn assert_linked_together(plan: &OrganisationPlan, sheet: &Path, members: &[&PathBuf]) {
        let folder = plan
            .entries
            .iter()
            .find(|e| e.source_path == sheet)
            .unwrap()
            .destination_path
            .parent()
            .unwrap()
            .to_path_buf();
        assert!(folder.starts_with(&plan.master_root));
        for member in members {
            let link = folder.join(member.file_name().unwrap());
            let meta = std::fs::symlink_metadata(&link).unwrap();
            assert!(meta.file_type().is_symlink(), "{}", link.display());
            assert_eq!(std::fs::read_link(&link).unwrap(), **member);
        }
        let kind = super::super::disc_sets::sheet_kind(sheet).unwrap();
        let text = std::fs::read_to_string(folder.join(sheet.file_name().unwrap())).unwrap();
        for reference in parse_references(kind, &text) {
            assert!(
                folder.join(&reference).exists(),
                "{reference} resolves beside the linked sheet"
            );
        }
    }

    #[test]
    fn a_single_disc_cue_bin_game_is_linked_whole_and_undo_leaves_the_originals() {
        let mut lib = Lib::new();
        let (cue, one, two) = cue_set(&mut lib);
        let plain = lib.game("Solo.iso", "solo", "PSX");
        let before = originals(&[&cue, &one, &two, &plain]);
        let plan = preview(&lib, &[&cue, &one, &two, &plain]);
        let rows = rows_of(&plan);
        for name in ["Game.cue", "Game (Track 1).bin", "Game_2.bin"] {
            assert_eq!(
                rows[name].0,
                OrganisationStatus::Suggested,
                "{name}: {}",
                rows[name].1
            );
        }
        for entry in plan.entries.iter().filter(|e| e.source_path != plain) {
            assert_eq!(entry.disc_set.as_deref(), Some(cue.as_path()));
            assert_eq!(
                entry.destination_path.file_name(),
                entry.source_path.file_name()
            );
        }
        // An ordinary game is still linked under its verified name.
        let solo = plan
            .entries
            .iter()
            .find(|e| e.source_path == plain)
            .unwrap();
        assert_eq!(solo.status, OrganisationStatus::Suggested);
        assert_eq!(solo.disc_set, None);
        assert!(solo.destination_path.ends_with("Verified Solo.iso"));

        let mut tx = apply(&lib, &plan, &all_of(&plan)).unwrap();
        assert_eq!(tx.state, TransactionState::Applied);
        assert_linked_together(&plan, &cue, &[&cue, &one, &two]);
        assert!(
            std::fs::symlink_metadata(&solo.destination_path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(originals(&[&cue, &one, &two, &plain]), before);

        assert_eq!(undo(&lib, &plan, &mut tx), RollbackResult::FullyRolledBack);
        for entry in &plan.entries {
            assert!(std::fs::symlink_metadata(&entry.destination_path).is_err());
        }
        assert_eq!(originals(&[&cue, &one, &two, &plain]), before);
    }

    #[test]
    fn a_multi_disc_playlist_and_a_dreamcast_gdi_are_linked_whole() {
        let mut lib = Lib::new();
        let m3u = lib.file(
            "Saga.m3u",
            "#EXTM3U\nSaga (Disc 1).chd\nSaga (Disc 2).chd\n",
        );
        let d1 = lib.game("Saga (Disc 1).chd", "disc one", "PSX");
        let d2 = lib.game("Saga (Disc 2).chd", "disc two", "PSX");
        let gdi = lib.game(
            "Crazy.gdi",
            "3\n1 0 4 2352 track01.bin 0\n2 600 0 2352 \"track 02.raw\" 0\n3 45000 4 2352 track03.bin 0\n",
            "Dreamcast",
        );
        let t1 = lib.file("track01.bin", "t1");
        let t2 = lib.file("track 02.raw", "t2");
        let t3 = lib.file("track03.bin", "t3");
        let all = [&m3u, &d1, &d2, &gdi, &t1, &t2, &t3];
        let before = originals(&all);
        let plan = preview(&lib, &all.map(|p| p.as_path()));
        for entry in &plan.entries {
            assert_eq!(entry.status, OrganisationStatus::Suggested, "{entry:?}");
        }
        let mut tx = apply(&lib, &plan, &all_of(&plan)).unwrap();
        assert_linked_together(&plan, &m3u, &[&m3u, &d1, &d2]);
        assert_linked_together(&plan, &gdi, &[&gdi, &t1, &t2, &t3]);
        let dreamcast = plan.entries.iter().find(|e| e.source_path == t2).unwrap();
        assert_eq!(dreamcast.platform.as_deref(), Some("Dreamcast"));
        assert_eq!(originals(&all), before);
        assert_eq!(undo(&lib, &plan, &mut tx), RollbackResult::FullyRolledBack);
        assert_eq!(originals(&all), before);
    }

    #[test]
    fn a_missing_track_refuses_only_that_set_with_the_reason() {
        let mut lib = Lib::new();
        let cue = lib.game(
            "Broken.cue",
            "FILE \"Broken (Track 1).bin\" BINARY\nFILE \"Broken (Track 2).bin\" BINARY\n",
            "PSX",
        );
        let present = lib.file("Broken (Track 1).bin", "track one");
        let plain = lib.game("Solo.iso", "solo", "PSX");
        let plan = preview(&lib, &[&cue, &present, &plain]);
        let rows = rows_of(&plan);
        for name in ["Broken.cue", "Broken (Track 1).bin"] {
            assert_eq!(rows[name].0, OrganisationStatus::Blocked, "{name}");
            assert!(
                rows[name].1.contains("cannot be linked as a whole"),
                "{}",
                rows[name].1
            );
            assert!(
                rows[name]
                    .1
                    .contains("Broken (Track 2).bin, named by Broken.cue, is missing"),
                "{}",
                rows[name].1
            );
            assert!(rows[name].1.contains("Nothing will change for this file"));
        }
        assert_eq!(rows["Solo.iso"].0, OrganisationStatus::Suggested);
        // Selecting a blocked file anyway never puts it in the operation.
        let mut sneak = all_of(&plan);
        sneak.insert(present.to_string_lossy().into_owned());
        if let Ok(tx) = build_organisation_transaction(&plan, &sneak, 1) {
            let json = serde_json::to_string(&tx).unwrap();
            assert!(!json.contains("Broken (Track 1).bin"), "{json}");
            assert!(!json.contains("Broken.cue"), "{json}");
        }
        let tx = apply(&lib, &plan, &all_of(&plan)).unwrap();
        assert_eq!(tx.state, TransactionState::Applied);
        let folder = plan
            .entries
            .iter()
            .find(|e| e.source_path == plain)
            .unwrap()
            .destination_path
            .parent()
            .unwrap()
            .to_path_buf();
        assert!(
            !folder.join("Broken.cue").exists() && !folder.join("Broken (Track 1).bin").exists()
        );
    }

    #[test]
    fn a_collision_or_a_partial_selection_refuses_the_whole_set() {
        let mut lib = Lib::new();
        let (cue, one, two) = cue_set(&mut lib);
        // Something else already has one track's name in the linked folder.
        let plan = preview(&lib, &[&cue, &one, &two]);
        let folder = plan.entries[0]
            .destination_path
            .parent()
            .unwrap()
            .to_path_buf();
        // A partial selection is refused before any change.
        let mut part = all_of(&plan);
        part.remove(two.to_string_lossy().as_ref());
        let refused = apply(&lib, &plan, &part).unwrap_err();
        assert!(refused.contains("whole disc set"), "{refused}");
        assert!(!folder.exists() || std::fs::read_dir(&folder).unwrap().next().is_none());

        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("Game_2.bin"), "someone else's file").unwrap();
        let plan = preview(&lib, &[&cue, &one, &two]);
        let rows = rows_of(&plan);
        assert_ne!(rows["Game_2.bin"].0, OrganisationStatus::Suggested);
        for name in ["Game.cue", "Game (Track 1).bin"] {
            assert_eq!(rows[name].0, OrganisationStatus::Blocked, "{name}");
            assert!(
                rows[name].1.contains("only with its whole disc set"),
                "{}",
                rows[name].1
            );
        }
        assert!(plan.suggested().next().is_none());
        assert_eq!(
            std::fs::read(folder.join("Game_2.bin")).unwrap(),
            b"someone else's file"
        );
        assert!(!folder.join("Game.cue").exists());
    }

    #[test]
    fn reorganising_existing_links_still_refuses_disc_set_files() {
        let mut lib = Lib::new();
        let (cue, one, _two) = cue_set(&mut lib);
        let mut plan = lib.preview(OrganisationMode::OrganiseSymlinkOnly, &[&cue, &one]);
        guard_bulk_rename_plan(&lib.db, &mut plan, &RetroArchSaveLocations::default());
        assert!(plan.suggested().next().is_none());
    }
}

/// Release review 2026-11-23: a disc set is never left split by Apply or
/// Undo. Failures are injected after a file has moved (cancel, a set file
/// changed, a destination taken); Undo keeps a set whole per set, so other
/// games still go back.
mod never_split {
    use super::*;
    use crate::dat::rename_apply::executor::test_hook;

    struct Setup {
        lib: Lib,
        set: [PathBuf; 3],
        other: PathBuf,
        plan: OrganisationPlan,
    }

    /// The set first, then one other game (or the other game first).
    fn setup(other_first: bool) -> Setup {
        let mut lib = Lib::new();
        let (cue, one, two) = cue_set(&mut lib);
        let other = lib.game(
            if other_first { "Aaa.iso" } else { "Zed.iso" },
            "another game",
            "PSX",
        );
        let order: Vec<&Path> = if other_first {
            vec![&other, &cue, &one, &two]
        } else {
            vec![&cue, &one, &two, &other]
        };
        let plan = lib.preview(OrganisationMode::MoveRealFile, &order);
        assert!(
            plan.entries
                .iter()
                .all(|entry| entry.status == OrganisationStatus::Suggested),
            "{plan:?}"
        );
        Setup {
            lib,
            set: [cue, one, two],
            other,
            plan,
        }
    }

    fn moved(plan: &OrganisationPlan, source: &Path) -> PathBuf {
        plan.entries
            .iter()
            .find(|entry| entry.source_path == source)
            .unwrap()
            .destination_path
            .clone()
    }

    fn apply_with(s: &Setup, hook: impl FnMut(usize, &AtomicBool) + 'static) -> RenameTransaction {
        test_hook::after_applied(hook);
        let result = s.lib.apply(&s.plan, &all_of(&s.plan));
        test_hook::clear();
        result.unwrap()
    }

    fn set_at_source(s: &Setup) {
        for path in &s.set {
            assert!(path.exists(), "{path:?} not back");
            assert!(
                !moved(&s.plan, path).exists(),
                "{path:?} left at the new place"
            );
        }
    }

    fn set_moved(s: &Setup) {
        for path in &s.set {
            assert!(!path.exists(), "{path:?} stayed behind");
            assert!(moved(&s.plan, path).exists());
        }
    }

    #[test]
    fn cancel_finishes_the_started_set_and_starts_nothing_else() {
        let s = setup(false);
        let mut tx = apply_with(&s, |count, cancel| {
            if count == 1 {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
        assert_eq!(tx.state, TransactionState::ApplyFailed);
        set_moved(&s);
        assert!(s.other.exists(), "nothing new starts after Cancel");
        assert_eq!(s.lib.undo(&mut tx), RollbackResult::FullyRolledBack);
        set_at_source(&s);
    }

    /// A window holding a whole set and another game: EmuWiz stops dead after
    /// each rename (before the journal records any as done). Recovery settles
    /// every file from the disk and Undo puts the set and the game back.
    #[test]
    fn a_window_with_a_set_stopped_after_any_rename_recovers_and_undoes() {
        let _windows = crate::dat::rename_apply::executor::WindowGuard::enter();
        for after in 1..=4 {
            let s = setup(false);
            test_hook::after_applied(move |count, _| {
                if count == after {
                    panic!("stopped dead after rename {after}");
                }
            });
            let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = s.lib.apply(&s.plan, &all_of(&s.plan));
            }))
            .is_err();
            test_hook::clear();
            assert!(stopped, "after={after}");
            let journal = std::fs::read_dir(s.lib.journal())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| path.extension().is_some_and(|ext| ext == "json"))
                .unwrap();
            let mut found = crate::dat::rename_apply::read_journal(&journal).unwrap();
            crate::dat::rename_apply::reconcile::reconcile_recovery(&mut found, &s.lib.journal())
                .unwrap();
            assert_eq!(
                s.lib.undo(&mut found),
                RollbackResult::FullyRolledBack,
                "after={after}"
            );
            set_at_source(&s);
            assert!(s.other.exists(), "after={after}");
        }
    }

    /// The same for Undo: EmuWiz stops dead after each reverse rename of a
    /// set and another game put back together. Recovery settles every file from
    /// the disk and a second Undo finishes, the set whole.
    #[test]
    fn an_undo_window_with_a_set_stopped_after_any_rename_recovers_and_finishes() {
        let _windows = crate::dat::rename_apply::executor::WindowGuard::enter();
        for after in 1..=4 {
            let s = setup(false);
            let mut tx = s.lib.apply(&s.plan, &all_of(&s.plan)).unwrap();
            set_moved(&s);
            crate::dat::rename_apply::rollback::set_after_reversal_hook(Some(Box::new(
                move |count| {
                    if count == after {
                        panic!("stopped dead after reverse rename {after}");
                    }
                },
            )));
            let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = s.lib.undo(&mut tx);
            }))
            .is_err();
            crate::dat::rename_apply::rollback::set_after_reversal_hook(None);
            assert!(stopped, "after={after}");
            let journal = std::fs::read_dir(s.lib.journal())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| path.extension().is_some_and(|ext| ext == "json"))
                .unwrap();
            let mut found = crate::dat::rename_apply::read_journal(&journal).unwrap();
            crate::dat::rename_apply::reconcile::reconcile_recovery(&mut found, &s.lib.journal())
                .unwrap();
            assert_eq!(
                s.lib.undo(&mut found),
                RollbackResult::FullyRolledBack,
                "after={after}"
            );
            set_at_source(&s);
            assert!(s.other.exists(), "after={after}");
        }
    }

    /// A Cancel inside a window of plain renames that follows a started set:
    /// the set is finished, the window's unreached renames stay planned (not
    /// left recorded in flight) and their files are where they were.
    #[test]
    fn cancel_in_a_window_after_a_set_leaves_the_unreached_planned() {
        let _windows = crate::dat::rename_apply::executor::WindowGuard::enter();
        let mut lib = Lib::new();
        let (cue, one, two) = cue_set(&mut lib);
        let others: Vec<PathBuf> = ["Zed1.iso", "Zed2.iso", "Zed3.iso"]
            .iter()
            .map(|name| lib.game(name, "another game", "PSX"))
            .collect();
        let mut order: Vec<&Path> = vec![&cue, &one, &two];
        order.extend(others.iter().map(|path| path.as_path()));
        let plan = lib.preview(OrganisationMode::MoveRealFile, &order);
        test_hook::after_applied(|count, cancel| {
            // The set's three files, then the first plain rename.
            if count == 4 {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
        let tx = lib.apply(&plan, &all_of(&plan)).unwrap();
        test_hook::clear();
        assert_eq!(tx.state, TransactionState::ApplyFailed);
        let state_of = |path: &Path| {
            tx.entries
                .iter()
                .find(|entry| entry.source_path == path)
                .unwrap()
                .state
        };
        assert!(!others[0].exists(), "the one in flight finished");
        for waiting in &others[1..] {
            assert!(waiting.exists(), "{waiting:?} must not move after Cancel");
            assert_eq!(
                state_of(waiting),
                crate::dat::rename_apply::EntryState::Planned,
                "{waiting:?}"
            );
        }
    }

    /// The not-yet-moved files of the set, in `count`'s hook.
    fn waiting(set: &[PathBuf; 3]) -> Vec<PathBuf> {
        set.iter().filter(|path| path.exists()).cloned().collect()
    }

    #[test]
    fn a_set_file_changed_mid_apply_puts_the_whole_set_back() {
        let s = setup(false);
        let set = s.set.clone();
        let mut tx = apply_with(&s, move |count, _| {
            if count == 1 {
                let file = &waiting(&set)[0];
                std::fs::write(file, "changed during Apply").unwrap();
            }
        });
        assert_eq!(tx.state, TransactionState::ApplyFailed);
        set_at_source(&s);
        assert!(s.other.exists());
        // Nothing is left for Undo to split; a later Undo is harmless.
        assert!(matches!(
            s.lib.undo(&mut tx),
            RollbackResult::FullyRolledBack
        ));
        set_at_source(&s);
    }

    #[test]
    fn a_destination_taken_mid_apply_is_never_overwritten_and_the_set_goes_back() {
        let s = setup(false);
        let set = s.set.clone();
        let plan = s.plan.clone();
        let taken = std::rc::Rc::new(std::cell::RefCell::new(None));
        let record = taken.clone();
        let mut tx = apply_with(&s, move |count, _| {
            if count == 1 {
                let target = moved(&plan, &waiting(&set)[0]);
                std::fs::write(&target, "someone else's file").unwrap();
                *record.borrow_mut() = Some(target);
            }
        });
        assert_eq!(tx.state, TransactionState::ApplyFailed);
        let taken = taken.borrow().clone().unwrap();
        assert_eq!(
            std::fs::read_to_string(&taken).unwrap(),
            "someone else's file"
        );
        for path in &s.set {
            assert!(path.exists(), "{path:?} not back");
        }
        assert!(s.other.exists());
        std::fs::remove_file(&taken).unwrap();
        assert_eq!(s.lib.undo(&mut tx), RollbackResult::FullyRolledBack);
        set_at_source(&s);
    }

    #[test]
    fn a_set_that_cannot_move_whole_does_not_start() {
        let s = setup(true);
        let two = s.set[2].clone();
        let mut tx = apply_with(&s, move |count, _| {
            if count == 1 {
                std::fs::write(&two, "changed before the set started").unwrap();
            }
        });
        assert_eq!(tx.state, TransactionState::ApplyFailed);
        set_at_source(&s);
        assert!(!s.other.exists(), "the game before the set moved");
        let failed = tx
            .entries
            .iter()
            .find(|entry| entry.state == crate::dat::rename_apply::EntryState::ApplyFailed)
            .unwrap();
        assert!(
            failed
                .failure_reason
                .as_deref()
                .unwrap()
                .contains("nothing of the disc set"),
            "{failed:?}"
        );
        assert_eq!(s.lib.undo(&mut tx), RollbackResult::FullyRolledBack);
        assert!(s.other.exists());
    }

    fn undo_keeps_the_set_whole(s: &Setup, tx: &mut RenameTransaction, why: &str) {
        match s.lib.undo(tx) {
            RollbackResult::PartiallyRolledBack {
                rolled_back,
                failed,
            } => {
                assert_eq!(rolled_back, vec![s.other.clone()], "only the other game");
                assert!(
                    failed
                        .iter()
                        .all(|(_, reason)| reason.contains("kept with its disc set")
                            && reason.contains(why)),
                    "{failed:?}"
                );
            }
            other => panic!("{other:?}"),
        }
        for path in &s.set {
            assert!(moved(&s.plan, path).exists(), "{path:?} left its set");
        }
        assert!(s.other.exists(), "an unaffected game is still restored");
    }

    #[test]
    fn undo_keeps_a_changed_set_whole_and_restores_the_other_games() {
        let s = setup(false);
        let mut tx = s.lib.apply(&s.plan, &all_of(&s.plan)).unwrap();
        assert_eq!(tx.state, TransactionState::Applied);
        std::fs::write(moved(&s.plan, &s.set[1]), "edited after the move").unwrap();
        undo_keeps_the_set_whole(&s, &mut tx, "has changed since it was moved");
        assert_eq!(
            std::fs::read_to_string(moved(&s.plan, &s.set[1])).unwrap(),
            "edited after the move",
            "modified data is never overwritten"
        );
    }

    #[test]
    fn undo_keeps_a_set_whose_old_place_is_taken_and_finishes_once_it_is_free() {
        let s = setup(false);
        let mut tx = s.lib.apply(&s.plan, &all_of(&s.plan)).unwrap();
        std::fs::write(&s.set[2], "someone else's file").unwrap();
        undo_keeps_the_set_whole(&s, &mut tx, "something now occupies");
        assert_eq!(
            std::fs::read_to_string(&s.set[2]).unwrap(),
            "someone else's file"
        );
        std::fs::remove_file(&s.set[2]).unwrap();
        assert_eq!(s.lib.undo(&mut tx), RollbackResult::FullyRolledBack);
        set_at_source(&s);
    }

    #[test]
    fn a_set_file_that_cannot_go_back_mid_undo_keeps_the_set_whole_at_its_new_place() {
        let s = setup(false);
        let mut tx = s.lib.apply(&s.plan, &all_of(&s.plan)).unwrap();
        assert_eq!(tx.state, TransactionState::Applied);
        // Undo puts the other game back first, then the set; after the first
        // set file is back, another set file's old place is taken.
        let set = s.set.clone();
        let taken = std::rc::Rc::new(std::cell::RefCell::new(None));
        let record = taken.clone();
        crate::dat::rename_apply::rollback::set_after_reversal_hook(Some(Box::new(move |count| {
            if count == 2 {
                let target = set.iter().find(|path| !path.exists()).unwrap().clone();
                std::fs::write(&target, "someone else's file").unwrap();
                *record.borrow_mut() = Some(target);
            }
        })));
        let result = s.lib.undo(&mut tx);
        crate::dat::rename_apply::rollback::set_after_reversal_hook(None);
        match result {
            RollbackResult::PartiallyRolledBack {
                rolled_back,
                failed,
            } => {
                assert_eq!(rolled_back, vec![s.other.clone()], "{failed:?}");
                assert!(
                    failed
                        .iter()
                        .any(|(_, reason)| reason.contains("moved forward again")),
                    "{failed:?}"
                );
                assert!(
                    !failed
                        .iter()
                        .any(|(_, reason)| reason.contains("DISC SET NOT WHOLE")),
                    "{failed:?}"
                );
            }
            other => panic!("{other:?}"),
        }
        let taken = taken.borrow().clone().unwrap();
        assert_eq!(
            std::fs::read_to_string(&taken).unwrap(),
            "someone else's file"
        );
        for path in &s.set {
            assert!(moved(&s.plan, path).exists(), "{path:?} not with its set");
        }
        assert!(s.other.exists());
        // Undo again while the old place is still taken: still nothing of
        // the set moves, and the occupant is untouched (review 2026-11-23).
        for _ in 0..2 {
            let again = s.lib.undo(&mut tx);
            assert!(
                !matches!(again, RollbackResult::FullyRolledBack),
                "{again:?}"
            );
            for path in &s.set {
                assert!(moved(&s.plan, path).exists(), "{path:?} split on retry");
            }
            assert_eq!(
                std::fs::read_to_string(&taken).unwrap(),
                "someone else's file"
            );
        }
        std::fs::remove_file(&taken).unwrap();
        assert_eq!(s.lib.undo(&mut tx), RollbackResult::FullyRolledBack);
        set_at_source(&s);
    }

    #[test]
    fn a_failed_apply_whose_set_cannot_be_put_back_says_where_every_file_is() {
        let s = setup(false);
        let set = s.set.clone();
        let occupied = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let record = occupied.clone();
        test_hook::after_applied(move |count, _| {
            if count == 1 {
                // One set file moved: change a waiting one (Apply stops) and
                // take the moved one's old place (the repair cannot go back).
                let moved_one = set.iter().find(|path| !path.exists()).unwrap().clone();
                let waiting_one = waiting(&set)[0].clone();
                std::fs::write(&waiting_one, "changed during Apply").unwrap();
                std::fs::write(&moved_one, "someone else's file").unwrap();
                record.borrow_mut().push(moved_one);
            }
        });
        let result = s.lib.apply(&s.plan, &all_of(&s.plan));
        test_hook::clear();
        let error = result.unwrap_err();
        assert!(error.contains("DISC SET NOT WHOLE"), "{error}");
        assert!(
            error.contains("(new place)") && error.contains("(old place)"),
            "{error}"
        );
        let occupant = occupied.borrow()[0].clone();
        assert_eq!(
            std::fs::read_to_string(&occupant).unwrap(),
            "someone else's file"
        );
        assert!(
            moved(&s.plan, &occupant).exists(),
            "never overwritten, never lost"
        );
        // The reported recovery: free the old place, Undo again.
        std::fs::remove_file(&occupant).unwrap();
        let journal = std::fs::read_dir(s.lib.journal())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "json"))
            .unwrap();
        let mut tx = crate::dat::rename_apply::read_journal(&journal).unwrap();
        assert_eq!(s.lib.undo(&mut tx), RollbackResult::FullyRolledBack);
        set_at_source(&s);
    }

    /// A playlist set left split by an unrecovered failure (the repair's
    /// way back is blocked): a fresh preview, in every mode and over any
    /// selection, offers none of its files for rename, move or link.
    #[test]
    fn an_unrecovered_split_playlist_set_is_refused_by_every_later_preview() {
        let mut lib = Lib::new();
        let m3u = lib.file(
            "Saga.m3u",
            "#EXTM3U\nSaga (Disc 1).chd\nSaga (Disc 2).chd\n",
        );
        let one = lib.game("Saga (Disc 1).chd", "disc one", "PSX");
        let two = lib.game("Saga (Disc 2).chd", "disc two", "PSX");
        let set = [m3u.clone(), one.clone(), two.clone()];
        let plan = lib.preview(OrganisationMode::MoveRealFile, &[&m3u, &one, &two]);
        let hook_set = set.clone();
        let occupied = std::rc::Rc::new(std::cell::RefCell::new(None));
        let record = occupied.clone();
        test_hook::after_applied(move |count, _| {
            if count == 1 {
                let moved_one = hook_set.iter().find(|path| !path.exists()).unwrap().clone();
                let waiting_one = waiting(&hook_set)[0].clone();
                std::fs::write(&waiting_one, "changed during Apply").unwrap();
                std::fs::write(&moved_one, "someone else's file").unwrap();
                *record.borrow_mut() = Some(moved_one);
            }
        });
        let result = lib.apply(&plan, &all_of(&plan));
        test_hook::clear();
        assert!(result.unwrap_err().contains("DISC SET NOT WHOLE"));
        let occupant = occupied.borrow().clone().unwrap();
        // Where each set file is now (the occupant at an old path is not one).
        let set_files: Vec<PathBuf> = set
            .iter()
            .map(|old| {
                let new = moved(&plan, old);
                if new.exists() { new } else { old.clone() }
            })
            .collect();
        let at_new = set_files.iter().filter(|path| !set.contains(path)).count();
        assert!((1..3).contains(&at_new), "the set is split: {set_files:?}");
        assert!(set_files.iter().all(|path| path.exists()));
        let discs: Vec<&PathBuf> = set_files
            .iter()
            .filter(|path| path.extension().is_some_and(|ext| ext == "chd"))
            .collect();
        assert_eq!(discs.len(), 2);
        let selections: Vec<Vec<&Path>> =
            std::iter::once(set_files.iter().map(PathBuf::as_path).collect::<Vec<_>>())
                .chain(set_files.iter().map(|path| vec![path.as_path()]))
                .collect();
        for mode in [
            OrganisationMode::RenameInPlace,
            OrganisationMode::MoveRealFile,
            OrganisationMode::BuildLinkedLibrary,
        ] {
            for selection in &selections {
                let fresh = lib.preview(mode, selection);
                for entry in &fresh.entries {
                    if set_files.contains(&entry.source_path) {
                        assert_ne!(
                            entry.status,
                            OrganisationStatus::Suggested,
                            "{mode:?} {selection:?} offers {:?}: {entry:?}",
                            entry.source_path
                        );
                    }
                }
                // Nothing of the set can be approved and applied either.
                let approved: BTreeSet<String> = selection
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect();
                // Apply re-reads the journals: refused before anything is built.
                let refused = super::super::rename_guard::refuse_split_disc_sets(
                    &fresh,
                    &approved,
                    &lib.journal(),
                );
                let touches_set = selection
                    .iter()
                    .any(|path| set_files.iter().any(|f| f == path));
                assert_eq!(refused.is_err(), touches_set, "{mode:?} {selection:?}");
                if let Ok(tx) = build_organisation_transaction(&fresh, &approved, 1) {
                    assert!(
                        tx.entries
                            .iter()
                            .all(|e| !set_files.contains(&e.source_path)),
                        "{mode:?} {selection:?} would change a set file"
                    );
                }
            }
        }
        // Every set file is still exactly where it was.
        assert!(set_files.iter().all(|path| path.exists()));
        assert_eq!(
            std::fs::read_to_string(&occupant).unwrap(),
            "someone else's file"
        );
    }

    /// Review (PR #536): Cancel during Undo, after one file of a set went
    /// back, finishes that set and stops before the next game.
    #[test]
    fn cancel_during_undo_finishes_the_started_set() {
        let s = setup(true); // Aaa.iso first, so Undo reaches the set first
        let mut tx = s.lib.apply(&s.plan, &all_of(&s.plan)).unwrap();
        assert_eq!(tx.state, TransactionState::Applied);
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        crate::dat::rename_apply::rollback::set_after_reversal_hook(Some(Box::new(move |count| {
            if count == 1 {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        })));
        let path =
            crate::dat::rename_apply::journal_path(&s.lib.journal(), &tx.transaction_id).unwrap();
        tx = crate::dat::rename_apply::read_journal(&path).unwrap();
        let result =
            rollback_organisation_transaction(&mut tx, &s.lib.journal(), &cancel, &s.lib.root);
        crate::dat::rename_apply::rollback::set_after_reversal_hook(None);
        assert!(!matches!(
            result.unwrap().rollback.result,
            RollbackResult::FullyRolledBack
        ));
        set_at_source(&s);
        assert!(!s.other.exists(), "the next game is left for a later Undo");
        assert_eq!(s.lib.undo(&mut tx), RollbackResult::FullyRolledBack);
        assert!(s.other.exists());
    }

    fn inode(path: &Path) -> u64 {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(path).unwrap().ino()
    }

    /// Moves every file of the set, wherever it is now, out of the library
    /// (as a disk that drops out would); returns where each went.
    fn take_set_away(lib: &Lib, set: &[PathBuf], new_of: &[PathBuf]) -> Vec<PathBuf> {
        let away = lib.temp.path().join("not attached");
        std::fs::create_dir_all(&away).unwrap();
        set.iter()
            .zip(new_of)
            .enumerate()
            .map(|(i, (old, new))| {
                let here = if new.exists() { new } else { old };
                let held = away.join(i.to_string());
                std::fs::rename(here, &held).unwrap();
                held
            })
            .collect()
    }

    /// Review (final candidate): an Apply interrupted part-way through a
    /// disc set, after which no file of the set is at either recorded place,
    /// is never reported as a normal Apply.
    #[test]
    fn an_interrupted_set_with_every_file_gone_is_never_a_normal_apply() {
        let s = setup(false);
        let set = s.set.to_vec();
        let new_of: Vec<PathBuf> = set.iter().map(|p| moved(&s.plan, p)).collect();
        let before: Vec<u64> = set.iter().map(|p| inode(p)).collect();
        let held = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let record = held.clone();
        let (hook_set, hook_new) = (set.clone(), new_of.clone());
        let hook_lib = s.lib.temp.path().to_path_buf();
        test_hook::after_applied(move |count, _| {
            if count == 1 {
                let away = hook_lib.join("not attached");
                std::fs::create_dir_all(&away).unwrap();
                for (i, (old, new)) in hook_set.iter().zip(&hook_new).enumerate() {
                    let here = if new.exists() { new } else { old };
                    let to = away.join(i.to_string());
                    std::fs::rename(here, &to).unwrap();
                    record.borrow_mut().push(to);
                }
            }
        });
        let result = s.lib.apply(&s.plan, &all_of(&s.plan));
        test_hook::clear();
        let Err(error) = result else {
            panic!(
                "Apply reported a normal result although no file of the interrupted set was found"
            );
        };
        assert!(error.contains("DISC SET NOT WHOLE"), "{error}");
        assert!(error.contains("not found"), "{error}");
        let held = held.borrow();
        assert_eq!(held.iter().map(|p| inode(p)).collect::<Vec<_>>(), before);
        assert!(
            set.iter().chain(&new_of).all(|p| !p.exists()),
            "nothing recreated"
        );
        let mut journals = crate::dat::rename_apply::journal::list_journals(&s.lib.journal()).0;
        assert_eq!(journals.len(), 1);
        assert_ne!(journals.remove(0).state, TransactionState::Applied);
    }

    /// The same for Undo: an applied set with no file at either recorded
    /// place is never reported as undone, and the set is named.
    #[test]
    fn undo_of_a_set_with_every_file_gone_names_the_set() {
        let s = setup(false);
        let mut tx = s.lib.apply(&s.plan, &all_of(&s.plan)).unwrap();
        assert_eq!(tx.state, TransactionState::Applied);
        let set = s.set.to_vec();
        let new_of: Vec<PathBuf> = set.iter().map(|p| moved(&s.plan, p)).collect();
        let before: Vec<u64> = new_of.iter().map(|p| inode(p)).collect();
        let held = take_set_away(&s.lib, &set, &new_of);
        let result = s.lib.undo(&mut tx);
        let failed = match &result {
            RollbackResult::FullyRolledBack => panic!("Undo reported done with the set gone"),
            RollbackResult::PartiallyRolledBack { failed, .. }
            | RollbackResult::RollbackFailed { failed } => failed.clone(),
        };
        assert!(
            failed
                .iter()
                .any(|(_, reason)| reason.contains("DISC SET NOT WHOLE")),
            "{failed:?}"
        );
        assert_eq!(held.iter().map(|p| inode(p)).collect::<Vec<_>>(), before);
        assert!(
            set.iter().chain(&new_of).all(|p| !p.exists()),
            "nothing recreated"
        );
    }

    /// The defect through Bulk Rename's own journals (option B): a custom
    /// rename of the cue after Bulk Rename moved the set does not lock it;
    /// a fresh preview offers the whole renamed set again.
    #[test]
    fn a_custom_rename_after_bulk_rename_does_not_lock_the_set() {
        use super::super::game_rename::{
            RetroArchSaveLocations, apply_game_rename, preview_game_rename,
        };
        let s = setup(false);
        let tx = s.lib.apply(&s.plan, &all_of(&s.plan)).unwrap();
        assert_eq!(tx.state, TransactionState::Applied);
        let cue = moved(&s.plan, &s.set[0]);
        let none = RetroArchSaveLocations::default();
        let preview = preview_game_rename(&s.lib.db, &cue, "My Custom Name", 1, &none).unwrap();
        apply_game_rename(
            &preview,
            &crate::dat::rom_organisation::game_rename::approve_preview(
                &[&preview],
                crate::dat::rom_organisation::game_rename::ApprovalSurface::RenamePageButton,
            ),
            &s.lib.db,
            &s.lib.journal(),
            &AtomicBool::new(false),
            &none,
        )
        .unwrap();
        let renamed = cue.with_file_name("My Custom Name.cue");
        assert!(renamed.exists() && !cue.exists());
        let tracks = [moved(&s.plan, &s.set[1]), moved(&s.plan, &s.set[2])];
        let fresh = s.lib.preview(
            OrganisationMode::MoveRealFile,
            &[renamed.as_path(), tracks[0].as_path(), tracks[1].as_path()],
        );
        assert_eq!(fresh.entries.len(), 3, "the whole renamed set is offered");
        for entry in &fresh.entries {
            assert_ne!(entry.status, OrganisationStatus::Blocked, "{entry:?}");
            assert!(
                !entry
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("in two places")),
                "{entry:?}"
            );
        }
        let approved: BTreeSet<String> = [&renamed, &tracks[0], &tracks[1]]
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert!(
            super::super::rename_guard::refuse_split_disc_sets(&fresh, &approved, &s.lib.journal())
                .is_ok()
        );
    }
}

/// #540: a moved disc set taken apart by hand, then put right, is undone
/// without help from the command line.
mod put_right_by_hand {
    use super::*;

    struct Set {
        lib: Lib,
        tx: RenameTransaction,
        /// The disc handled by hand: where it was, and where Apply put it.
        old: PathBuf,
        new: PathBuf,
        sources: Vec<PathBuf>,
    }

    fn scan(lib: &mut Lib) {
        let config = crate::Config {
            configured_source_roots: None,
            source_folders: vec![lib.root.clone()],
            mount_root: lib.temp.path().join("mount"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        };
        crate::scan_and_persist(&mut lib.db, &config, "test").unwrap();
    }

    fn moved_set() -> Set {
        let mut lib = Lib::new();
        let m3u = lib.file(
            "Saga.m3u",
            "#EXTM3U\nSaga (Disc 1).chd\nSaga (Disc 2).chd\n",
        );
        let one = lib.game("Saga (Disc 1).chd", "disc one", "PSX");
        let two = lib.game("Saga (Disc 2).chd", "disc two", "PSX");
        // As in a real library: every file was scanned before it was moved.
        scan(&mut lib);
        let plan = lib.preview(OrganisationMode::MoveRealFile, &[&m3u, &one, &two]);
        let new = plan
            .entries
            .iter()
            .find(|entry| entry.source_path == one)
            .unwrap()
            .destination_path
            .clone();
        let tx = lib.apply(&plan, &all_of(&plan)).unwrap();
        assert_eq!(tx.state, TransactionState::Applied);
        scan(&mut lib);
        Set {
            lib,
            tx,
            old: one.clone(),
            new,
            sources: vec![m3u, one, two],
        }
    }

    /// As [`Lib::undo`], from the journal, keeping a refusal.
    fn undo(set: &mut Set) -> Result<RollbackResult, String> {
        let path =
            crate::dat::rename_apply::journal_path(&set.lib.journal(), &set.tx.transaction_id)
                .unwrap();
        set.tx = crate::dat::rename_apply::read_journal(&path).unwrap();
        let before = set.tx.clone();
        let result = rollback_organisation_transaction(
            &mut set.tx,
            &set.lib.journal(),
            &AtomicBool::new(false),
            &set.lib.root,
        )
        .map(|outcome| outcome.rollback.result);
        if result.is_err() {
            assert_eq!(set.tx, before, "a refused Undo starts nothing");
            assert_eq!(
                crate::dat::rename_apply::read_journal(&path).unwrap(),
                before,
                "and leaves the journal as it was"
            );
        }
        result
    }

    /// The disc goes back by hand, a scan sees it there, and it returns to
    /// where Apply put it. The library is not scanned again yet.
    fn out_and_back(set: &mut Set) {
        std::fs::rename(&set.new, &set.old).unwrap();
        scan(&mut set.lib);
        let split = undo(set).unwrap_err();
        assert!(split.contains("Undo cannot start yet"), "{split}");
        assert!(split.contains("kept with its disc set"), "{split}");
        std::fs::rename(&set.old, &set.new).unwrap();
    }

    fn leftover(set: &Set) -> i64 {
        set.lib
            .sql()
            .query_row(
                "SELECT id FROM archives WHERE absolute_path_cached=?1 AND last_verified_missing_at IS NOT NULL",
                [std::os::unix::ffi::OsStrExt::as_bytes(set.old.as_os_str())],
                |row| row.get(0),
            )
            .expect("the scan left a missing entry at the original path")
    }

    #[test]
    fn undo_works_after_the_file_is_put_back_and_scanned() {
        let mut set = moved_set();
        let game = set.lib.id(&set.new);
        out_and_back(&mut set);
        // Put back, but the library has not looked since.
        let unscanned = undo(&mut set).unwrap_err();
        assert!(unscanned.contains("scan its game folder"), "{unscanned}");
        assert!(!unscanned.contains("Query returned no rows"), "{unscanned}");
        scan(&mut set.lib);
        let left = leftover(&set);
        // Everything the person saved for the game, and for another game.
        set.lib.db.set_manual_platform(game, "PSX").unwrap();
        favourite(&set, game);
        let other = other_game(&mut set);
        favourite(&set, other);
        let saved = saved_rows(&set);
        assert_eq!(undo(&mut set).unwrap(), RollbackResult::FullyRolledBack);
        assert_eq!(saved_rows(&set), saved, "no saved row changed");
        assert_eq!(
            place(&set, left),
            (set.new.clone(), true),
            "the leftover entry is kept, still missing"
        );
        for path in &set.sources {
            assert!(path.exists(), "{path:?} not back");
        }
        assert_eq!(set.lib.id(&set.old), game, "the game keeps its own entry");
        let rows: i64 = set
            .lib
            .sql()
            .query_row(
                "SELECT COUNT(*) FROM archives WHERE absolute_path_cached=?1",
                [std::os::unix::ffi::OsStrExt::as_bytes(set.old.as_os_str())],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1);

        // Organising again: only the set whose place the kept entry holds is
        // refused, in plain words; an unrelated game still moves.
        let other_path = set.lib.root.join("incoming/psx/Elsewhere.chd");
        assert!(other_path.is_file());
        let mut again: Vec<&Path> = set.sources.iter().map(PathBuf::as_path).collect();
        again.push(&other_path);
        let plan = set.lib.preview(OrganisationMode::MoveRealFile, &again);
        let entry = |path: &Path| plan.entries.iter().find(|e| e.source_path == path).unwrap();
        for path in &set.sources {
            assert_eq!(entry(path).status, OrganisationStatus::Blocked, "{path:?}");
        }
        let why = entry(&set.old).reason.clone().unwrap();
        assert!(why.contains(&format!("missing entry (id {left})")), "{why}");
        assert_eq!(entry(&other_path).status, OrganisationStatus::Suggested);
        set.lib.apply(&plan, &all_of(&plan)).unwrap();
        assert!(!other_path.exists() && set.old.exists());
        assert_eq!(place(&set, left), (set.new.clone(), true), "still kept");
    }

    /// The set as Folder platform check journals it: the companion tag only.
    fn companion_tags_only(set: &mut Set) {
        use crate::database::organisation_paths::{COMPANION_KEY, DISC_SET_KEY};
        let lead = set.sources[0].to_string_lossy().into_owned();
        for entry in &mut set.tx.entries {
            entry.unknown.remove(DISC_SET_KEY);
            entry.unknown.remove(COMPANION_KEY);
            if entry.source_path != set.sources[0] {
                entry
                    .unknown
                    .insert(COMPANION_KEY.into(), serde_json::json!({ "lead": lead }));
            }
        }
        // The order that journal writes: the playlist, then its discs.
        let order = set.sources.clone();
        set.tx
            .entries
            .sort_by_key(|entry| order.iter().position(|path| *path == entry.source_path));
        crate::dat::rename_apply::journal::write_journal(&set.lib.journal(), &set.tx).unwrap();
    }

    fn all_still_moved(set: &Set) {
        for entry in &set.tx.entries {
            assert!(entry.destination_path.exists(), "{entry:?}");
            assert!(!entry.source_path.exists(), "{entry:?}");
        }
    }

    /// #575 review: one disc the library does not list keeps the whole set.
    #[test]
    fn a_companion_only_set_is_never_split_by_a_library_refusal() {
        let mut set = moved_set();
        companion_tags_only(&mut set);
        let last = set.tx.entries[2].destination_path.clone();
        set.lib
            .sql()
            .execute(
                "UPDATE archives SET last_verified_missing_at='2026-01-01T00:00:00Z' WHERE absolute_path_cached=?1",
                [std::os::unix::ffi::OsStrExt::as_bytes(last.as_os_str())],
            )
            .unwrap();
        let refused = undo(&mut set).unwrap_err();
        assert!(refused.contains("Undo was not started"), "{refused}");
        all_still_moved(&set);
        scan(&mut set.lib);
        assert_eq!(undo(&mut set).unwrap(), RollbackResult::FullyRolledBack);
        assert!(set.sources.iter().all(|path| path.exists()));
    }

    /// The same when another program holds the library for the whole Undo,
    /// and the discs after the refused one are not waited for one by one.
    #[test]
    fn a_companion_only_set_stays_whole_while_the_library_is_locked() {
        let mut set = moved_set();
        companion_tags_only(&mut set);
        let holder = set.lib.sql();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let result = undo(&mut set);
        assert!(
            !matches!(result, Ok(RollbackResult::FullyRolledBack)),
            "{result:?}"
        );
        all_still_moved(&set);
        holder.execute_batch("ROLLBACK").unwrap();
        assert_eq!(undo(&mut set).unwrap(), RollbackResult::FullyRolledBack);
        assert!(set.sources.iter().all(|path| path.exists()));
    }

    /// A library load still reading when the Undo commits (the load that
    /// follows every rename) must not fail the Undo: the commit waits for it.
    #[test]
    fn a_library_load_still_reading_does_not_fail_the_undo_commit() {
        let mut set = moved_set();
        let path = set.lib.db.path().to_path_buf();
        let (ready, started) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let reading = Connection::open(&path).unwrap();
            reading.execute_batch("BEGIN").unwrap();
            let _: i64 = reading
                .query_row("SELECT count(*) FROM archives", [], |r| r.get(0))
                .unwrap();
            ready.send(()).unwrap();
            // Longer than the 5 seconds one commit attempt waits.
            std::thread::sleep(std::time::Duration::from_secs(7));
            reading.execute_batch("ROLLBACK").unwrap();
        });
        started.recv().unwrap();
        let result = undo(&mut set);
        reader.join().unwrap();
        assert_eq!(result.unwrap(), RollbackResult::FullyRolledBack);
        assert!(set.sources.iter().all(|path| path.exists()));
    }

    /// If a reader outlasts the wait, nothing is lost: the files stay
    /// consistent and pressing Undo again finishes it.
    #[test]
    fn an_undo_commit_a_reader_outlasts_finishes_when_pressed_again() {
        let mut set = moved_set();
        let reading = Connection::open(set.lib.db.path()).unwrap();
        reading.execute_batch("BEGIN").unwrap();
        let _: i64 = reading
            .query_row("SELECT count(*) FROM archives", [], |r| r.get(0))
            .unwrap();
        crate::database::organisation_paths::COMMIT_WAIT_OVERRIDE
            .with(|w| w.set(Some(std::time::Duration::ZERO)));
        let first = undo(&mut set);
        crate::database::organisation_paths::COMMIT_WAIT_OVERRIDE.with(|w| w.set(None));
        assert!(
            !matches!(first, Ok(RollbackResult::FullyRolledBack)),
            "{first:?}"
        );
        let moved_on = set.sources.iter().filter(|path| path.exists()).count();
        assert!(moved_on == 0 || moved_on == set.sources.len(), "{moved_on}");
        reading.execute_batch("ROLLBACK").unwrap();
        assert_eq!(undo(&mut set).unwrap(), RollbackResult::FullyRolledBack);
        assert!(set.sources.iter().all(|path| path.exists()));
    }

    /// After the first disc went back no other program can take the library,
    /// so the set goes back whole; one that tries is told it is busy.
    #[test]
    fn a_library_cannot_be_locked_part_way_through_a_set() {
        for companion_only in [false, true] {
            for after in [1, 2] {
                let mut set = moved_set();
                if companion_only {
                    companion_tags_only(&mut set);
                }
                let tried = std::rc::Rc::new(std::cell::RefCell::new(None));
                let (try_at, path) = (tried.clone(), set.lib.db.path().to_path_buf());
                crate::dat::rename_apply::rollback::set_after_reversal_hook(Some(Box::new(
                    move |count| {
                        if count == after {
                            let other = Connection::open(&path).unwrap();
                            other.busy_timeout(std::time::Duration::ZERO).unwrap();
                            let taken = other.execute_batch("BEGIN IMMEDIATE");
                            *try_at.borrow_mut() = Some(taken.map_err(|e| e.to_string()));
                        }
                    },
                )));
                let result = undo(&mut set);
                crate::dat::rename_apply::rollback::set_after_reversal_hook(None);
                let refused = tried.borrow_mut().take().expect("the hook ran");
                assert_eq!(refused, Err("database is locked".to_string()));
                assert_eq!(result.unwrap(), RollbackResult::FullyRolledBack);
                assert!(set.sources.iter().all(|path| path.exists()));
                for path in &set.sources[1..] {
                    set.lib.id(path);
                }
            }
        }
    }

    /// #591 review: another program goes for the library after a file went
    /// back and holds it if it can; released, a scan runs, then Undo is tried
    /// again. Whoever won, every game ends at its old place in its own entry.
    #[test]
    fn a_scan_after_the_library_was_taken_mid_set_never_blocks_undo() {
        for companion_only in [false, true] {
            for after in [1, 2] {
                let mut set = moved_set();
                if companion_only {
                    companion_tags_only(&mut set);
                }
                let ids: Vec<i64> = set.tx.entries.iter().map(|e| row_at(&set, e)).collect();
                let count_before = all_rows(&set).len();
                let held = std::rc::Rc::new(std::cell::RefCell::new(None));
                let (hold, path) = (held.clone(), set.lib.db.path().to_path_buf());
                crate::dat::rename_apply::rollback::set_after_reversal_hook(Some(Box::new(
                    move |count| {
                        if count == after {
                            let other = Connection::open(&path).unwrap();
                            other.busy_timeout(std::time::Duration::ZERO).unwrap();
                            if other.execute_batch("BEGIN IMMEDIATE").is_ok() {
                                *hold.borrow_mut() = Some(other);
                            }
                        }
                    },
                )));
                let _ = undo(&mut set);
                crate::dat::rename_apply::rollback::set_after_reversal_hook(None);
                held.borrow_mut().take();
                let moved_on = set.sources.iter().filter(|path| path.exists()).count();
                assert!(moved_on == 0 || moved_on == set.sources.len(), "{moved_on}");
                scan(&mut set.lib);
                if moved_on == 0 {
                    assert_eq!(undo(&mut set).unwrap(), RollbackResult::FullyRolledBack);
                }
                for (entry, id) in set.tx.entries.iter().zip(ids) {
                    assert!(entry.source_path.exists());
                    if id != 0 {
                        assert_eq!(set.lib.id(&entry.source_path), id);
                    }
                }
                scan(&mut set.lib);
                assert_eq!(all_rows(&set).len(), count_before, "no second entry");
            }
        }
    }

    /// The library is busy from the start, the Undo is refused, and a scan
    /// runs before it is tried again. Every game keeps its own library entry.
    #[test]
    fn a_scan_between_a_busy_undo_and_the_next_changes_nothing() {
        for companion_only in [false, true] {
            for reading in [false, true] {
                let mut set = moved_set();
                if companion_only {
                    companion_tags_only(&mut set);
                }
                let ids: Vec<i64> = set.tx.entries.iter().map(|e| row_at(&set, e)).collect();
                let rows = all_rows(&set);
                let other = set.lib.sql();
                if reading {
                    other
                        .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get::<_, String>(0))
                        .unwrap();
                    other.execute_batch("BEGIN").unwrap();
                    all_rows_with(&other);
                } else {
                    other.execute_batch("BEGIN IMMEDIATE").unwrap();
                }
                let result = undo(&mut set);
                assert!(
                    !matches!(result, Ok(RollbackResult::FullyRolledBack)),
                    "{result:?}"
                );
                all_still_moved(&set);
                other.execute_batch("ROLLBACK").unwrap();
                assert_eq!(all_rows(&set), rows, "the library kept nothing");
                scan(&mut set.lib);
                assert_eq!(all_rows(&set), rows, "a scan finds nothing changed");
                assert_eq!(undo(&mut set).unwrap(), RollbackResult::FullyRolledBack);
                for (entry, id) in set.tx.entries.iter().zip(ids) {
                    assert!(entry.source_path.exists());
                    if id != 0 {
                        assert_eq!(set.lib.id(&entry.source_path), id);
                    }
                }
                scan(&mut set.lib);
                assert_eq!(all_rows(&set).len(), rows.len(), "no second entry");
            }
        }
    }

    /// Undo dies after `after` files went back.
    fn stopped_dead(set: &mut Set, after: usize) {
        crate::dat::rename_apply::rollback::set_after_reversal_hook(Some(Box::new(move |count| {
            assert_ne!(count, after, "stopped dead")
        })));
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| undo(set)));
        crate::dat::rename_apply::rollback::set_after_reversal_hook(None);
        assert!(stopped.is_err());
    }

    /// EmuWiz stops dead part-way: the library has kept nothing of the set,
    /// and the next Undo finishes it from the journal, also when a scan has
    /// meanwhile listed the files where they are. Each game keeps its entry.
    #[test]
    fn a_set_interrupted_part_way_is_finished_by_the_next_undo() {
        for companion_only in [false, true] {
            for after in [1, 2, 3] {
                for scanned in [false, true] {
                    let case = format!("{companion_only} {after} {scanned}");
                    let mut set = moved_set();
                    if companion_only {
                        companion_tags_only(&mut set);
                    }
                    let ids: Vec<i64> = set.tx.entries.iter().map(|e| row_at(&set, e)).collect();
                    let kept = ids.iter().copied().find(|id| *id != 0).unwrap();
                    favourite(&set, kept);
                    let saved = saved_rows(&set).remove("game_collection_items");
                    let rows = all_rows(&set);
                    stopped_dead(&mut set, after);
                    assert_eq!(all_rows(&set), rows, "{case}: the library kept nothing");
                    if scanned {
                        scan(&mut set.lib);
                    }
                    assert_eq!(
                        undo(&mut set).unwrap(),
                        RollbackResult::FullyRolledBack,
                        "{case}"
                    );
                    scan(&mut set.lib);
                    for (entry, id) in set.tx.entries.iter().zip(ids) {
                        assert!(entry.source_path.exists(), "{case}");
                        if id != 0 {
                            assert_eq!(set.lib.id(&entry.source_path), id, "{case}");
                        }
                    }
                    let present = all_rows(&set).iter().filter(|row| !row.2).count();
                    assert_eq!(present, rows.len(), "{case}: no second game is listed");
                    assert_eq!(
                        saved_rows(&set).remove("game_collection_items"),
                        saved,
                        "{case}: the favourite stays with the game"
                    );
                }
            }
        }
    }

    /// A file goes back but its folder cannot be confirmed on disk (once, or
    /// for the rest of the Undo): the set stays whole and the library agrees.
    #[test]
    fn an_unconfirmed_file_never_splits_its_set() {
        use crate::dat::rename_apply::dirsync::{DirSyncEvent, set_test_hook};
        for companion_only in [false, true] {
            for failing in 0..3 {
                for lasting in [false, true] {
                    let case = format!("{companion_only} {failing} {lasting}");
                    let mut set = moved_set();
                    if companion_only {
                        companion_tags_only(&mut set);
                    }
                    let rows = all_rows(&set);
                    let fired = std::rc::Rc::new(std::cell::Cell::new(false));
                    let (fire, old) = (fired.clone(), set.sources[failing].clone());
                    set_test_hook(Some(Box::new(move |event| {
                        let first = !fire.get() && old.exists();
                        fire.set(fire.get() || first);
                        if matches!(event, DirSyncEvent::Before(_))
                            && (first || (lasting && fire.get()))
                        {
                            return Err(std::io::Error::other("injected"));
                        }
                        Ok(())
                    })));
                    let result = undo(&mut set);
                    set_test_hook(None);
                    assert!(fired.get(), "{case}: the failure was injected");
                    assert!(
                        !matches!(result, Ok(RollbackResult::FullyRolledBack)),
                        "{case}: {result:?}"
                    );
                    all_still_moved(&set);
                    assert_eq!(all_rows(&set), rows, "{case}");
                    assert_eq!(
                        undo(&mut set).unwrap(),
                        RollbackResult::FullyRolledBack,
                        "{case}"
                    );
                    assert!(set.sources.iter().all(|path| path.exists()), "{case}");
                }
            }
        }
    }

    /// The unconfirmed file cannot come forward either (its new place is
    /// taken), and EmuWiz stops dead at any journal write: the journal never
    /// calls it settled, so a later Undo finishes with the game's own entry.
    #[test]
    fn an_unconfirmed_file_that_cannot_come_forward_is_never_called_settled() {
        use crate::dat::rename_apply::dirsync::{DirSyncEvent, set_test_hook};
        let mut stopped_at = 0;
        for companion_only in [false, true] {
            for write in 1..=14 {
                let case = format!("{companion_only} {write}");
                let mut set = moved_set();
                if companion_only {
                    companion_tags_only(&mut set);
                }
                let ids: Vec<i64> = set.tx.entries.iter().map(|e| row_at(&set, e)).collect();
                let fired = std::rc::Rc::new(std::cell::Cell::new(false));
                let (fire, old, new) = (fired.clone(), set.old.clone(), set.new.clone());
                set_test_hook(Some(Box::new(move |event| {
                    if matches!(event, DirSyncEvent::Before(_)) && !fire.get() && old.exists() {
                        fire.set(true);
                        std::fs::write(&new, "something else").unwrap();
                        return Err(std::io::Error::other("injected"));
                    }
                    Ok(())
                })));
                crate::dat::rename_apply::seal::stop_dead_at_journal_write(write);
                let stopped =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| undo(&mut set)));
                crate::dat::rename_apply::seal::no_stop_at_journal_write();
                set_test_hook(None);
                stopped_at += usize::from(stopped.is_err() && fired.get());
                if fired.get() {
                    assert_eq!(
                        std::fs::read(&set.new).unwrap(),
                        b"something else",
                        "{case}"
                    );
                    std::fs::remove_file(&set.new).unwrap();
                }
                let finished = (0..3).any(|_| {
                    matches!(undo(&mut set), Ok(RollbackResult::FullyRolledBack))
                        || set.sources.iter().all(|path| path.exists())
                            && set.tx.state == TransactionState::RolledBack
                });
                assert!(finished, "{case}");
                scan(&mut set.lib);
                for (entry, id) in set.tx.entries.iter().zip(ids) {
                    assert!(entry.source_path.exists(), "{case}");
                    if id != 0 {
                        assert_eq!(set.lib.id(&entry.source_path), id, "{case}");
                    }
                }
            }
        }
        assert!(stopped_at > 2, "stopped after the failure: {stopped_at}");
    }

    /// EmuWiz stops dead again, while recovery joins the files a scan listed:
    /// at each of its journal writes, with and without another scan.
    #[test]
    fn a_recovery_interrupted_after_a_scan_is_finished_by_the_next_undo() {
        for write in [1, 2, 3] {
            for scanned_again in [false, true] {
                let case = format!("{write} {scanned_again}");
                let mut set = moved_set();
                let ids: Vec<i64> = set.tx.entries.iter().map(|e| row_at(&set, e)).collect();
                stopped_dead(&mut set, 3);
                scan(&mut set.lib);
                let rows = all_rows(&set);
                crate::dat::rename_apply::seal::stop_dead_at_journal_write(write);
                let stopped =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| undo(&mut set)));
                assert!(stopped.is_err(), "{case}: {stopped:?}");
                let after = all_rows(&set);
                assert_eq!(after == rows, write == 1, "{case}: joined one at a time");
                let missing = |rows: &[Row]| rows.iter().filter(|row| row.2).count();
                assert!(
                    missing(&after) <= missing(&rows),
                    "{case}: none made missing"
                );
                if scanned_again {
                    scan(&mut set.lib);
                }
                assert_eq!(
                    undo(&mut set).unwrap(),
                    RollbackResult::FullyRolledBack,
                    "{case}"
                );
                scan(&mut set.lib);
                for (entry, id) in set.tx.entries.iter().zip(ids) {
                    assert!(entry.source_path.exists(), "{case}");
                    if id != 0 {
                        assert_eq!(set.lib.id(&entry.source_path), id, "{case}");
                    }
                }
            }
        }
    }

    /// The entry that scan made is never joined to the game once something is
    /// saved for it: Undo says so, and changes neither entry.
    #[test]
    fn a_scanned_entry_with_saved_data_is_not_taken_over() {
        let mut set = moved_set();
        let known: Vec<i64> = all_rows(&set).iter().map(|row| row.0).collect();
        stopped_dead(&mut set, 3);
        scan(&mut set.lib);
        for row in all_rows(&set) {
            if !known.contains(&row.0) {
                favourite(&set, row.0);
            }
        }
        let rows = all_rows(&set);
        assert!(rows.len() > known.len(), "the scan made new entries");
        let refused = format!("{:?}", undo(&mut set));
        assert!(refused.contains("cannot be joined"), "{refused}");
        assert_eq!(all_rows(&set), rows);
        assert!(set.sources.iter().all(|path| path.exists()));
    }

    /// 0 for a file the library does not list as a game.
    fn row_at(set: &Set, entry: &crate::dat::rename_apply::model::TransactionEntry) -> i64 {
        use std::os::unix::ffi::OsStrExt;
        set.lib
            .sql()
            .query_row(
                "SELECT id FROM archives WHERE absolute_path_cached=?1",
                [entry.destination_path.as_os_str().as_bytes()],
                |r| r.get(0),
            )
            .unwrap_or(0)
    }

    type Row = (i64, Vec<u8>, bool);

    fn all_rows(set: &Set) -> Vec<Row> {
        all_rows_with(&set.lib.sql())
    }

    fn all_rows_with(sql: &Connection) -> Vec<Row> {
        sql.prepare("SELECT id,absolute_path_cached,last_verified_missing_at IS NOT NULL FROM archives ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The last file cannot go back after others did: they come forward, and
    /// the library, which kept nothing, agrees (also after a scan).
    #[test]
    fn a_set_stopped_part_way_agrees_with_the_library() {
        let mut set = moved_set();
        companion_tags_only(&mut set);
        let rows = all_rows(&set);
        // The playlist goes back last; its old place is taken meanwhile.
        let (last, blocked) = (set.sources[0].clone(), set.sources[0].clone());
        crate::dat::rename_apply::rollback::set_after_reversal_hook(Some(Box::new(move |count| {
            if count == 2 {
                std::fs::write(&blocked, "something else").unwrap();
            }
        })));
        let result = undo(&mut set);
        crate::dat::rename_apply::rollback::set_after_reversal_hook(None);
        assert!(
            !matches!(result, Ok(RollbackResult::FullyRolledBack)),
            "{result:?}"
        );
        std::fs::remove_file(&last).unwrap();
        all_still_moved(&set);
        assert_eq!(all_rows(&set), rows);
        scan(&mut set.lib);
        assert_eq!(all_rows(&set), rows);
        assert_eq!(undo(&mut set).unwrap(), RollbackResult::FullyRolledBack);
        assert!(set.sources.iter().all(|path| path.exists()));
    }

    /// A long read stops the library recording a file that already moved.
    #[test]
    fn a_library_that_cannot_record_the_move_never_leaves_a_set_split() {
        let mut set = moved_set();
        let reader = set.lib.sql();
        let mode: String = reader
            .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "delete");
        reader.execute_batch("BEGIN").unwrap();
        let _: i64 = reader
            .query_row("SELECT COUNT(*) FROM archives", [], |r| r.get(0))
            .unwrap();
        let result = undo(&mut set);
        assert!(
            !matches!(result, Ok(RollbackResult::FullyRolledBack)),
            "{result:?}"
        );
        all_still_moved(&set);
        reader.execute_batch("ROLLBACK").unwrap();
        assert_eq!(undo(&mut set).unwrap(), RollbackResult::FullyRolledBack);
        assert!(set.sources.iter().all(|path| path.exists()));
    }

    /// A disc taken away, replaced, or put back by hand is found before any
    /// file of its set moves.
    #[test]
    fn a_companion_only_set_changed_outside_is_refused_before_anything_moves() {
        for change in ["missing", "replaced", "put back"] {
            let mut set = moved_set();
            companion_tags_only(&mut set);
            let kept = set.lib.temp.path().join("kept");
            match change {
                "missing" => std::fs::rename(&set.new, &kept).unwrap(),
                "replaced" => {
                    std::fs::rename(&set.new, &kept).unwrap();
                    std::fs::write(&set.new, "something else").unwrap();
                }
                _ => std::fs::rename(&set.new, &set.old).unwrap(),
            }
            let refused = undo(&mut set).unwrap_err();
            assert!(refused.contains("Undo cannot start yet"), "{refused}");
            for entry in &set.tx.entries {
                if entry.destination_path != set.new {
                    assert!(entry.destination_path.exists(), "{change}: {entry:?}");
                    assert!(!entry.source_path.exists(), "{change}: {entry:?}");
                }
            }
            match change {
                "missing" => std::fs::rename(&kept, &set.new).unwrap(),
                "replaced" => {
                    std::fs::remove_file(&set.new).unwrap();
                    std::fs::rename(&kept, &set.new).unwrap();
                }
                _ => std::fs::rename(&set.old, &set.new).unwrap(),
            }
            assert_eq!(undo(&mut set).unwrap(), RollbackResult::FullyRolledBack);
            assert!(set.sources.iter().all(|path| path.exists()));
        }
    }

    fn place(set: &Set, id: i64) -> (PathBuf, bool) {
        set.lib
            .sql()
            .query_row(
                "SELECT absolute_path_cached,last_verified_missing_at IS NOT NULL FROM archives WHERE id=?1",
                [id],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get(1)?)),
            )
            .map(|(path, missing)| {
                let path = <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(path);
                (PathBuf::from(path), missing)
            })
            .unwrap()
    }

    fn other_game(set: &mut Set) -> i64 {
        let path = set.lib.game("Elsewhere.chd", "another game", "PSX");
        set.lib.id(&path)
    }

    fn favourite(set: &Set, id: i64) {
        set.lib
            .sql()
            .execute_batch(&format!(
                "INSERT INTO game_collection_items(collection_id,archive_id,archive_created_at,source_folder_id,relative_path,absolute_path,title,added_at)\
                 SELECT (SELECT id FROM game_collections WHERE kind='favourites'),id,created_at,source_folder_id,relative_path,absolute_path_cached,'T','t' FROM archives WHERE id={id}"
            ))
            .unwrap();
    }

    /// Every row of every table but the ones Undo itself moves, and the
    /// counter a trigger raises whenever a library entry changes.
    fn saved_rows(set: &Set) -> std::collections::BTreeMap<String, Vec<String>> {
        let sql = set.lib.sql();
        let tables: Vec<String> = sql
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT IN ('archives','scan_fingerprints','catalogue_health_epoch')")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        tables
            .into_iter()
            .map(|table| {
                let mut stmt = sql.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
                let n = stmt.column_count();
                let mut rows: Vec<String> = stmt
                    .query_map([], |r| {
                        (0..n)
                            .map(|i| r.get_ref(i).map(|v| format!("{v:?}")))
                            .collect::<Result<Vec<_>, _>>()
                            .map(|v| v.join("|"))
                    })
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                rows.sort();
                (table, rows)
            })
            .collect()
    }

    /// The journal's record lets a roll-forward, and recovery after a crash,
    /// put both entries exactly where they belong; without it, neither may.
    #[test]
    fn the_exchange_is_reversible_and_recovery_accepts_only_the_recorded_entry() {
        use crate::database::organisation_paths::{begin, begin_undo, leftover::EXCHANGE_KEY};
        let mut set = moved_set();
        let game = set.lib.id(&set.new);
        out_and_back(&mut set);
        scan(&mut set.lib);
        let left = leftover(&set);
        let path =
            crate::dat::rename_apply::journal_path(&set.lib.journal(), &set.tx.transaction_id)
                .unwrap();
        let tx = crate::dat::rename_apply::read_journal(&path).unwrap();
        let mut entry = tx
            .entries
            .iter()
            .find(|entry| entry.destination_path == set.new)
            .unwrap()
            .clone();
        let before = (place(&set, game), place(&set, left));

        assert!(
            begin(&entry, true, false).is_err(),
            "nothing would journal it"
        );
        let undo = begin_undo(&entry).unwrap().unwrap();
        let record = undo.exchange().unwrap();
        undo.commit().unwrap();
        let exchanged = (place(&set, game), place(&set, left));
        assert_eq!(
            exchanged,
            ((set.old.clone(), false), (set.new.clone(), true))
        );
        // A later move to that place is refused, and says what is there.
        let later = begin(&entry, false, false).err().expect("not recorded");
        for part in [
            format!("missing entry (id {left})"),
            set.new.display().to_string(),
        ] {
            assert!(later.contains(&part), "{part} not in {later}");
        }
        let reason = crate::plain_reason::Reason::read(&later);
        assert!(
            reason
                .actions
                .contains(&crate::plain_reason::ReasonAction::ChooseAnotherName),
            "{reason:?}"
        );
        assert!(begin(&entry, true, true).is_err(), "not recorded");
        entry.unknown.insert(EXCHANGE_KEY.into(), record);
        // What a person saves for that entry meanwhile never blocks recovery.
        favourite(&set, left);
        let recovered = begin(&entry, true, true).unwrap().unwrap();
        assert!(recovered.already());
        recovered.commit().unwrap();
        assert_eq!((place(&set, game), place(&set, left)), exchanged);
        begin(&entry, false, false)
            .unwrap()
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!((place(&set, game), place(&set, left)), before);
        // Recovery may stamp the move later than the entry: still the same one.
        set.lib
            .sql()
            .execute(
                "DELETE FROM game_collection_items WHERE archive_id=?1",
                [left],
            )
            .unwrap();
        entry.applied_at_unix = entry.applied_at_unix.map(|at| at + 1_000_000);
        assert!(begin_undo(&entry).is_ok());
        entry.unknown.remove(EXCHANGE_KEY);
        assert!(begin_undo(&entry).is_err());
    }

    /// A refusal first met between the check and the move keeps the whole set
    /// together, and never stops an unrelated game of the same operation.
    #[test]
    fn a_refused_member_keeps_its_set_whole_and_the_rest_is_undone() {
        let mut lib = Lib::new();
        let m3u = lib.file(
            "Saga.m3u",
            "#EXTM3U\nSaga (Disc 1).chd\nSaga (Disc 2).chd\n",
        );
        let one = lib.game("Saga (Disc 1).chd", "disc one", "PSX");
        let two = lib.game("Saga (Disc 2).chd", "disc two", "PSX");
        let single = lib.game("Single.chd", "single game", "PSX");
        scan(&mut lib);
        let plan = lib.preview(OrganisationMode::MoveRealFile, &[&m3u, &one, &two, &single]);
        let mut tx = lib.apply(&plan, &all_of(&plan)).unwrap();
        let disc = tx
            .entries
            .iter()
            .position(|e| e.source_path == one)
            .unwrap();
        // The library no longer lists disc one where Apply put it.
        lib.sql()
            .execute(
                "UPDATE archives SET last_verified_missing_at='2026-01-01T00:00:00Z' WHERE absolute_path_cached=?1",
                [std::os::unix::ffi::OsStrExt::as_bytes(
                    tx.entries[disc].destination_path.as_os_str(),
                )],
            )
            .unwrap();
        let outcome = rollback_organisation_transaction(
            &mut tx,
            &lib.journal(),
            &AtomicBool::new(false),
            &lib.root,
        )
        .unwrap();
        assert_ne!(outcome.rollback.result, RollbackResult::FullyRolledBack);
        assert!(single.exists(), "the unrelated game went back");
        for old in [&m3u, &one, &two] {
            assert!(!old.exists(), "{old:?} left its set");
        }
    }

    #[test]
    fn a_leftover_entry_that_is_someones_favourite_refuses_undo() {
        let mut set = moved_set();
        out_and_back(&mut set);
        scan(&mut set.lib);
        let id = leftover(&set);
        favourite(&set, id);
        let saved = saved_rows(&set);
        let refused = undo(&mut set).unwrap_err();
        assert!(refused.contains("game_collection_items"), "{refused}");
        assert_eq!(leftover(&set), id);
        assert_eq!(saved_rows(&set), saved);
        assert!(set.new.exists() && !set.old.exists(), "no file moved");
    }

    #[test]
    fn an_entry_older_than_the_move_refuses_undo() {
        let mut set = moved_set();
        out_and_back(&mut set);
        scan(&mut set.lib);
        let id = leftover(&set);
        set.lib
            .sql()
            .execute(
                "UPDATE archives SET created_at='2001-01-01T00:00:00Z' WHERE id=?1",
                [id],
            )
            .unwrap();
        let refused = undo(&mut set).unwrap_err();
        assert!(refused.contains("before this file was moved"), "{refused}");
        assert_eq!(leftover(&set), id);
        assert!(set.new.exists() && !set.old.exists(), "no file moved");
    }

    #[test]
    fn a_leftover_entry_with_the_persons_own_choice_is_never_removed() {
        let mut set = moved_set();
        out_and_back(&mut set);
        scan(&mut set.lib);
        let id = leftover(&set);
        set.lib.db.set_manual_platform(id, "PSX").unwrap();
        let refused = undo(&mut set).unwrap_err();
        assert!(
            refused.contains("information saved for that entry")
                && refused.contains(&format!("(id {id})")),
            "{refused}"
        );
        assert_eq!(leftover(&set), id);
        assert!(set.new.exists() && !set.old.exists(), "no file moved");
    }

    #[test]
    fn a_leftover_entry_for_a_different_file_is_never_removed() {
        let mut set = moved_set();
        out_and_back(&mut set);
        scan(&mut set.lib);
        let id = leftover(&set);
        set.lib
            .sql()
            .execute("UPDATE archives SET size_bytes=999 WHERE id=?1", [id])
            .unwrap();
        let refused = undo(&mut set).unwrap_err();
        assert!(refused.contains("a different file"), "{refused}");
        assert_eq!(leftover(&set), id);
        assert!(set.new.exists() && !set.old.exists(), "no file moved");
    }
}

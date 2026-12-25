//! Bulk rename guard: synthetic library folders and a disposable database.
use super::game_rename::RetroArchSaveLocations;
use super::model::{OrganisationMode, OrganisationPlan, OrganisationStatus};
use super::plan::{OrganisationCandidate, OrganisationPlanRequest, build_organisation_plan};
use super::rename_guard::{bulk_save_entries, guard_bulk_rename_plan, refuse_if_newly_blocked};
use super::transaction::{
    apply_organisation_transaction, build_organisation_transaction, live_resolution_for,
    prepare_organisation_catalogue, revalidate_organisation_plan,
    rollback_organisation_transaction,
};
use crate::dat::classification::ContentSelectionPolicy;
use crate::dat::rename_apply::{RollbackResult, TransactionState};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// A library folder with several games in `games/<system>/`.
struct Lib {
    temp: tempfile::TempDir,
    db: crate::Database,
    root: PathBuf,
}

impl Lib {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        std::fs::create_dir_all(&root).unwrap();
        let mut db = crate::Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        Self { temp, db, root }
    }

    /// Adds a game file to the library with a manual platform.
    fn game(&mut self, folder: &str, file: &str, platform: &str) -> PathBuf {
        let dir = self.root.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(file);
        std::fs::write(&path, format!("synthetic rom {file}")).unwrap();
        let source = self.db.list_source_folders().unwrap()[0].id;
        let archive = crate::Archive::from_path_in_root(&path, &self.root).unwrap();
        let id = self
            .db
            .upsert_archive(source, &self.root, &archive)
            .unwrap()
            .archive_id;
        self.db.set_manual_platform(id, platform).unwrap();
        path
    }

    fn journal(&self) -> PathBuf {
        self.temp.path().join("journal")
    }

    /// A bulk rename-in-place plan: each source gets the proposed name.
    fn plan(&self, mode: OrganisationMode, names: &[(&Path, &str)]) -> OrganisationPlan {
        let candidates: Vec<OrganisationCandidate> = names
            .iter()
            .map(|(source, name)| OrganisationCandidate {
                source_path: source.to_path_buf(),
                resolution: live_resolution_for(&self.db, source, 1),
                canonical_name: Some((*name).to_string()),
                content_classification: None,
                original_metadata: Default::default(),
            })
            .collect();
        build_organisation_plan(&OrganisationPlanRequest {
            master_root: &self.root,
            mode,
            content_policy: ContentSelectionPolicy::AllEntries,
            candidates: &candidates,
            generation: 1,
            unknown_folder: None,
            preferred_folders: None,
            link_target_roots: None,
        })
    }
}

fn no_saves() -> RetroArchSaveLocations {
    RetroArchSaveLocations::default()
}

fn statuses(plan: &OrganisationPlan) -> BTreeMap<String, (OrganisationStatus, String)> {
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

fn approved_suggested(plan: &OrganisationPlan) -> BTreeSet<String> {
    plan.suggested()
        .map(|entry| entry.source_path.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn the_bulk_plan_blocks_what_the_one_game_rename_refuses() {
    let mut lib = Lib::new();
    let safe = lib.game("nes", "safe game.nes", "nes");
    let disc = lib.game("psx", "Quest (Disc 1).iso", "psx");
    std::fs::write(
        lib.root.join("psx").join("Quest.cue"),
        "FILE \"Quest (Disc 1).iso\" BINARY\n",
    )
    .unwrap();
    let in_m3u = lib.game("psx/multi", "Saga (Disc 2).chd", "psx");
    std::fs::write(
        lib.root.join("psx").join("Saga.m3u"),
        "multi/Saga (Disc 2).chd\n",
    )
    .unwrap();
    let arcade = lib.game("arcade", "pacman.zip", "Arcade");
    let saved = lib.game("snes", "Hero.sfc", "snes");
    let saves = lib.temp.path().join("saves");
    std::fs::create_dir_all(saves.join("Snes9x")).unwrap();
    std::fs::write(saves.join("Snes9x").join("Hero.srm"), b"save").unwrap();
    let locations = RetroArchSaveLocations {
        directories: vec![saves.clone()],
        ..Default::default()
    };

    let mut plan = lib.plan(
        OrganisationMode::RenameInPlace,
        &[
            (&safe, "Safe Game (USA).nes"),
            (&disc, "Quest (USA) (Disc 1).iso"),
            (&in_m3u, "Saga (USA) (Disc 2).chd"),
            (&arcade, "Pac-Man (Namco).zip"),
            (&saved, "Hero (USA).sfc"),
        ],
    );
    assert_eq!(
        plan.suggested().count(),
        5,
        "the plan alone sees no problem"
    );
    // A game with a plain save is not blocked: its save goes with it.
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &locations), 3);

    let rows = statuses(&plan);
    assert_eq!(rows["safe game.nes"].0, OrganisationStatus::Suggested);
    let (status, reason) = &rows["Quest (Disc 1).iso"];
    assert_eq!(*status, OrganisationStatus::Blocked);
    assert!(
        reason.contains("Quest.cue") && reason.contains("stop the game launching"),
        "{reason}"
    );
    let (status, reason) = &rows["Saga (Disc 2).chd"];
    assert_eq!(
        *status,
        OrganisationStatus::Blocked,
        "an m3u in a parent folder counts"
    );
    assert!(reason.contains("Saga.m3u"), "{reason}");
    let (status, reason) = &rows["pacman.zip"];
    assert_eq!(*status, OrganisationStatus::Blocked);
    assert!(reason.contains("set name"), "{reason}");
    assert_eq!(rows["Hero.sfc"].0, OrganisationStatus::Suggested);
    for path in [&safe, &disc, &in_m3u, &arcade, &saved] {
        assert!(path.exists(), "the guard never changes a file");
    }
}

#[test]
fn an_arcade_romset_folder_blocks_even_without_the_arcade_platform() {
    let mut lib = Lib::new();
    let set = lib.game("mame", "galaga.zip", "nes");
    lib.db
        .set_source_role(&lib.root, crate::SourceRole::ArcadeRomset)
        .unwrap();
    let mut plan = lib.plan(
        OrganisationMode::RenameInPlace,
        &[(&set, "Galaga (Namco).zip")],
    );
    assert_eq!(plan.suggested().count(), 1, "{:?}", plan.entries[0].reason);
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &no_saves()), 1);
    assert_eq!(plan.entries[0].status, OrganisationStatus::Blocked);
}

#[test]
fn moving_real_files_is_guarded_and_link_modes_refuse_a_disc_without_its_sheet() {
    let mut lib = Lib::new();
    let disc = lib.game("psx", "Quest.iso", "psx");
    let solo = lib.game("psx", "Solo.iso", "psx");
    std::fs::write(
        lib.root.join("psx").join("Quest.cue"),
        "FILE \"Quest.iso\" BINARY\n",
    )
    .unwrap();
    let mut moved = lib.plan(
        OrganisationMode::MoveRealFile,
        &[(&disc, "Quest (USA).iso")],
    );
    let suggested_before = moved.suggested().count();
    let blocked = guard_bulk_rename_plan(&lib.db, &mut moved, &no_saves());
    assert_eq!(
        blocked, suggested_before,
        "every movable row with a cue is blocked"
    );
    // Owner 2026-11-23: a linked library never gets a disc without its
    // sheet. The disc a sheet names is refused with the reason; a game
    // without a sheet is linked as before.
    for mode in [
        OrganisationMode::BuildLinkedLibrary,
        OrganisationMode::OrganiseSymlinkOnly,
    ] {
        let mut linked = lib.plan(
            mode,
            &[(&disc, "Quest (USA).iso"), (&solo, "Solo (USA).iso")],
        );
        let before = statuses(&linked);
        guard_bulk_rename_plan(&lib.db, &mut linked, &no_saves());
        let after = statuses(&linked);
        if before["Quest.iso"].0 == OrganisationStatus::Suggested {
            assert_eq!(
                after["Quest.iso"].0,
                OrganisationStatus::Blocked,
                "{mode:?}"
            );
            assert!(
                after["Quest.iso"].1.contains("Quest.cue names this file"),
                "{mode:?}: {}",
                after["Quest.iso"].1
            );
            assert!(
                after["Quest.iso"].1.contains("is not linked with it"),
                "{mode:?}"
            );
            assert!(
                after["Quest.iso"].1.contains("nothing will be linked"),
                "{mode:?}"
            );
        }
        assert_eq!(
            after["Solo.iso"], before["Solo.iso"],
            "{mode:?}: a game without a sheet is unchanged"
        );
    }
    // A linked plan must actually exercise the refusal (not only skip it).
    let mut linked = lib.plan(
        OrganisationMode::BuildLinkedLibrary,
        &[(&disc, "Quest (USA).iso")],
    );
    assert_eq!(
        linked.entries[0].status,
        OrganisationStatus::Suggested,
        "{:?}",
        linked.entries[0].reason
    );
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut linked, &no_saves()), 1);
    // A sheet that appears after a linked preview refuses that Apply.
    let late = lib.game("psx", "Late.iso", "psx");
    let linked = lib.plan(
        OrganisationMode::BuildLinkedLibrary,
        &[(&late, "Late (USA).iso")],
    );
    let approved = approved_suggested(&linked);
    assert_eq!(approved.len(), 1);
    std::fs::write(lib.root.join("psx").join("Late.m3u"), "Late.iso\n").unwrap();
    let refused = refuse_if_newly_blocked(&lib.db, &linked, &approved, &no_saves()).unwrap_err();
    assert!(refused.contains("Nothing was changed"), "{refused}");
}

#[test]
fn filename_collisions_stay_conflicts_and_the_guard_keeps_them() {
    let mut lib = Lib::new();
    let first = lib.game("nes", "a.nes", "nes");
    let second = lib.game("nes", "b.nes", "nes");
    let taken = lib.game("nes", "Taken.nes", "nes");
    let mut plan = lib.plan(
        OrganisationMode::RenameInPlace,
        &[
            (&first, "Same.nes"),
            (&second, "same.NES"),
            (&taken, "Taken.nes"),
        ],
    );
    let other = lib.game("nes", "c.nes", "nes");
    let mut with_existing = lib.plan(OrganisationMode::RenameInPlace, &[(&other, "Taken.nes")]);
    guard_bulk_rename_plan(&lib.db, &mut plan, &no_saves());
    guard_bulk_rename_plan(&lib.db, &mut with_existing, &no_saves());
    let rows = statuses(&plan);
    assert_eq!(
        rows["a.nes"].0,
        OrganisationStatus::Conflict,
        "case-only clash"
    );
    assert_eq!(rows["b.nes"].0, OrganisationStatus::Conflict);
    assert_eq!(rows["Taken.nes"].0, OrganisationStatus::AlreadyOrganised);
    assert_eq!(
        with_existing.entries[0].status,
        OrganisationStatus::Conflict
    );
}

#[test]
fn unreadable_save_settings_block_instead_of_guessing() {
    let mut lib = Lib::new();
    let game = lib.game("nes", "Old.nes", "nes");
    let mut plan = lib.plan(OrganisationMode::RenameInPlace, &[(&game, "New.nes")]);
    let locations = RetroArchSaveLocations {
        uncheckable: vec![
            "/somewhere/retroarch.cfg (RetroArch settings not fully readable)".into(),
        ],
        ..Default::default()
    };
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &locations), 1);
    assert!(
        plan.entries[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("could not be checked")
    );
}

#[test]
fn a_cue_or_save_that_appears_after_the_preview_refuses_the_apply() {
    let mut lib = Lib::new();
    let disc = lib.game("psx", "Late.iso", "psx");
    let other = lib.game("nes", "Other.nes", "nes");
    let mut plan = lib.plan(
        OrganisationMode::RenameInPlace,
        &[(&disc, "Late (USA).iso"), (&other, "Other (USA).nes")],
    );
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &no_saves()), 0);
    let approved = approved_suggested(&plan);
    assert!(refuse_if_newly_blocked(&lib.db, &plan, &approved, &no_saves()).is_ok());

    std::fs::write(
        lib.root.join("psx").join("Late.cue"),
        "FILE \"Late.iso\" BINARY\n",
    )
    .unwrap();
    let refused = refuse_if_newly_blocked(&lib.db, &plan, &approved, &no_saves()).unwrap_err();
    assert!(
        refused.contains("Late.cue") && refused.contains("Nothing was changed"),
        "{refused}"
    );
    // Not approved: it is not part of this Apply, so it does not refuse it.
    let only_other: BTreeSet<String> = [other.to_string_lossy().into_owned()].into();
    assert!(refuse_if_newly_blocked(&lib.db, &plan, &only_other, &no_saves()).is_ok());

    let saves = lib.temp.path().join("saves");
    std::fs::create_dir_all(&saves).unwrap();
    std::fs::write(saves.join("Other.srm"), b"new save").unwrap();
    let locations = RetroArchSaveLocations {
        directories: vec![saves],
        ..Default::default()
    };
    // A save made since the preview goes with the game ...
    assert!(refuse_if_newly_blocked(&lib.db, &plan, &only_other, &locations).is_ok());
    // ... unless RetroArch is open, which refuses the Apply as the one-game
    // Rename does.
    let open = RetroArchSaveLocations {
        retroarch_running: true,
        ..locations
    };
    let refused = refuse_if_newly_blocked(&lib.db, &plan, &only_other, &open).unwrap_err();
    assert!(refused.contains("RetroArch is running"), "{refused}");
    assert!(disc.exists() && other.exists());
}

#[test]
fn one_cue_sheet_blocks_every_disc_it_names_in_a_large_folder() {
    let mut lib = Lib::new();
    let mut names = Vec::new();
    for index in 0..40 {
        let bin = lib.game("psx", &format!("Game {index} (Track 1).iso"), "psx");
        std::fs::write(
            lib.root.join("psx").join(format!("Game {index}.cue")),
            format!("FILE \"Game {index} (Track 1).iso\" BINARY\n"),
        )
        .unwrap();
        names.push((bin, format!("Game {index} (USA) (Track 1).iso")));
    }
    let free = lib.game("psx", "Loose.iso", "psx");
    names.push((free, "Loose (USA).iso".into()));
    let pairs: Vec<(&Path, &str)> = names
        .iter()
        .map(|(p, n)| (p.as_path(), n.as_str()))
        .collect();
    let mut plan = lib.plan(OrganisationMode::RenameInPlace, &pairs);
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &no_saves()), 40);
    let rows = statuses(&plan);
    assert_eq!(rows["Loose.iso"].0, OrganisationStatus::Suggested);
    assert!(rows["Game 7 (Track 1).iso"].1.contains("Game 7.cue"));
}

#[test]
fn a_guarded_bulk_rename_applies_only_safe_rows_and_undo_restores_them() {
    let mut lib = Lib::new();
    let safe = lib.game("nes", "safe.nes", "nes");
    let disc = lib.game("psx", "Disc.iso", "psx");
    std::fs::write(
        lib.root.join("psx").join("Disc.cue"),
        "FILE \"Disc.iso\" BINARY\n",
    )
    .unwrap();
    let mut plan = lib.plan(
        OrganisationMode::RenameInPlace,
        &[(&safe, "Safe (USA).nes"), (&disc, "Disc (USA).iso")],
    );
    guard_bulk_rename_plan(&lib.db, &mut plan, &no_saves());
    prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
    let approved = approved_suggested(&plan);
    assert_eq!(
        approved.len(),
        1,
        "only the safe row is approved by default"
    );
    refuse_if_newly_blocked(&lib.db, &plan, &approved, &no_saves()).unwrap();

    let wanted: BTreeMap<PathBuf, String> = [(safe.clone(), "Safe (USA).nes".to_string())].into();
    let name_for = |path: &Path| wanted.get(path).cloned();
    revalidate_organisation_plan(&plan, lib.db.path(), &name_for).unwrap();
    let mut transaction =
        build_organisation_transaction(&plan, &approved, plan.generation).unwrap();
    assert_eq!(transaction.entries.len(), 1);
    std::fs::create_dir_all(lib.journal()).unwrap();
    let cancel = AtomicBool::new(false);
    let outcome = apply_organisation_transaction(
        &mut transaction,
        &approved,
        plan.generation,
        crate::safe_read::TrustedRoots::from_paths(vec![lib.root.clone()]),
        &lib.journal(),
        &cancel,
        OrganisationMode::RenameInPlace,
        &lib.root,
        &lib.db,
    )
    .unwrap();
    assert_eq!(outcome.transaction.state, TransactionState::Applied);
    let renamed = lib.root.join("nes").join("Safe (USA).nes");
    assert!(renamed.exists() && !safe.exists());
    assert!(disc.exists(), "the blocked disc is untouched");

    let mut transaction = outcome.transaction;
    let undo =
        rollback_organisation_transaction(&mut transaction, &lib.journal(), &cancel, &lib.root)
            .unwrap();
    assert_eq!(undo.rollback.result, RollbackResult::FullyRolledBack);
    assert!(safe.exists() && !renamed.exists() && disc.exists());
}

// ---- shared save index: each folder read once per preview ----

use super::game_rename::{SaveSearchIndex, find_retroarch_saves, find_retroarch_saves_with};
use super::rename_guard::guard_bulk_rename_plan_with_stats;

/// `count` games in one `nes` folder, a RetroArch save folder with two core
/// folders (one with a nested folder), and a save for every 100th game.
fn crowded_library(count: usize) -> (Lib, Vec<PathBuf>, RetroArchSaveLocations) {
    let mut lib = Lib::new();
    let saves = lib.temp.path().join("saves");
    for core in ["Mesen", "FCEUmm/nested"] {
        std::fs::create_dir_all(saves.join(core)).unwrap();
    }
    std::fs::create_dir_all(lib.root.join("nes").join("states")).unwrap();
    let mut games = Vec::with_capacity(count);
    for index in 0..count {
        let game = lib.game("nes", &format!("Game {index:05}.nes"), "nes");
        if index % 100 == 0 {
            std::fs::write(
                saves.join("Mesen").join(format!("Game {index:05}.srm")),
                b"s",
            )
            .unwrap();
        }
        games.push(game);
    }
    let locations = RetroArchSaveLocations {
        directories: vec![saves],
        ..Default::default()
    };
    (lib, games, locations)
}

fn rename_plan(lib: &Lib, games: &[PathBuf]) -> OrganisationPlan {
    let names: Vec<String> = games
        .iter()
        .map(|game| {
            let stem = game.file_stem().unwrap().to_string_lossy().into_owned();
            format!("{stem} (USA).nes")
        })
        .collect();
    let pairs: Vec<(&Path, &str)> = games
        .iter()
        .zip(&names)
        .map(|(game, name)| (game.as_path(), name.as_str()))
        .collect();
    // Move mode keeps a game with saves for the one-game Rename, which is
    // what these save-search tests probe; rename in place carries saves.
    lib.plan(OrganisationMode::MoveRealFile, &pairs)
}

#[test]
fn thousands_of_games_in_one_folder_read_each_folder_once() {
    let (lib, games, locations) = crowded_library(3000);
    let mut plan = rename_plan(&lib, &games);
    assert_eq!(plan.suggested().count(), 3000);
    let stats = guard_bulk_rename_plan_with_stats(&lib.db, &mut plan, &locations);
    assert_eq!(stats.checked, 3000);
    assert_eq!(stats.blocked, 30, "every 100th game has a save");
    // Game folder + its `states` sub-folder + save root + Mesen + FCEUmm + nested:
    // six folders, read once each, for 3000 games.
    assert_eq!(stats.saves.folder_reads, 6, "{stats:?}");
    assert!(stats.saves.entries_read < 3000 + 50, "{stats:?}");
    // Binary search: a game compares only the names starting with its stem
    // (plus one), not the 3000-entry folder.
    assert!(stats.saves.entries_compared < 3000 * 6 * 3, "{stats:?}");
    assert_eq!(
        stats.sidecar_folder_reads, 2,
        "nes folder and the library root: {stats:?}"
    );
    let rows = statuses(&plan);
    assert_eq!(rows["Game 00100.nes"].0, OrganisationStatus::Blocked);
    assert_eq!(rows["Game 00101.nes"].0, OrganisationStatus::Suggested);
}

#[test]
fn the_shared_index_finds_exactly_what_a_fresh_search_finds() {
    let mut lib = Lib::new();
    let names = [
        "Super Mario Bros.nes",
        "Super Mario Bros. 3.nes",
        "Gradius Vol.nes",
        "Card.nes",
        "Plain.nes",
    ];
    let games: Vec<PathBuf> = names.iter().map(|n| lib.game("mix", n, "nes")).collect();
    let folder = lib.root.join("mix");
    std::fs::create_dir_all(folder.join("core")).unwrap();
    for save in [
        "Super Mario Bros.srm",
        "Super Mario Bros.state1.png",
        "Super Mario Bros. 3.srm",
        "Gradius Vol.2.mcr",
        "Card.1.mcr",
        "Card.notes.txt",
    ] {
        std::fs::write(folder.join(save), b"s").unwrap();
    }
    std::fs::write(folder.join("core").join("Plain.state"), b"s").unwrap();
    let saves = lib.temp.path().join("ra");
    std::fs::create_dir_all(saves.join("core/deep")).unwrap();
    std::fs::write(saves.join("core/deep/Plain.anything.here"), b"s").unwrap();
    let locations = RetroArchSaveLocations {
        directories: vec![saves],
        ..Default::default()
    };
    let mut shared = SaveSearchIndex::default();
    for game in &games {
        let fresh = find_retroarch_saves(game, &locations).unwrap();
        let indexed = find_retroarch_saves_with(game, &locations, &mut shared).unwrap();
        assert_eq!(indexed, fresh, "{}", game.display());
    }
    let mario = find_retroarch_saves(&games[0], &locations).unwrap();
    assert_eq!(
        mario.len(),
        2,
        "{mario:?}: the `. 3` save belongs to the other game"
    );
    assert!(find_retroarch_saves(&games[4], &locations).unwrap().len() == 2);
}

#[test]
fn a_linked_or_unreadable_folder_still_refuses_every_game_that_needs_it() {
    let (lib, games, locations) = crowded_library(50);
    let outside = lib.temp.path().join("elsewhere");
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, lib.root.join("nes").join("linked")).unwrap();
    let mut plan = rename_plan(&lib, &games);
    let stats = guard_bulk_rename_plan_with_stats(&lib.db, &mut plan, &locations);
    assert_eq!(stats.blocked, 50, "the cached refusal reaches every game");
    assert!(
        plan.entries
            .iter()
            .all(|e| e.reason.as_deref().unwrap().contains("linked folder"))
    );
    assert_eq!(stats.saves.folder_reads, 1, "{stats:?}");

    if nix_is_root() {
        return; // root reads anything; the permission case cannot be shown
    }
    let (lib, games, locations) = crowded_library(20);
    let locked = lib.root.join("nes").join("states");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let mut plan = rename_plan(&lib, &games);
    let stats = guard_bulk_rename_plan_with_stats(&lib.db, &mut plan, &locations);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(stats.blocked, 20, "{stats:?}");
    assert!(
        plan.entries
            .iter()
            .all(|e| e.reason.as_deref().unwrap().contains("could not be read"))
    );
}

fn nix_is_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("Uid:")).map(str::to_owned))
        .is_some_and(|line| line.split_whitespace().nth(1) == Some("0"))
}

fn rss_kib(field: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find(|line| line.starts_with(field))
        .and_then(|line| line.split_whitespace().nth(1)?.parse().ok())
        .unwrap_or(0)
}

/// Benchmark (ignored by default): 4000 games in one folder.
/// `cargo-iso test -p archivefs-core --lib -- --ignored --nocapture bulk_guard_benchmark`
#[test]
#[ignore]
fn bulk_guard_benchmark_4000_games_in_one_folder() {
    let started = std::time::Instant::now();
    let (lib, games, locations) = crowded_library(4000);
    let setup = started.elapsed();
    let started = std::time::Instant::now();
    let mut plan = rename_plan(&lib, &games);
    let planning = started.elapsed();
    let rss_before = rss_kib("VmRSS:");
    let started = std::time::Instant::now();
    let stats = guard_bulk_rename_plan_with_stats(&lib.db, &mut plan, &locations);
    let guard = started.elapsed();
    let rss_after = rss_kib("VmRSS:");
    // The old behaviour, for comparison: every game searched with a fresh index.
    let started = std::time::Instant::now();
    let mut per_game = super::game_rename::SaveSearchStats::default();
    for game in &games {
        let mut fresh = SaveSearchIndex::default();
        let _ = find_retroarch_saves_with(game, &locations, &mut fresh);
        per_game.folder_reads += fresh.stats.folder_reads;
        per_game.entries_read += fresh.stats.entries_read;
    }
    let old_saves_only = started.elapsed();
    println!(
        "BENCH games=4000 setup={setup:?} plan={planning:?} guard={guard:?} \
         checked={} blocked={} save_folder_reads={} save_entries_read={} \
         save_entries_compared={} sidecar_folder_reads={} rss_before_kib={rss_before} \
         rss_after_kib={rss_after} peak_kib={} | OLD per-game save search only: \
         time={old_saves_only:?} folder_reads={} entries_read={}",
        stats.checked,
        stats.blocked,
        stats.saves.folder_reads,
        stats.saves.entries_read,
        stats.saves.entries_compared,
        stats.sidecar_folder_reads,
        rss_kib("VmHWM:"),
        per_game.folder_reads,
        per_game.entries_read,
    );
    assert_eq!(stats.blocked, 40);
}

// ---- mount boundaries (pretend mount points: tests cannot mount without root) ----

use super::rename_guard::guard_with_index;

fn mounted(paths: &[&Path]) -> SaveSearchIndex {
    SaveSearchIndex::with_mount_points(paths.iter().map(|p| std::fs::canonicalize(p).unwrap()))
}

fn reasons(plan: &OrganisationPlan) -> Vec<(String, String)> {
    plan.entries
        .iter()
        .filter(|e| e.status == OrganisationStatus::Blocked)
        .map(|e| {
            let name = e
                .source_path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            (name, e.reason.clone().unwrap_or_default())
        })
        .collect()
}

/// A folder standing in for a mounted archive: top-level files plus a
/// sub-folder whose contents must never be read.
fn archive_mount(at: &Path, top: &[&str], inner: &[&str]) {
    std::fs::create_dir_all(at.join("inner")).unwrap();
    for name in top {
        std::fs::write(at.join(name), b"x").unwrap();
    }
    for name in inner {
        std::fs::write(at.join("inner").join(name), b"x").unwrap();
    }
}

#[test]
fn an_unrelated_sibling_mount_is_skipped_and_never_entered() {
    let (lib, games, locations) = crowded_library(50);
    let mount = lib.root.join("nes").join("Archive Pack");
    // `inner/Game 00003.srm` is below the mount's top level: never read.
    archive_mount(
        &mount,
        &["Other Game.nes", "readme.txt"],
        &["Game 00003.srm"],
    );
    let mut plan = rename_plan(&lib, &games);
    let stats = guard_with_index(&lib.db, &mut plan, &locations, mounted(&[&mount]));
    assert_eq!(reasons(&plan).len(), 1, "{:?}", reasons(&plan));
    assert_eq!(reasons(&plan)[0].0, "Game 00000.nes", "the one real save");
    assert_eq!(stats.saves.mounts_seen, 1, "{stats:?}");
    // nes, states, mount top level, save root, Mesen, FCEUmm, nested: 7.
    assert_eq!(
        stats.saves.folder_reads, 7,
        "the mount's inner folder is not read: {stats:?}"
    );
}

#[test]
fn a_mount_holding_this_games_save_refuses_only_that_game() {
    let (lib, games, locations) = crowded_library(50);
    let mount = lib.root.join("nes").join("Archive Pack");
    archive_mount(&mount, &["Game 00007.srm", "Game 00007 (Beta).srm"], &[]);
    let mut plan = rename_plan(&lib, &games);
    guard_with_index(&lib.db, &mut plan, &locations, mounted(&[&mount]));
    let blocked = reasons(&plan);
    assert_eq!(blocked.len(), 2, "{blocked:?}");
    let seven = blocked
        .iter()
        .find(|(name, _)| name == "Game 00007.nes")
        .unwrap();
    assert!(
        seven.1.contains("separate mounted filesystem"),
        "{}",
        seven.1
    );
    assert!(
        seven.1.contains("a save named after this game"),
        "{}",
        seven.1
    );
}

#[test]
fn nested_mounts_are_never_entered_and_deep_save_mounts_refuse() {
    // A mount inside a mount next to the games: neither inner level is read.
    let (lib, games, locations) = crowded_library(30);
    let outer = lib.root.join("nes").join("Pack");
    archive_mount(&outer, &["unrelated.nes"], &["Game 00001.srm"]);
    let inner = outer.join("inner");
    let mut plan = rename_plan(&lib, &games);
    let stats = guard_with_index(&lib.db, &mut plan, &locations, mounted(&[&outer, &inner]));
    assert_eq!(reasons(&plan).len(), 1, "{:?}", reasons(&plan));
    assert_eq!(stats.saves.folder_reads, 7, "{stats:?}");

    // A mount as a grandchild of the save folder: its top level is checked,
    // as any grandchild is, and an unrelated one is skipped.
    let (lib, games, locations) = crowded_library(30);
    let nested = locations.directories[0].join("FCEUmm").join("nested");
    archive_mount(&nested, &["Someone Else.srm"], &["Game 00002.srm"]);
    let mut plan = rename_plan(&lib, &games);
    guard_with_index(&lib.db, &mut plan, &locations, mounted(&[&nested]));
    assert_eq!(reasons(&plan).len(), 1, "{:?}", reasons(&plan));

    // A mount directly in the save folder holding folders of its own: the
    // search would look inside those, which means entering the mount, so its
    // relevance cannot be shown and every game refuses with that reason.
    let (lib, games, locations) = crowded_library(30);
    let core = locations.directories[0].join("Mounted Core");
    archive_mount(&core, &["Someone Else.srm"], &[]);
    let mut plan = rename_plan(&lib, &games);
    guard_with_index(&lib.db, &mut plan, &locations, mounted(&[&core]));
    let blocked = reasons(&plan);
    assert_eq!(blocked.len(), 30, "{blocked:?}");
    assert!(
        blocked
            .iter()
            .all(|(_, r)| r.contains("cannot be ruled out without searching the mount"))
    );

    // The same mount with no folders of its own: top level checked, skipped.
    std::fs::remove_dir(core.join("inner")).unwrap();
    let mut plan = rename_plan(&lib, &games);
    guard_with_index(&lib.db, &mut plan, &locations, mounted(&[&core]));
    assert_eq!(reasons(&plan).len(), 1, "{:?}", reasons(&plan));
}

#[test]
fn an_unreadable_mount_refuses_every_game_that_would_check_it() {
    if nix_is_root() {
        return; // root reads anything; the permission case cannot be shown
    }
    let (lib, games, locations) = crowded_library(20);
    let mount = lib.root.join("nes").join("Locked Pack");
    archive_mount(&mount, &["x.nes"], &[]);
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&mount, std::fs::Permissions::from_mode(0o000)).unwrap();
    let mut plan = rename_plan(&lib, &games);
    let index = mounted(&[&mount]);
    let stats = guard_with_index(&lib.db, &mut plan, &locations, index);
    std::fs::set_permissions(&mount, std::fs::Permissions::from_mode(0o755)).unwrap();
    let blocked = reasons(&plan);
    assert_eq!(blocked.len(), 20, "{blocked:?} {stats:?}");
    assert!(
        blocked.iter().all(|(_, r)| r.contains("could not be read")),
        "{blocked:?}"
    );
}

#[test]
fn games_inside_a_mounted_archive_are_searched_normally() {
    let (lib, games, locations) = crowded_library(20);
    let folder = lib.root.join("nes");
    std::fs::write(folder.join("states").join("Game 00005.state"), b"s").unwrap();
    let mut plan = rename_plan(&lib, &games);
    let stats = guard_with_index(&lib.db, &mut plan, &locations, mounted(&[&folder]));
    let blocked: Vec<String> = reasons(&plan).into_iter().map(|(n, _)| n).collect();
    assert_eq!(blocked, ["Game 00000.nes", "Game 00005.nes"]);
    assert_eq!(
        stats.saves.mounts_seen, 0,
        "its own sub-folders share its filesystem"
    );
}

#[test]
fn one_game_and_bulk_checks_agree_with_mounts_present() {
    let (lib, games, locations) = crowded_library(40);
    let mount = lib.root.join("nes").join("Archive Pack");
    archive_mount(&mount, &["Game 00011.srm"], &["Game 00012.srm"]);
    let mut shared = mounted(&[&mount]);
    for game in &games {
        let alone = find_retroarch_saves_with(game, &locations, &mut mounted(&[&mount]));
        let bulk = find_retroarch_saves_with(game, &locations, &mut shared);
        assert_eq!(alone, bulk, "{}", game.display());
    }
    assert!(find_retroarch_saves_with(&games[11], &locations, &mut mounted(&[&mount])).is_err());
    assert!(
        find_retroarch_saves_with(&games[12], &locations, &mut mounted(&[&mount]))
            .unwrap()
            .is_empty()
    );
}

/// Benchmark (ignored by default): 4000 games in one folder beside five
/// mounted-archive stand-ins of 200 entries each, plus a nested mount.
#[test]
#[ignore]
fn bulk_guard_benchmark_4000_games_with_mounts() {
    let started = std::time::Instant::now();
    let (lib, games, locations) = crowded_library(4000);
    let mut mounts = Vec::new();
    for pack in 0..5 {
        let at = lib.root.join("nes").join(format!("Pack {pack}"));
        let names: Vec<String> = (0..200)
            .map(|i| format!("Other {pack} {i:03}.nes"))
            .collect();
        let top: Vec<&str> = names.iter().map(String::as_str).collect();
        archive_mount(&at, &top, &["Game 00001.srm"]);
        mounts.push(at.join("inner"));
        mounts.push(at);
    }
    let setup = started.elapsed();
    let mut plan = rename_plan(&lib, &games);
    let refs: Vec<&Path> = mounts.iter().map(PathBuf::as_path).collect();
    let index = mounted(&refs);
    let rss_before = rss_kib("VmRSS:");
    let started = std::time::Instant::now();
    let stats = guard_with_index(&lib.db, &mut plan, &locations, index);
    let guard = started.elapsed();
    println!(
        "BENCH-MOUNTS games=4000 mounts=5(+5 nested) setup={setup:?} guard={guard:?} checked={} \
         blocked={} save_folder_reads={} save_entries_read={} save_entries_compared={} \
         mounts_seen={} sidecar_folder_reads={} rss_before_kib={rss_before} rss_after_kib={} peak_kib={}",
        stats.checked,
        stats.blocked,
        stats.saves.folder_reads,
        stats.saves.entries_read,
        stats.saves.entries_compared,
        stats.saves.mounts_seen,
        stats.sidecar_folder_reads,
        rss_kib("VmRSS:"),
        rss_kib("VmHWM:"),
    );
    assert_eq!(stats.blocked, 40);
    assert_eq!(stats.saves.folder_reads, 6 + 5, "{stats:?}");
}

/// Profile (ignored by default): where the guard's time goes, at two sizes.
#[test]
#[ignore]
fn bulk_guard_phase_profile() {
    use super::game_rename::{owning_source_root, refuse_arcade_set};
    use std::time::Instant;
    for count in [1000usize, 2000] {
        let (lib, games, locations) = crowded_library(count);
        let t = Instant::now();
        for _ in &games {
            lib.db.list_source_folders().unwrap();
        }
        let folders = t.elapsed();
        let t = Instant::now();
        for game in &games {
            lib.db.find_archive_id_by_absolute_path(game).unwrap();
        }
        let find_id = t.elapsed();
        let t = Instant::now();
        for game in &games {
            let _ = live_resolution_for(&lib.db, game, 1);
        }
        let resolution = t.elapsed();
        let t = Instant::now();
        for game in &games {
            let root = owning_source_root(&lib.db, game).unwrap();
            let _ = refuse_arcade_set(&lib.db, game, &root, 1);
        }
        let arcade_total = t.elapsed();
        let t = Instant::now();
        let mut index = SaveSearchIndex::default();
        for game in &games {
            let _ = find_retroarch_saves_with(game, &locations, &mut index);
        }
        let saves = t.elapsed();
        let mut plan = rename_plan(&lib, &games);
        let t = Instant::now();
        guard_bulk_rename_plan_with_stats(&lib.db, &mut plan, &locations);
        let guard = t.elapsed();
        println!(
            "PROFILE games={count} guard={guard:?} | list_source_folders x{count}={folders:?} \
             find_archive_id x{count}={find_id:?} live_resolution x{count}={resolution:?} \
             source_root+arcade x{count}={arcade_total:?} saves(shared)={saves:?}"
        );
    }
}

/// Real mount boundary (ignored by default; needs a real mount, made without
/// root by a user namespace). `EMUWIZ_REAL_MOUNT_GAMES` names an empty
/// scratch folder whose `Pack` sub-folder is a separate mount, e.g.
/// `bwrap --dev-bind / / --unshare-user --tmpfs $DIR/Pack -- <test binary> ...`.
#[test]
#[ignore]
fn a_real_mount_beside_the_game_is_detected_by_device_and_mount_list() {
    let Some(games) = std::env::var_os("EMUWIZ_REAL_MOUNT_GAMES").map(PathBuf::from) else {
        panic!("EMUWIZ_REAL_MOUNT_GAMES is not set");
    };
    let pack = games.join("Pack");
    use std::os::unix::fs::MetadataExt;
    let device = |p: &Path| std::fs::metadata(p).unwrap().dev();
    assert_ne!(
        device(&games),
        device(&pack),
        "Pack must be a separate mount"
    );
    let game = games.join("Real Game.nes");
    std::fs::write(&game, b"g").unwrap();
    std::fs::write(pack.join("Someone Else.srm"), b"s").unwrap();
    std::fs::create_dir(pack.join("deep")).unwrap();
    std::fs::write(pack.join("deep").join("Real Game.srm"), b"s").unwrap();
    let none = RetroArchSaveLocations::default();
    // Real detection (default index reads /proc/self/mountinfo and devices).
    let mut index = SaveSearchIndex::default();
    assert_eq!(
        find_retroarch_saves_with(&game, &none, &mut index),
        Ok(vec![])
    );
    assert_eq!(index.stats.mounts_seen, 1, "{:?}", index.stats);
    assert_eq!(
        index.stats.folder_reads, 2,
        "game folder + mount top level only"
    );
    std::fs::write(pack.join("Real Game.srm"), b"s").unwrap();
    let refused = find_retroarch_saves(&game, &none).unwrap_err();
    assert!(refused.contains("separate mounted filesystem"), "{refused}");
    println!("REAL-MOUNT ok: {refused}");
}

#[test]
fn the_one_pass_platform_lookup_matches_the_per_file_lookup() {
    use super::rename_guard::LiveResolutions;
    let mut lib = Lib::new();
    let mut files = vec![
        lib.game("nes", "Plain.nes", "nes"),
        lib.game("arcade", "galaga.zip", "arcade"),
        lib.game("psx", "quest.iso", "psx"),
    ];
    let outside = lib.root.join("nes").join("Not Scanned.nes");
    std::fs::write(&outside, b"x").unwrap();
    files.push(outside);
    files.push(lib.root.join("nes").join("gone.nes"));
    // One path, two archive rows (a nested second source): both lookups
    // treat it as unknown rather than picking one.
    let psx = lib.root.join("psx");
    lib.db
        .register_source_folders(&[lib.root.clone(), psx.clone()])
        .unwrap();
    let nested = lib
        .db
        .list_source_folders()
        .unwrap()
        .into_iter()
        .find(|folder| folder.path == psx)
        .unwrap()
        .id;
    let archive = crate::Archive::from_path_in_root(psx.join("quest.iso"), &psx).unwrap();
    lib.db.upsert_archive(nested, &psx, &archive).unwrap();
    assert!(
        lib.db
            .find_archive_id_by_absolute_path(&psx.join("quest.iso"))
            .is_err()
    );

    let batched = LiveResolutions::read(&lib.db);
    for generation in [0, 1, 7] {
        for file in &files {
            assert_eq!(
                batched.for_path(file, generation),
                live_resolution_for(&lib.db, file, generation),
                "{} at generation {generation}",
                file.display()
            );
        }
    }
}

#[test]
fn grouped_collision_detection_matches_the_all_pairs_version() {
    use super::plan::{detect_collisions, detect_collisions_pairwise};
    let mut lib = Lib::new();
    let source = lib.game("nes", "Source.nes", "nes");
    let template = lib
        .plan(
            OrganisationMode::RenameInPlace,
            &[(&source, "Template (USA).nes")],
        )
        .entries
        .remove(0);
    let here = lib.root.join("nes");
    let there = lib.root.join("other");
    std::fs::create_dir_all(&there).unwrap();
    for existing in ["Taken (USA).nes", "case (usa).nes", "Linked.nes"] {
        std::fs::write(here.join(existing), b"x").unwrap();
    }
    std::os::unix::fs::symlink(&source, here.join("Link Here.nes")).unwrap();
    let pool = [
        here.join("A.nes"),
        here.join("a.nes"),
        here.join("Taken (USA).nes"),
        here.join("TAKEN (usa).nes"),
        here.join("Case (USA).nes"),
        here.join("Link Here.nes"),
        here.join("B.nes"),
        there.join("A.nes"),
        there.join("b.NES"),
        PathBuf::new(),
    ];
    let statuses = [
        OrganisationStatus::Suggested,
        OrganisationStatus::Suggested,
        OrganisationStatus::AlreadyOrganised,
        OrganisationStatus::Blocked,
        OrganisationStatus::Conflict,
    ];
    let modes = [
        OrganisationMode::RenameInPlace,
        OrganisationMode::BuildLinkedLibrary,
    ];
    let mut seed: u64 = 0x5eed;
    let mut next = |bound: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((seed >> 33) as usize) % bound
    };
    for _ in 0..60 {
        let size = 1 + next(120);
        let entries: Vec<_> = (0..size)
            .map(|_| {
                let mut entry = template.clone();
                entry.destination_path = pool[next(pool.len())].clone();
                entry.status = statuses[next(statuses.len())];
                entry.reason = (next(3) == 0).then(|| "earlier reason".to_string());
                entry.mode = modes[next(modes.len())];
                if next(4) == 0 {
                    entry.source_path = source.clone();
                }
                entry
            })
            .collect();
        let mut grouped = entries.clone();
        let mut pairwise = entries;
        detect_collisions(&lib.root, &mut grouped);
        detect_collisions_pairwise(&lib.root, &mut pairwise);
        assert_eq!(grouped, pairwise);
    }
}

/// Profile (ignored by default): where catalogue preparation and the Apply
/// revalidation spend their time.
#[test]
#[ignore]
fn catalogue_and_revalidate_phase_profile() {
    use std::time::Instant;
    let sizes: Vec<usize> = std::env::var("PREVIEW_BENCH_SIZES")
        .ok()
        .map(|v| v.split(',').filter_map(|n| n.trim().parse().ok()).collect())
        .unwrap_or_else(|| vec![1000, 2000]);
    for count in sizes {
        let (lib, games, _) = crowded_library(count);
        let plan = rename_plan(&lib, &games);
        let approved: BTreeSet<String> = plan
            .suggested()
            .map(|e| e.source_path.to_string_lossy().into_owned())
            .collect();
        let t = Instant::now();
        let mut transaction = build_organisation_transaction(&plan, &approved, 1).unwrap();
        let build = t.elapsed();
        let t = Instant::now();
        crate::database::organisation_paths::bind(&mut transaction, &lib.db).unwrap();
        let bind = t.elapsed();
        let t = Instant::now();
        let mut found = 0;
        for entry in &plan.entries {
            if transaction
                .entries
                .iter()
                .any(|e| e.source_path == entry.source_path)
            {
                found += 1;
            }
        }
        let copy_back = t.elapsed();
        let t = Instant::now();
        for entry in plan.suggested() {
            let _ = live_resolution_for(&lib.db, &entry.source_path, 1);
        }
        let resolutions = t.elapsed();
        let t = Instant::now();
        for entry in plan.suggested() {
            let candidate = OrganisationCandidate {
                source_path: entry.source_path.clone(),
                resolution: live_resolution_for(&lib.db, &entry.source_path, 1),
                canonical_name: entry
                    .destination_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned()),
                content_classification: None,
                original_metadata: Default::default(),
            };
            let _ = build_organisation_plan(&OrganisationPlanRequest {
                master_root: &plan.master_root,
                mode: plan.mode,
                content_policy: plan.content_policy,
                candidates: std::slice::from_ref(&candidate),
                generation: 1,
                unknown_folder: None,
                preferred_folders: None,
                link_target_roots: None,
            });
        }
        let replans = t.elapsed();
        println!(
            "CATALOGUE-PROFILE games={count} | prepare: build_transaction={build:?} bind={bind:?} \
             copy_back_find={copy_back:?} ({found}) | revalidate: live_resolution={resolutions:?} \
             resolution+one_entry_plan={replans:?}"
        );
    }
}

#[test]
fn batched_apply_revalidation_decides_exactly_as_the_per_entry_check() {
    use super::transaction::{
        revalidate_organisation_plan, revalidate_organisation_plan_per_entry,
    };
    let (mut lib, games, _) = crowded_library(40);
    let plan = rename_plan(&lib, &games);
    let database = lib.temp.path().join("library.sqlite3");
    let same_names = |path: &Path| {
        let stem = path.file_stem()?.to_string_lossy().into_owned();
        Some(format!("{stem} (USA).nes"))
    };
    let both = |plan: &OrganisationPlan, names: &dyn Fn(&Path) -> Option<String>| {
        let batched = revalidate_organisation_plan(plan, &database, names);
        let per_entry = revalidate_organisation_plan_per_entry(plan, &database, names);
        assert_eq!(batched, per_entry);
        batched
    };
    assert_eq!(both(&plan, &same_names), Ok(()));

    // A proposed name that changed since the preview.
    let renamed = |path: &Path| {
        if path.ends_with("Game 00007.nes") {
            Some("Something Else.nes".to_string())
        } else {
            same_names(path)
        }
    };
    assert!(
        both(&plan, &renamed)
            .unwrap_err()
            .contains("Game 00007.nes")
    );

    // The destination appeared on disk; a case-only sibling appeared.
    let nes = lib.root.join("nes");
    std::fs::write(nes.join("Game 00012 (USA).nes"), b"x").unwrap();
    assert!(
        both(&plan, &same_names)
            .unwrap_err()
            .contains("Game 00012.nes")
    );
    std::fs::remove_file(nes.join("Game 00012 (USA).nes")).unwrap();
    std::fs::write(nes.join("GAME 00003 (usa).nes"), b"x").unwrap();
    assert!(
        both(&plan, &same_names)
            .unwrap_err()
            .contains("Game 00003.nes")
    );
    std::fs::remove_file(nes.join("GAME 00003 (usa).nes")).unwrap();

    // Two failures: both report the first in plan order.
    std::fs::write(nes.join("Game 00030 (USA).nes"), b"x").unwrap();
    std::fs::write(nes.join("Game 00020 (USA).nes"), b"x").unwrap();
    assert!(
        both(&plan, &same_names)
            .unwrap_err()
            .contains("Game 00020.nes")
    );
    for name in ["Game 00030 (USA).nes", "Game 00020 (USA).nes"] {
        std::fs::remove_file(nes.join(name)).unwrap();
    }

    // The platform changed; the source file went away.
    let id = lib
        .db
        .find_archive_id_by_absolute_path(&games[5])
        .unwrap()
        .unwrap();
    lib.db.set_manual_platform(id, "snes").unwrap();
    assert!(
        both(&plan, &same_names)
            .unwrap_err()
            .contains("Game 00005.nes")
    );
    lib.db.set_manual_platform(id, "nes").unwrap();
    std::fs::remove_file(&games[9]).unwrap();
    assert!(
        both(&plan, &same_names)
            .unwrap_err()
            .contains("Game 00009.nes")
    );
}

/// Benchmark (ignored by default; meant for `--release`): the preview and
/// Apply-check stages Blue runs, through the core functions, at 1000, 2000
/// and 4000 games (override with PREVIEW_BENCH_SIZES=1000,2000).
#[test]
#[ignore]
fn core_pipeline_benchmark() {
    use super::rename_guard::LiveResolutions;
    use std::time::Instant;
    let sizes: Vec<usize> = std::env::var("PREVIEW_BENCH_SIZES")
        .ok()
        .map(|v| v.split(',').filter_map(|n| n.trim().parse().ok()).collect())
        .unwrap_or_else(|| vec![1000, 2000, 4000]);
    let rss = |field: &str| rss_kib(field);
    for count in sizes {
        let started = Instant::now();
        let (lib, games, locations) = crowded_library(count);
        let setup = started.elapsed();
        let database = lib.temp.path().join("library.sqlite3");
        let rss_start = rss("VmRSS:");
        // Preview.
        let t = Instant::now();
        let resolutions = LiveResolutions::read(&lib.db);
        let candidates: Vec<OrganisationCandidate> = games
            .iter()
            .map(|game| OrganisationCandidate {
                source_path: game.clone(),
                resolution: resolutions.for_path(game, 1),
                canonical_name: Some(format!(
                    "{} (USA).nes",
                    game.file_stem().unwrap().to_string_lossy()
                )),
                content_classification: None,
                original_metadata: Default::default(),
            })
            .collect();
        let lookup = t.elapsed();
        let t = Instant::now();
        let mut plan = build_organisation_plan(&OrganisationPlanRequest {
            master_root: &lib.root,
            mode: OrganisationMode::RenameInPlace,
            content_policy: ContentSelectionPolicy::AllEntries,
            candidates: &candidates,
            generation: 1,
            unknown_folder: None,
            preferred_folders: None,
            link_target_roots: None,
        });
        let planning = t.elapsed();
        let t = Instant::now();
        let stats = guard_bulk_rename_plan_with_stats(&lib.db, &mut plan, &locations);
        let guard = t.elapsed();
        let t = Instant::now();
        super::transaction::prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
        let catalogue = t.elapsed();
        let preview = lookup + planning + guard + catalogue;
        let rss_preview = rss("VmRSS:");
        // Apply checks (nothing is applied).
        let approved: BTreeSet<String> = plan
            .suggested()
            .map(|e| e.source_path.to_string_lossy().into_owned())
            .collect();
        let names =
            |path: &Path| Some(format!("{} (USA).nes", path.file_stem()?.to_string_lossy()));
        let t = Instant::now();
        let revalidated =
            super::transaction::revalidate_organisation_plan(&plan, &database, &names);
        let revalidate = t.elapsed();
        let t = Instant::now();
        let reguarded = refuse_if_newly_blocked(&lib.db, &plan, &approved, &locations);
        let reguard = t.elapsed();
        println!(
            "CORE-PIPELINE games={count} setup={setup:?} | PREVIEW total={preview:?} = \
             lookup={lookup:?} plan={planning:?} guard={guard:?} catalogue={catalogue:?} | \
             suggested={} blocked={} | rss_start_kib={rss_start} rss_after_preview_kib={rss_preview} \
             peak_kib={} | APPLY checks total={:?} = revalidate={revalidate:?} ({}) reguard={reguard:?} ({})",
            plan.suggested().count(),
            stats.blocked,
            rss("VmHWM:"),
            revalidate + reguard,
            if revalidated.is_ok() { "ok" } else { "refused" },
            if reguarded.is_ok() { "ok" } else { "refused" },
        );
        assert!(revalidated.is_ok() && reguarded.is_ok());
    }
}

/// The bulk rename carries each game's saves in the same journal, and one
/// Undo puts games and saves back together.
#[test]
fn a_bulk_rename_carries_the_saves_and_one_undo_puts_everything_back() {
    let mut lib = Lib::new();
    let hero = lib.game("snes", "hero_final v2.sfc", "snes");
    let plain = lib.game("snes", "plain.sfc", "snes");
    let saves = lib.temp.path().join("saves");
    std::fs::create_dir_all(saves.join("Snes9x")).unwrap();
    let ra_save = saves.join("Snes9x").join("hero_final v2.srm");
    std::fs::write(&ra_save, b"progress").unwrap();
    let beside = lib.root.join("snes").join("hero_final v2.srm");
    std::fs::write(&beside, b"beside").unwrap();
    let locations = RetroArchSaveLocations {
        directories: vec![saves.clone()],
        ..Default::default()
    };
    let mut plan = lib.plan(
        OrganisationMode::RenameInPlace,
        &[(&hero, "Hero (USA).sfc"), (&plain, "Plain (USA).sfc")],
    );
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &locations), 0);
    let approved = approved_suggested(&plan);
    let extra = bulk_save_entries(&lib.db, &plan, &approved, &locations).unwrap();
    assert_eq!(extra.entries.len(), 2, "both saves of the one game");
    prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
    let mut transaction = build_organisation_transaction(&plan, &approved, 1).unwrap();
    let mut all = approved.clone();
    transaction.entries.extend(extra.entries);
    all.extend(extra.approved);
    let mut roots = vec![lib.root.clone()];
    roots.extend(extra.roots);
    let journal = lib.journal();
    let outcome = apply_organisation_transaction(
        &mut transaction,
        &all,
        1,
        crate::safe_read::TrustedRoots::from_paths(roots),
        &journal,
        &AtomicBool::new(false),
        OrganisationMode::RenameInPlace,
        &lib.root,
        &lib.db,
    )
    .unwrap();
    assert_eq!(outcome.transaction.state, TransactionState::Applied);
    let new_ra = saves.join("Snes9x").join("Hero (USA).srm");
    let new_beside = lib.root.join("snes").join("Hero (USA).srm");
    assert!(!ra_save.exists() && !beside.exists() && !hero.exists());
    assert_eq!(std::fs::read(&new_ra).unwrap(), b"progress");
    assert_eq!(std::fs::read(&new_beside).unwrap(), b"beside");
    assert!(lib.root.join("snes").join("Hero (USA).sfc").exists());

    let undo = rollback_organisation_transaction(
        &mut transaction,
        &journal,
        &AtomicBool::new(false),
        &lib.root,
    )
    .unwrap();
    assert_eq!(undo.rollback.result, RollbackResult::FullyRolledBack);
    assert_eq!(std::fs::read(&ra_save).unwrap(), b"progress");
    assert_eq!(std::fs::read(&beside).unwrap(), b"beside");
    assert!(hero.exists() && !new_ra.exists() && !new_beside.exists());
}

/// Only what the one-game Rename also refuses stays refused in bulk.
#[test]
fn bulk_rename_still_refuses_saves_the_one_game_rename_refuses() {
    let mut lib = Lib::new();
    let hero = lib.game("snes", "Hero.sfc", "snes");
    let saves = lib.temp.path().join("saves");
    std::fs::create_dir_all(&saves).unwrap();
    std::fs::write(saves.join("Hero.srm"), b"s").unwrap();
    // The new save name is already taken.
    std::fs::write(saves.join("Hero (USA).srm"), b"other").unwrap();
    let locations = RetroArchSaveLocations {
        directories: vec![saves],
        ..Default::default()
    };
    let mut plan = lib.plan(
        OrganisationMode::RenameInPlace,
        &[(&hero, "Hero (USA).sfc")],
    );
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &locations), 1);
    let reason = plan.entries[0].reason.clone().unwrap();
    assert!(
        reason.contains("already exists") && reason.contains("Game Details"),
        "{reason}"
    );
}

/// O8 (reviewer C B1): Bulk Rename holds back only the game RetroArch has
/// loaded without a save yet, with the reason, and carries on with the rest.
#[test]
fn bulk_rename_holds_back_only_the_game_retroarch_has_loaded() {
    let mut lib = Lib::new();
    let loaded = lib.game("nes", "Quest.nes", "nes");
    let free = lib.game("nes", "Other.nes", "nes");
    let locations = RetroArchSaveLocations {
        retroarch_running: true,
        retroarch_open: vec![loaded.clone()],
        ..Default::default()
    };
    let mut plan = lib.plan(
        OrganisationMode::RenameInPlace,
        &[(&loaded, "Quest (USA).nes"), (&free, "Other (USA).nes")],
    );
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &locations), 1);
    let rows = statuses(&plan);
    assert_eq!(rows["Quest.nes"].0, OrganisationStatus::Blocked);
    assert!(rows["Quest.nes"].1.contains("RetroArch has this game open"));
    assert_eq!(rows["Other.nes"].0, OrganisationStatus::Suggested);
}

/// O8 (ORACLE): a game RetroArch loads during a long Bulk Rename, with no
/// save yet, is held back with the reason when its turn comes; the rest are
/// renamed. What RetroArch has open is read again only after the interval
/// (one scan for the run, never one per game).
#[test]
fn a_game_loaded_during_a_bulk_rename_is_held_back_and_the_rest_carry_on() {
    use std::cell::Cell;
    use std::rc::Rc;
    let mut lib = Lib::new();
    let first = lib.game("nes", "First.nes", "nes");
    let loaded = lib.game("nes", "Quest.nes", "nes");
    let mut plan = lib.plan(
        OrganisationMode::RenameInPlace,
        &[(&first, "First (USA).nes"), (&loaded, "Quest (USA).nes")],
    );
    guard_bulk_rename_plan(&lib.db, &mut plan, &no_saves());
    prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
    let approved = approved_suggested(&plan);
    assert_eq!(approved.len(), 2, "nothing was open at the preview");
    let mut transaction =
        build_organisation_transaction(&plan, &approved, plan.generation).unwrap();

    // The scan, counted: RetroArch now has Quest loaded.
    let scans = Rc::new(Cell::new(0));
    let counted = scans.clone();
    let now_open = loaded.clone();
    let mut gate = super::rename_guard::first_save_gate_with(
        no_saves(),
        BTreeSet::new(),
        std::time::Duration::ZERO,
        Box::new(move || {
            counted.set(counted.get() + 1);
            (true, vec![now_open.clone()])
        }),
    );
    // Within the interval the earlier answer is reused: no scan.
    let mut idle = super::rename_guard::first_save_gate_with(
        no_saves(),
        BTreeSet::new(),
        std::time::Duration::from_secs(3600),
        Box::new(|| panic!("scanned inside the interval")),
    );
    for entry in &transaction.entries {
        assert_eq!(idle(entry), None);
    }
    // Clone-free hand-over to the executor through the hold-back hook.
    let _hold =
        crate::dat::rename_apply::executor::HoldBack::enter(Box::new(move |entry| gate(entry)));
    std::fs::create_dir_all(lib.journal()).unwrap();
    let cancel = AtomicBool::new(false);
    let outcome = apply_organisation_transaction(
        &mut transaction,
        &approved,
        plan.generation,
        crate::safe_read::TrustedRoots::from_paths(vec![lib.root.clone()]),
        &lib.journal(),
        &cancel,
        OrganisationMode::RenameInPlace,
        &lib.root,
        &lib.db,
    )
    .unwrap();
    assert!(lib.root.join("nes").join("First (USA).nes").exists() && !first.exists());
    assert!(loaded.exists(), "the loaded game is not renamed");
    assert!(!lib.root.join("nes").join("Quest (USA).nes").exists());
    let held = outcome
        .transaction
        .entries
        .iter()
        .find(|entry| entry.source_path == loaded)
        .unwrap();
    assert_eq!(
        held.state,
        crate::dat::rename_apply::model::EntryState::Skipped
    );
    assert!(
        held.failure_reason
            .as_deref()
            .is_some_and(|why| why.contains("RetroArch has this game open")),
        "{held:?}"
    );
    assert!(scans.get() >= 1);
}

/// O8 (reviewer C): during a long Bulk Rename, what RetroArch has open is
/// read again at most every interval (one scan, not one per game), and a game
/// it loads meanwhile, with no save yet, is held back alone.
#[test]
fn the_bulk_rename_gate_rereads_retroarch_at_most_every_interval() {
    use crate::dat::rename_apply::model::TransactionEntry;
    let mut lib = Lib::new();
    let quest = lib.game("nes", "Quest.nes", "nes");
    let other = lib.game("nes", "Other.nes", "nes");
    let plan = lib.plan(
        OrganisationMode::RenameInPlace,
        &[(&quest, "Quest (USA).nes"), (&other, "Other (USA).nes")],
    );
    let entry = |source: &Path| -> TransactionEntry {
        let row = plan
            .entries
            .iter()
            .find(|e| e.source_path == source)
            .unwrap();
        crate::dat::rom_organisation::game_rename::save_entry(
            &row.source_path,
            &crate::dat::rom_organisation::game_rename::SaveRename {
                source: row.source_path.clone(),
                destination: row.destination_path.clone(),
                identity: crate::dat::rename_apply::identity::capture_identity(&row.source_path)
                    .unwrap(),
            },
        )
    };
    let scans = std::rc::Rc::new(std::cell::Cell::new(0));
    let loaded = std::rc::Rc::new(std::cell::RefCell::new(Vec::<PathBuf>::new()));
    let (count, open) = (scans.clone(), loaded.clone());
    let mut gate = super::rename_guard::first_save_gate_with(
        RetroArchSaveLocations::default(),
        BTreeSet::new(),
        std::time::Duration::from_millis(200),
        Box::new(move || {
            count.set(count.get() + 1);
            (true, open.borrow().clone())
        }),
    );
    // RetroArch was not running when the run started.
    for _ in 0..50 {
        assert_eq!(gate(&entry(&quest)), None);
    }
    assert_eq!(scans.get(), 0, "no scan before the interval");
    // The player loads Quest; within one interval it is held back alone.
    loaded.borrow_mut().push(quest.clone());
    std::thread::sleep(std::time::Duration::from_millis(250));
    let why = gate(&entry(&quest)).expect("held back after the next read");
    assert!(why.contains("RetroArch has this game open"), "{why}");
    assert_eq!(gate(&entry(&other)), None);
    assert_eq!(scans.get(), 1, "one scan for the whole interval");
}

/// A game that is really a 7z (the name says nothing) keeps its file name at
/// Apply, so its saves keep theirs: saves follow only games that are renamed.
#[test]
fn the_saves_of_a_game_that_keeps_its_file_name_are_not_renamed() {
    let mut lib = Lib::new();
    let hero = lib.game("snes", "hero_final v2.sfc", "snes");
    let plain = lib.game("snes", "plain.sfc", "snes");
    // The "game" is a 7z under a plain name.
    std::fs::write(&hero, [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C, 0, 0]).unwrap();
    let saves = lib.temp.path().join("saves");
    std::fs::create_dir_all(saves.join("Snes9x")).unwrap();
    std::fs::write(saves.join("Snes9x").join("hero_final v2.srm"), b"progress").unwrap();
    std::fs::write(saves.join("Snes9x").join("plain.srm"), b"plain progress").unwrap();
    let locations = RetroArchSaveLocations {
        directories: vec![saves.clone()],
        ..Default::default()
    };
    let plan = lib.plan(
        OrganisationMode::RenameInPlace,
        &[(&hero, "Hero (USA).sfc"), (&plain, "Plain (USA).sfc")],
    );
    let approved = approved_suggested(&plan);
    let extra = bulk_save_entries(&lib.db, &plan, &approved, &locations).unwrap();
    assert_eq!(
        extra.entries.len(),
        1,
        "only the renamed game's save follows"
    );
    assert!(
        extra
            .entries
            .iter()
            .all(|entry| entry.source_path.to_string_lossy().contains("plain.srm"))
    );
    assert_eq!(
        super::kept_file_names(&plan, &approved),
        vec![hero.clone()],
        "the kept game is named"
    );
}

/// Renames two games; their Undo comes in [`leave_one_away`].
fn rename_two(lib: &Lib, games: [&Path; 2]) -> (String, [PathBuf; 2]) {
    use super::game_rename::{
        ApprovalSurface, apply_game_rename_batch, approve_preview, preview_game_rename,
    };
    let previews = [(games[0], "Renamed One"), (games[1], "Renamed Two")]
        .map(|(game, name)| preview_game_rename(&lib.db, game, name, 1, &no_saves()).unwrap());
    let refs: Vec<_> = previews.iter().collect();
    let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
    let id = apply_game_rename_batch(
        &refs,
        &approval,
        &lib.db,
        &lib.journal(),
        &AtomicBool::new(false),
        &no_saves(),
    )
    .unwrap()
    .transaction
    .transaction_id;
    (id, previews.map(|preview| preview.destination))
}

/// Undoes [`rename_two`] while the first game is away: the second goes back,
/// the first still needs its old name.
fn leave_one_away(lib: &Lib, id: &str, renamed: &Path) -> PathBuf {
    let away = lib.temp.path().join("away");
    std::fs::rename(renamed, &away).unwrap();
    let _ = super::game_rename::undo_rename_by_id(&lib.journal(), id, &AtomicBool::new(false));
    away
}

/// Writes into `journal` an Undo that did not finish and still needs the
/// name `old` for the file now at `now` (made by a real rename and Undo in a
/// library of its own). [`finish_undo`] ends it.
pub(crate) fn unfinished_undo(
    journal: &Path,
    old: &Path,
    now: &Path,
) -> crate::dat::rename_apply::RenameTransaction {
    use crate::dat::rename_apply::journal::{journal_path, read_journal, write_journal};
    let mut lib = Lib::new();
    let held = lib.game("nes", "Held.nes", "nes");
    let back = lib.game("nes", "Back.nes", "nes");
    let (id, renamed) = rename_two(&lib, [&held, &back]);
    leave_one_away(&lib, &id, &renamed[0]);
    let mut undo = read_journal(&journal_path(&lib.journal(), &id).unwrap()).unwrap();
    for entry in &mut undo.entries {
        if entry.source_path == held {
            entry.source_path = old.to_path_buf();
            entry.destination_path = now.to_path_buf();
        }
    }
    assert_eq!(
        super::game_rename::names_an_undo_needs(&undo),
        vec![(old.to_path_buf(), now.to_path_buf())]
    );
    std::fs::create_dir_all(journal).unwrap();
    write_journal(journal, &undo).unwrap();
    undo
}

/// Leaves `undo` as a crash in the middle of it does.
pub(crate) fn cut_off_undo(journal: &Path, undo: &mut crate::dat::rename_apply::RenameTransaction) {
    use crate::dat::rename_apply::model::EntryState;
    undo.state = TransactionState::RollingBack;
    for entry in &mut undo.entries {
        if entry.state != EntryState::RolledBack {
            entry.state = EntryState::RollingBack;
        }
    }
    crate::dat::rename_apply::journal::write_journal(journal, undo).unwrap();
}

pub(crate) fn finish_undo(journal: &Path, undo: &mut crate::dat::rename_apply::RenameTransaction) {
    use crate::dat::rename_apply::model::EntryState;
    for entry in &mut undo.entries {
        entry.state = EntryState::RolledBack;
    }
    undo.state = TransactionState::RolledBack;
    crate::dat::rename_apply::journal::write_journal(journal, undo).unwrap();
}

/// Bulk Rename: a game on a name an unfinished Undo needs is Blocked in the
/// preview; one that got into an older preview is held back at Apply, the
/// other games are renamed; and that Undo is never refused itself.
#[test]
fn bulk_rename_holds_the_game_that_would_take_a_name_an_unfinished_undo_needs() {
    use super::game_rename::{ReservedWatch, undo_rename_by_id};
    use super::rename_guard::{block_reserved_names, reserved_names_gate};
    use crate::dat::rename_apply::model::EntryState;
    let mut lib = Lib::new();
    let held = lib.game("nes", "Quest.nes", "nes");
    let back = lib.game("nes", "Back.nes", "nes");
    let taker = lib.game("nes", "loose one.nes", "nes");
    let free = lib.game("nes", "loose two.nes", "nes");
    let (id, renamed) = rename_two(&lib, [&held, &back]);
    let wanted: &[(&Path, &str)] = &[(&taker, "Quest.nes"), (&free, "Free (USA).nes")];

    // Previewed before that Undo ran, when the name was simply free.
    let mut plan = lib.plan(OrganisationMode::RenameInPlace, wanted);
    assert_eq!(block_reserved_names(&mut plan, &lib.journal()), Ok(None));
    prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
    let approved = approved_suggested(&plan);
    assert_eq!(approved.len(), 2);
    let away = leave_one_away(&lib, &id, &renamed[0]);

    // A preview made now says it, and only for that game.
    let mut late = lib.plan(OrganisationMode::RenameInPlace, wanted);
    block_reserved_names(&mut late, &lib.journal()).unwrap();
    let shown = statuses(&late);
    assert_eq!(shown["loose one.nes"].0, OrganisationStatus::Blocked);
    assert!(shown["loose one.nes"].1.contains("finish that Undo first"));
    assert_eq!(shown["loose two.nes"].0, OrganisationStatus::Suggested);

    // The older preview applied now: held back with the reason, not done.
    let mut transaction = build_organisation_transaction(&plan, &approved, 1).unwrap();
    let watch = ReservedWatch::open(&lib.journal(), &transaction.transaction_id, false).unwrap();
    let outcome = {
        let _hold = crate::dat::rename_apply::executor::HoldBack::enter(reserved_names_gate(
            watch,
            &transaction.entries,
            None,
        ));
        apply_organisation_transaction(
            &mut transaction,
            &approved,
            1,
            crate::safe_read::TrustedRoots::from_paths(vec![lib.root.clone()]),
            &lib.journal(),
            &AtomicBool::new(false),
            OrganisationMode::RenameInPlace,
            &lib.root,
            &lib.db,
        )
        .unwrap()
    };
    assert_eq!((outcome.summary.applied, outcome.summary.skipped), (1, 1));
    let entry = outcome
        .transaction
        .entries
        .iter()
        .find(|entry| entry.source_path == taker)
        .unwrap();
    assert_eq!(entry.state, EntryState::Skipped);
    assert!(
        entry
            .failure_reason
            .as_deref()
            .unwrap()
            .contains("is the old name")
    );
    let line = super::rename_guard::held_back_line(&outcome.transaction).unwrap();
    assert!(
        line.starts_with("Left as it was: loose one.nes. Quest.nes is the old name")
            && !line.contains("more."),
        "{line}"
    );
    assert!(taker.exists() && !held.exists());
    assert!(!free.exists() && lib.root.join("nes/Free (USA).nes").exists());

    // The game is back: its Undo goes through, and the name is its own.
    std::fs::rename(&away, &renamed[0]).unwrap();
    undo_rename_by_id(&lib.journal(), &id, &AtomicBool::new(false)).unwrap();
    assert!(held.exists() && taker.exists());
}

/// A disc set with one file on a reserved name waits whole.
#[test]
fn a_disc_set_with_one_file_on_a_reserved_name_is_held_whole() {
    let mut lib = Lib::new();
    // Two discs of one list; the list itself is no game of the library.
    let list = lib.root.join("loose/Quest.m3u");
    let one = lib.game("loose", "Quest (Disc 1).iso", "psx");
    let two = lib.game("loose", "Quest (Disc 2).iso", "psx");
    let mut plan = lib.plan(
        OrganisationMode::MoveRealFile,
        &[(&one, "Quest (Disc 1).iso"), (&two, "Quest (Disc 2).iso")],
    );
    for entry in &mut plan.entries {
        entry.disc_set = Some(list.clone());
        entry.status = OrganisationStatus::Suggested;
        entry.reason = None;
    }
    let wanted = plan
        .entries
        .iter()
        .find(|entry| entry.source_path == two)
        .unwrap()
        .destination_path
        .clone();
    assert_ne!(wanted, two);
    let now = lib.root.join("elsewhere.iso");
    unfinished_undo(&lib.journal(), &wanted, &now);
    super::rename_guard::block_reserved_names(&mut plan, &lib.journal()).unwrap();
    assert!(
        plan.entries
            .iter()
            .all(|entry| entry.status == OrganisationStatus::Blocked),
        "{:?}",
        statuses(&plan)
    );
}

/// An Undo cut off by a crash keeps its names, in the preview and at Apply.
#[test]
fn an_undo_cut_off_by_a_crash_keeps_the_names_it_needs() {
    use super::game_rename::ReservedNames;
    let mut lib = Lib::new();
    let taker = lib.game("nes", "loose.nes", "nes");
    let old = lib.root.join("nes/Quest.nes");
    let now = lib.root.join("nes/Renamed.nes");
    let mut undo = unfinished_undo(&lib.journal(), &old, &now);
    cut_off_undo(&lib.journal(), &mut undo);
    let mut plan = lib.plan(OrganisationMode::RenameInPlace, &[(&taker, "Quest.nes")]);
    super::rename_guard::block_reserved_names(&mut plan, &lib.journal()).unwrap();
    assert_eq!(statuses(&plan)["loose.nes"].0, OrganisationStatus::Blocked);
    // A file it already put back keeps nothing reserved.
    std::fs::write(&old, b"back").unwrap();
    let names = ReservedNames::read(&lib.journal()).unwrap();
    assert!(names.conflict(&taker, &old).is_none());
}

/// A record with bytes that are not text, and one whose folder moved away
/// with a link left in its place, are named; neither stops every rename, and
/// the names in the second still count. A record that cannot be opened does.
#[cfg(unix)]
#[test]
fn a_lasting_problem_in_one_history_record_does_not_stop_every_rename() {
    use super::game_rename::ReservedNames;
    use crate::dat::rename_apply::model::EntryState;
    let lib = Lib::new();
    std::fs::create_dir_all(lib.journal()).unwrap();
    let bytes = lib.journal().join("aa-not-text.json");
    std::fs::write(&bytes, [0xff, 0xfe, 0x00]).unwrap();
    let read = ReservedNames::read(&lib.journal()).unwrap();
    assert!(read.damaged_notice().unwrap().contains("aa-not-text.json"));
    std::fs::remove_file(&bytes).unwrap();

    let here = lib.root.join("here");
    std::fs::create_dir_all(&here).unwrap();
    let old = here.join("Quest.nes");
    let mut undo = unfinished_undo(&lib.journal(), &old, &here.join("Renamed.nes"));
    for entry in &mut undo.entries {
        if entry.source_path == old {
            entry.state = EntryState::Applied;
        }
    }
    crate::dat::rename_apply::journal::write_journal(&lib.journal(), &undo).unwrap();
    assert_eq!(
        ReservedNames::read(&lib.journal())
            .unwrap()
            .damaged_notice(),
        None
    );
    std::fs::rename(&here, lib.root.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(lib.root.join("elsewhere"), &here).unwrap();
    let read = ReservedNames::read(&lib.journal()).unwrap();
    assert!(read.damaged_notice().unwrap().contains("somewhere else"));
    assert!(
        read.conflict(&lib.root.join("nes/loose.nes"), &old)
            .is_some()
    );
    // Organise stays strict.
    assert!(ReservedNames::read_whole(&lib.journal()).is_err());

    std::fs::create_dir(lib.journal().join("zz-no-answer.json")).unwrap();
    assert!(ReservedNames::read(&lib.journal()).is_err());
}

/// An Undo that starts during a long run counts from the next game on; a
/// game already begun is not split, and a disc set waits whole, by name.
#[test]
fn an_undo_that_starts_during_a_run_holds_the_games_still_to_come() {
    use super::game_rename::ReservedWatch;
    let mut lib = Lib::new();
    let games =
        ["One", "Two", "Disc"].map(|name| lib.game("nes", &format!("{name} loose.nes"), "nes"));
    let new = ["One", "Two", "Disc"].map(|name| lib.root.join(format!("nes/{name}.nes")));
    let undo = unfinished_undo(&lib.journal(), &new[0], &lib.root.join("nes/x.nes"));
    let mut entry = undo.entries[0].clone();
    entry.unknown.clear();
    let mut entries: Vec<_> = games
        .iter()
        .zip(&new)
        .map(|(from, to)| {
            entry.source_path = from.clone();
            entry.destination_path = to.clone();
            entry.clone()
        })
        .collect();
    entries[2].unknown.insert(
        crate::database::organisation_paths::DISC_SET_KEY.into(),
        serde_json::json!({ "lead": games[2] }),
    );
    finish_undo(&lib.journal(), &mut undo.clone());
    let watch = ReservedWatch::open(&lib.journal(), "this-run", false).unwrap();
    let mut gate = super::rename_guard::reserved_names_gate(watch, &entries, None);
    assert_eq!(gate(&entries[0]), None);
    for name in &new {
        unfinished_undo(&lib.journal(), name, &lib.root.join("nes/x.nes"));
    }
    assert_eq!(gate(&entries[0]), None, "a game already begun goes on");
    assert!(
        gate(&entries[1])
            .unwrap()
            .contains("Two.nes is the old name")
    );
    assert!(
        gate(&entries[2])
            .unwrap()
            .contains("the disc set Disc loose.nes")
    );
}

/// Only bulk_rename_stop_finishes_a_renamed_games_saves_with_and_without_windows
/// uses it (one test, so no other test races on it).
static STOP: AtomicBool = AtomicBool::new(false);

fn stop_at_b(source: &Path) {
    if source.file_name().is_some_and(|n| n == "b.sfc") {
        STOP.store(true, std::sync::atomic::Ordering::SeqCst);
        return;
    }
    crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(stop_at_b));
}

/// ORACLE (2026-12-24): Bulk Rename appends every save after ALL games. A
/// Stop after a game with saves was renamed finishes that game's saves (also
/// when an open window had already marked them `Applying`), starts nothing
/// new, and Undo brings everything back.
fn stop_after_a_renamed_game_with_a_save(windows: bool) {
    let mut lib = Lib::new();
    let names = ["a", "b", "c", "d"];
    let games: Vec<PathBuf> = names
        .iter()
        .map(|n| lib.game("snes", &format!("{n}.sfc"), "snes"))
        .collect();
    let folder = lib.root.join("snes");
    for n in ["b", "c"] {
        std::fs::write(folder.join(format!("{n}.srm")), format!("{n} progress")).unwrap();
    }
    let locations = RetroArchSaveLocations::default();
    let renames: Vec<(PathBuf, String)> = games
        .iter()
        .zip(names)
        .map(|(g, n)| (g.clone(), format!("{} (USA).sfc", n.to_uppercase())))
        .collect();
    let pairs: Vec<(&Path, &str)> = renames
        .iter()
        .map(|(g, n)| (g.as_path(), n.as_str()))
        .collect();
    let mut plan = lib.plan(OrganisationMode::RenameInPlace, &pairs);
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &locations), 0);
    let approved = approved_suggested(&plan);
    let extra = bulk_save_entries(&lib.db, &plan, &approved, &locations).unwrap();
    assert_eq!(extra.entries.len(), 2, "b's and c's saves");
    prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
    let mut transaction = build_organisation_transaction(&plan, &approved, 1).unwrap();
    let mut all = approved.clone();
    transaction.entries.extend(extra.entries);
    all.extend(extra.approved);
    let journal = lib.journal();
    let _windows = windows.then(crate::dat::rename_apply::executor::WindowGuard::enter);
    STOP.store(false, std::sync::atomic::Ordering::SeqCst);
    crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(stop_at_b));
    let applied = apply_organisation_transaction(
        &mut transaction,
        &all,
        1,
        crate::safe_read::TrustedRoots::from_paths([lib.root.clone()]),
        &journal,
        &STOP,
        OrganisationMode::RenameInPlace,
        &lib.root,
        &lib.db,
    );
    crate::dat::rename_apply::executor::set_test_before_rename_hook(None);
    applied.expect("a Stop is not an error");
    let why = format!("windows {windows}");
    // a and b renamed, b with its save; c and d not started, c's save untouched.
    assert!(folder.join("A (USA).sfc").exists(), "{why}");
    assert!(folder.join("B (USA).sfc").exists(), "{why}");
    assert_eq!(
        std::fs::read(folder.join("B (USA).srm")).ok().as_deref(),
        Some(&b"b progress"[..]),
        "{why}: b's save renamed with it"
    );
    assert!(!folder.join("b.srm").exists(), "{why}");
    assert!(
        folder.join("c.sfc").exists() && folder.join("d.sfc").exists(),
        "{why}"
    );
    assert_eq!(
        std::fs::read(folder.join("c.srm")).ok().as_deref(),
        Some(&b"c progress"[..]),
        "{why}"
    );
    assert!(!folder.join("C (USA).srm").exists(), "{why}");
    let undo = rollback_organisation_transaction(
        &mut transaction,
        &journal,
        &AtomicBool::new(false),
        &lib.root,
    )
    .unwrap();
    assert_eq!(
        undo.rollback.result,
        RollbackResult::FullyRolledBack,
        "{why}"
    );
    for n in names {
        assert!(folder.join(format!("{n}.sfc")).exists(), "{why}: {n} back");
    }
    assert_eq!(
        std::fs::read(folder.join("b.srm")).ok().as_deref(),
        Some(&b"b progress"[..]),
        "{why}"
    );
    assert!(!folder.join("B (USA).srm").exists(), "{why}");
}

/// Both cases in ONE test, one after the other: they share the static
/// STOP, which two tests running side by side would race on.
#[test]
fn bulk_rename_stop_finishes_a_renamed_games_saves_with_and_without_windows() {
    stop_after_a_renamed_game_with_a_save(true);
    stop_after_a_renamed_game_with_a_save(false);
}

fn crash_at_b_save(source: &Path) {
    if source.file_name().is_some_and(|n| n == "b.srm") {
        panic!("EmuWiz ended here (test)");
    }
    crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(crash_at_b_save));
}

/// ORACLE (2026-12-24): EmuWiz ends after a game was renamed but before its
/// save followed. After the restart's settling the game is played, so a NEW
/// save exists under the new name while the old save keeps the old one.
/// Undo must keep both saves, overwrite nothing and say so.
#[test]
fn a_save_made_after_a_crash_split_a_game_from_its_save_is_kept_by_undo() {
    let mut lib = Lib::new();
    let names = ["a", "b", "c"];
    let games: Vec<PathBuf> = names
        .iter()
        .map(|n| lib.game("snes", &format!("{n}.sfc"), "snes"))
        .collect();
    let folder = lib.root.join("snes");
    std::fs::write(folder.join("b.srm"), b"b before").unwrap();
    let locations = RetroArchSaveLocations::default();
    let renames: Vec<(PathBuf, String)> = games
        .iter()
        .zip(names)
        .map(|(g, n)| (g.clone(), format!("{} (USA).sfc", n.to_uppercase())))
        .collect();
    let pairs: Vec<(&Path, &str)> = renames
        .iter()
        .map(|(g, n)| (g.as_path(), n.as_str()))
        .collect();
    let mut plan = lib.plan(OrganisationMode::RenameInPlace, &pairs);
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &locations), 0);
    let approved = approved_suggested(&plan);
    let extra = bulk_save_entries(&lib.db, &plan, &approved, &locations).unwrap();
    assert_eq!(extra.entries.len(), 1, "b's save");
    prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
    let mut transaction = build_organisation_transaction(&plan, &approved, 1).unwrap();
    let mut all = approved.clone();
    transaction.entries.extend(extra.entries);
    all.extend(extra.approved);
    let journal = lib.journal();
    let id = transaction.transaction_id.clone();
    crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(crash_at_b_save));
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        apply_organisation_transaction(
            &mut transaction,
            &all,
            1,
            crate::safe_read::TrustedRoots::from_paths([lib.root.clone()]),
            &journal,
            &AtomicBool::new(false),
            OrganisationMode::RenameInPlace,
            &lib.root,
            &lib.db,
        )
    }));
    crate::dat::rename_apply::executor::set_test_before_rename_hook(None);
    assert!(crashed.is_err(), "the run ended at b's save");
    assert!(folder.join("B (USA).sfc").exists(), "b was renamed");
    assert!(folder.join("b.srm").exists(), "its save was not yet");
    // The restart: what is on disk settles the journal.
    let path = crate::dat::rename_apply::journal_path(&journal, &id).unwrap();
    let mut settled = crate::dat::rename_apply::read_journal(&path).unwrap();
    crate::dat::rename_apply::reconcile_recovery(&mut settled, &journal).unwrap();
    // Played since: a new save beside the game, under its new name.
    std::fs::write(folder.join("B (USA).srm"), b"b played since").unwrap();
    let (said, held) =
        super::game_rename::undo_rename_by_id_with_held(&journal, &id, &AtomicBool::new(false));
    let said = format!("{said:?} held {held:?}");
    assert_eq!(
        std::fs::read(folder.join("b.srm")).ok().as_deref(),
        Some(&b"b before"[..]),
        "the old save is kept: {said}"
    );
    // The game stays with its new save under the new name, and why is said.
    assert_eq!(
        std::fs::read(folder.join("B (USA).srm")).ok().as_deref(),
        Some(&b"b played since"[..]),
        "the new save is kept: {said}"
    );
    assert!(
        folder.join("B (USA).sfc").exists(),
        "b keeps its new name beside it: {said}"
    );
    assert!(
        said.contains("B (USA).sfc"),
        "the kept game is named: {said}"
    );
    // The games without a save made since are back.
    assert!(
        folder.join("a.sfc").exists() && folder.join("c.sfc").exists(),
        "{said}"
    );
    assert!(
        !said.contains("every name, save and sheet is back"),
        "Undo must say a save was kept apart, not that everything is back: {said}"
    );
}

fn b_save_changes_under_the_run(source: &Path) {
    if source.file_name().is_some_and(|n| n == "b.srm") {
        // RetroArch or a sync program wrote it after the preview check.
        std::fs::write(source, b"b before, written again").unwrap();
        return;
    }
    crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(
        b_save_changes_under_the_run,
    ));
}

/// Review B1 (2026-12-24): the run stopped because b's save changed under
/// it (its entry failed, nothing moved), then the game was played under its
/// new name. That new save is a save made since, never the run's own: Undo
/// keeps it with its game, names the game, and never says everything is back.
#[test]
fn a_save_made_after_a_failed_save_rename_is_kept_by_undo() {
    let mut lib = Lib::new();
    let names = ["a", "b", "c"];
    let games: Vec<PathBuf> = names
        .iter()
        .map(|n| lib.game("snes", &format!("{n}.sfc"), "snes"))
        .collect();
    let folder = lib.root.join("snes");
    std::fs::write(folder.join("b.srm"), b"b before").unwrap();
    let locations = RetroArchSaveLocations::default();
    let renames: Vec<(PathBuf, String)> = games
        .iter()
        .zip(names)
        .map(|(g, n)| (g.clone(), format!("{} (USA).sfc", n.to_uppercase())))
        .collect();
    let pairs: Vec<(&Path, &str)> = renames
        .iter()
        .map(|(g, n)| (g.as_path(), n.as_str()))
        .collect();
    let mut plan = lib.plan(OrganisationMode::RenameInPlace, &pairs);
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &locations), 0);
    let approved = approved_suggested(&plan);
    let extra = bulk_save_entries(&lib.db, &plan, &approved, &locations).unwrap();
    prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
    let mut transaction = build_organisation_transaction(&plan, &approved, 1).unwrap();
    let mut all = approved.clone();
    transaction.entries.extend(extra.entries);
    all.extend(extra.approved);
    let journal = lib.journal();
    let id = transaction.transaction_id.clone();
    crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(
        b_save_changes_under_the_run,
    ));
    let _ = apply_organisation_transaction(
        &mut transaction,
        &all,
        1,
        crate::safe_read::TrustedRoots::from_paths([lib.root.clone()]),
        &journal,
        &AtomicBool::new(false),
        OrganisationMode::RenameInPlace,
        &lib.root,
        &lib.db,
    );
    crate::dat::rename_apply::executor::set_test_before_rename_hook(None);
    let path = crate::dat::rename_apply::journal_path(&journal, &id).unwrap();
    let recorded = crate::dat::rename_apply::read_journal(&path).unwrap();
    let save = recorded
        .entries
        .iter()
        .find(|e| e.source_path.ends_with("b.srm"))
        .unwrap();
    assert_eq!(
        save.state,
        crate::dat::rename_apply::model::EntryState::ApplyFailed,
        "{:?}",
        recorded
            .entries
            .iter()
            .map(|e| (&e.source_path, e.state))
            .collect::<Vec<_>>()
    );
    assert!(folder.join("B (USA).sfc").exists(), "b was renamed");
    assert!(folder.join("b.srm").exists(), "its save was not");
    std::fs::write(folder.join("B (USA).srm"), b"b played since").unwrap();
    let (said, held) =
        super::game_rename::undo_rename_by_id_with_held(&journal, &id, &AtomicBool::new(false));
    let said = format!("{said:?} held {held:?}");
    assert_eq!(
        std::fs::read(folder.join("b.srm")).ok().as_deref(),
        Some(&b"b before, written again"[..]),
        "the old save is kept: {said}"
    );
    assert_eq!(
        std::fs::read(folder.join("B (USA).srm")).ok().as_deref(),
        Some(&b"b played since"[..]),
        "the new save is kept: {said}"
    );
    assert!(
        folder.join("B (USA).sfc").exists(),
        "b stays beside it: {said}"
    );
    assert!(
        said.contains("B (USA).sfc"),
        "the kept game is named: {said}"
    );
    assert!(folder.join("a.sfc").exists(), "a is back: {said}");
    assert!(
        !said.contains("every name, save and sheet is back"),
        "never claims everything is back: {said}"
    );
}

fn crash_at_d_save(source: &Path) {
    if source.file_name().is_some_and(|n| n == "d.srm") {
        panic!("EmuWiz ended here (test)");
    }
    crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(crash_at_d_save));
}

/// Review B2 (2026-12-24): EmuWiz ended mid-run and the games were played
/// BEFORE any page settled the journal. (a) b's save had already moved and
/// was then changed by playing; (b) d's save had not moved and playing made
/// a new one under the new name. Undo holds only b and d, each named with
/// why and both saves kept; a and c go back; "Partly undone", and Undo of
/// the rest stays possible.
#[test]
fn games_played_before_settling_go_back_with_their_newest_save_or_hold_only_themselves() {
    use crate::dat::rename_apply::model::EntryState;
    let mut lib = Lib::new();
    let names = ["a", "b", "c", "d"];
    let games: Vec<PathBuf> = names
        .iter()
        .map(|n| lib.game("snes", &format!("{n}.sfc"), "snes"))
        .collect();
    let folder = lib.root.join("snes");
    std::fs::write(folder.join("b.srm"), b"b before").unwrap();
    std::fs::write(folder.join("d.srm"), b"d before").unwrap();
    let locations = RetroArchSaveLocations::default();
    let renames: Vec<(PathBuf, String)> = games
        .iter()
        .zip(names)
        .map(|(g, n)| (g.clone(), format!("{} (USA).sfc", n.to_uppercase())))
        .collect();
    let pairs: Vec<(&Path, &str)> = renames
        .iter()
        .map(|(g, n)| (g.as_path(), n.as_str()))
        .collect();
    let mut plan = lib.plan(OrganisationMode::RenameInPlace, &pairs);
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &locations), 0);
    let approved = approved_suggested(&plan);
    let extra = bulk_save_entries(&lib.db, &plan, &approved, &locations).unwrap();
    assert_eq!(extra.entries.len(), 2, "b's and d's saves");
    prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
    let mut transaction = build_organisation_transaction(&plan, &approved, 1).unwrap();
    let mut all = approved.clone();
    transaction.entries.extend(extra.entries);
    all.extend(extra.approved);
    let journal = lib.journal();
    let id = transaction.transaction_id.clone();
    crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(crash_at_d_save));
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        apply_organisation_transaction(
            &mut transaction,
            &all,
            1,
            crate::safe_read::TrustedRoots::from_paths([lib.root.clone()]),
            &journal,
            &AtomicBool::new(false),
            OrganisationMode::RenameInPlace,
            &lib.root,
            &lib.db,
        )
    }));
    crate::dat::rename_apply::executor::set_test_before_rename_hook(None);
    assert!(crashed.is_err(), "the run ended at d's save");
    let path = crate::dat::rename_apply::journal_path(&journal, &id).unwrap();
    // EmuWiz ended between b's save rename and its journal record (the
    // executor records a window of entries as in flight before renaming
    // them): b's save moved, its entry still says in flight.
    let mut recorded = crate::dat::rename_apply::read_journal(&path).unwrap();
    for entry in &mut recorded.entries {
        if entry.source_path.ends_with("b.srm") {
            entry.state = EntryState::Applying;
            entry.applied_at_unix = None;
        }
    }
    crate::dat::rename_apply::journal::write_journal(&journal, &recorded).unwrap();
    let state_of = |name: &str| {
        recorded
            .entries
            .iter()
            .find(|e| e.source_path.ends_with(name))
            .map(|e| e.state)
    };
    assert_eq!(state_of("b.srm"), Some(EntryState::Applying), "in flight");
    assert_eq!(
        state_of("d.srm"),
        Some(EntryState::Applying),
        "in flight, not moved"
    );
    assert!(folder.join("B (USA).srm").exists() && !folder.join("b.srm").exists());
    assert!(folder.join("d.srm").exists() && folder.join("D (USA).sfc").exists());
    // Played before EmuWiz settled anything.
    std::fs::write(folder.join("B (USA).srm"), b"b played since, longer").unwrap();
    std::fs::write(folder.join("D (USA).srm"), b"d played since").unwrap();
    // The played save an hour later: "newer by date" is said only when the
    // dates as shown differ (the old save is left exactly as recorded).
    std::fs::File::options()
        .write(true)
        .open(folder.join("D (USA).srm"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))
        .unwrap();

    let (said, _) =
        super::game_rename::undo_rename_by_id_with_held(&journal, &id, &AtomicBool::new(false));
    // The text alone (never the separate held list) must say it all.
    let said = match said {
        Ok(text) | Err(text) => text,
    };
    assert!(folder.join("a.sfc").exists(), "a is back: {said}");
    assert!(folder.join("c.sfc").exists(), "c is back: {said}");
    // b's save moved with it and was played: settled from where both are,
    // so b goes back with its newest save.
    assert!(folder.join("b.sfc").exists(), "b is back: {said}");
    assert_eq!(
        std::fs::read(folder.join("b.srm")).ok().as_deref(),
        Some(&b"b played since, longer"[..]),
        "with its newest save: {said}"
    );
    assert!(!folder.join("B (USA).srm").exists(), "{said}");
    // d has both saves: held, both named, with their dates.
    assert_eq!(
        std::fs::read(folder.join("d.srm")).ok().as_deref(),
        Some(&b"d before"[..]),
        "d's old save kept: {said}"
    );
    assert_eq!(
        std::fs::read(folder.join("D (USA).srm")).ok().as_deref(),
        Some(&b"d played since"[..]),
        "d's new save kept: {said}"
    );
    assert!(
        folder.join("D (USA).sfc").exists(),
        "d stays with it: {said}"
    );
    assert!(said.contains("Partly undone"), "{said}");
    assert!(
        said.contains("D (USA).sfc") && said.contains("d.srm") && said.contains("D (USA).srm"),
        "{said}"
    );
    assert!(
        said.contains("the newer one by date is D (USA).srm"),
        "{said}"
    );
    assert!(!said.contains("not reached yet"), "{said}");
    assert!(
        !said.contains("every name, save and sheet is back"),
        "{said}"
    );

    // Undo again with nothing changed: the games already back stay, d is
    // named again, nothing is overwritten.
    let (second, _) =
        super::game_rename::undo_rename_by_id_with_held(&journal, &id, &AtomicBool::new(false));
    let second = match second {
        Ok(text) | Err(text) => text,
    };
    assert!(
        folder.join("a.sfc").exists() && folder.join("b.sfc").exists(),
        "{second}"
    );
    assert!(second.contains("D (USA).sfc"), "{second}");
    assert_eq!(
        std::fs::read(folder.join("D (USA).srm")).ok().as_deref(),
        Some(&b"d played since"[..])
    );

    // What the text asks: the save not wanted moved aside; Try Undo again.
    std::fs::rename(folder.join("D (USA).srm"), lib.root.join("kept-d.srm")).unwrap();
    let (again, _) =
        super::game_rename::undo_rename_by_id_with_held(&journal, &id, &AtomicBool::new(false));
    assert!(folder.join("d.sfc").exists(), "d goes back now: {again:?}");
    assert_eq!(
        std::fs::read(folder.join("d.srm")).ok().as_deref(),
        Some(&b"d before"[..])
    );
    assert_eq!(
        std::fs::read(lib.root.join("kept-d.srm")).ok().as_deref(),
        Some(&b"d played since"[..])
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveSpot {
    Old,
    New,
    Both,
    Neither,
}

/// Every file's content under `dirs`, counted: Undo only renames, so this
/// must never change (nothing overwritten, nothing lost).
fn contents(dirs: &[&Path]) -> std::collections::BTreeMap<Vec<u8>, usize> {
    let mut found = std::collections::BTreeMap::new();
    for dir in dirs {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_file()) {
                *found
                    .entry(std::fs::read(entry.path()).unwrap())
                    .or_insert(0) += 1;
            }
        }
    }
    found
}

/// A new file (new inode) with `bytes` at `path`, as a save program writes.
fn replace(path: &Path, bytes: &[u8]) {
    let fresh = path.with_extension("writing");
    std::fs::write(&fresh, bytes).unwrap();
    std::fs::rename(&fresh, path).unwrap();
}

/// One row of the table: game b (and with `many` also a and c) renamed with
/// b's save; then EmuWiz ended with b's game and save in flight in
/// `rolling_back` direction (an Undo killed part-way) or not (the rename
/// killed part-way), b's game at its old or new name, its save at `spot`,
/// `changed` by playing. Undo is pressed three times; when b is held, what
/// the text asks is done and Undo pressed once more. Returns what went wrong.
fn played_save_row(
    spot: SaveSpot,
    changed: bool,
    rolling_back: bool,
    game_new: bool,
    many: bool,
) -> Result<(), String> {
    use crate::dat::rename_apply::model::{EntryState, TransactionState};
    let mut lib = Lib::new();
    let names: &[&str] = if many { &["a", "b", "c"] } else { &["b"] };
    let games: Vec<PathBuf> = names
        .iter()
        .map(|n| lib.game("snes", &format!("{n}.sfc"), "snes"))
        .collect();
    let folder = lib.root.join("snes");
    let aside = lib.root.join("aside");
    std::fs::create_dir_all(&aside).unwrap();
    std::fs::write(folder.join("b.srm"), b"b save").unwrap();
    let locations = RetroArchSaveLocations::default();
    let renames: Vec<(PathBuf, String)> = games
        .iter()
        .zip(names)
        .map(|(g, n)| (g.clone(), format!("{} (USA).sfc", n.to_uppercase())))
        .collect();
    let pairs: Vec<(&Path, &str)> = renames
        .iter()
        .map(|(g, n)| (g.as_path(), n.as_str()))
        .collect();
    let mut plan = lib.plan(OrganisationMode::RenameInPlace, &pairs);
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &locations), 0);
    let approved = approved_suggested(&plan);
    let extra = bulk_save_entries(&lib.db, &plan, &approved, &locations).unwrap();
    prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
    let mut transaction = build_organisation_transaction(&plan, &approved, 1).unwrap();
    let mut all = approved.clone();
    transaction.entries.extend(extra.entries);
    all.extend(extra.approved);
    let journal = lib.journal();
    let id = transaction.transaction_id.clone();
    apply_organisation_transaction(
        &mut transaction,
        &all,
        1,
        crate::safe_read::TrustedRoots::from_paths([lib.root.clone()]),
        &journal,
        &AtomicBool::new(false),
        OrganisationMode::RenameInPlace,
        &lib.root,
        &lib.db,
    )
    .map_err(|e| format!("apply: {e:?}"))?;
    let (old_game, new_game) = (folder.join("b.sfc"), folder.join("B (USA).sfc"));
    let (old_save, new_save) = (folder.join("b.srm"), folder.join("B (USA).srm"));
    if !new_game.exists() || !new_save.exists() {
        return Err("b and its save were not renamed".into());
    }
    // Where EmuWiz ended, and what playing did since.
    if !game_new {
        std::fs::rename(&new_game, &old_game).unwrap();
    }
    let played: &[u8] = if changed { b"b played" } else { b"b save" };
    match spot {
        SaveSpot::New => {
            if changed {
                replace(&new_save, played);
            }
        }
        SaveSpot::Old => {
            std::fs::rename(&new_save, &old_save).unwrap();
            if changed {
                replace(&old_save, played);
            }
        }
        SaveSpot::Both => {
            std::fs::rename(&new_save, &old_save).unwrap();
            if changed {
                replace(&old_save, played);
            }
            replace(&new_save, b"b newer");
        }
        SaveSpot::Neither => {
            std::fs::rename(&new_save, aside.join("b.srm")).unwrap();
            if changed {
                replace(&aside.join("b.srm"), played);
            }
        }
    }
    let path = crate::dat::rename_apply::journal_path(&journal, &id).unwrap();
    let mut recorded = crate::dat::rename_apply::read_journal(&path).unwrap();
    let flight = if rolling_back {
        EntryState::RollingBack
    } else {
        EntryState::Applying
    };
    for entry in &mut recorded.entries {
        if entry.source_path == games[names.iter().position(|n| *n == "b").unwrap()]
            || entry.source_path.ends_with("b.srm")
        {
            entry.state = flight;
        }
    }
    recorded.state = if rolling_back {
        TransactionState::RollingBack
    } else {
        TransactionState::Applying
    };
    crate::dat::rename_apply::journal::write_journal(&journal, &recorded).unwrap();

    let census = || contents(&[&folder, &aside]);
    let before = census();
    let back = |text: &str| -> Result<(), String> {
        if !old_game.exists() || new_game.exists() {
            return Err(format!("b not back: {text}"));
        }
        if !old_save.exists() || new_save.exists() {
            return Err(format!("b's save not back with it: {text}"));
        }
        Ok(())
    };
    let settles = match spot {
        SaveSpot::New | SaveSpot::Old => !changed || ((spot == SaveSpot::New) == game_new),
        SaveSpot::Both | SaveSpot::Neither => false,
    };
    let undo = |round: usize| -> Result<String, String> {
        let (said, _) =
            super::game_rename::undo_rename_by_id_with_held(&journal, &id, &AtomicBool::new(false));
        let text = match said {
            Ok(text) | Err(text) => text,
        };
        if census() != before {
            return Err(format!(
                "undo {round}: a file's content was lost or overwritten: {text}"
            ));
        }
        for wrong in ["0 file(s)", "not reached yet"] {
            if text.contains(wrong) {
                return Err(format!("undo {round}: says {wrong:?}: {text}"));
            }
        }
        let now = crate::dat::rename_apply::read_journal(&path).unwrap();
        if now.state == TransactionState::RolledBack
            && now
                .entries
                .iter()
                .any(|e| matches!(e.state, EntryState::Applying | EntryState::RollingBack))
        {
            return Err(format!(
                "undo {round}: recorded as put back with an entry in flight"
            ));
        }
        if many && !(folder.join("a.sfc").exists() && folder.join("c.sfc").exists()) {
            return Err(format!("undo {round}: a and c not back: {text}"));
        }
        Ok(text)
    };
    let first = undo(1)?;
    if settles {
        back(&first)?;
        if std::fs::read(&old_save).unwrap() != played {
            return Err(format!("b's newest save is not the one beside it: {first}"));
        }
        undo(2)?;
        back("after a second Undo")?;
        return Ok(());
    }
    for (round, text) in [(1, first), (2, undo(2)?), (3, undo(3)?)] {
        let head = if many {
            "Partly undone"
        } else {
            "Not undone yet"
        };
        if !text.contains(head) || !text.contains("Try Undo again") {
            return Err(format!("undo {round}: b held without a way on: {text}"));
        }
        let game_now = if game_new { "B (USA).sfc" } else { "b.sfc" };
        if !text.contains(game_now) {
            return Err(format!("undo {round}: the held game is not named: {text}"));
        }
        if spot == SaveSpot::Both && !(text.contains("b.srm") && text.contains("B (USA).srm")) {
            return Err(format!("undo {round}: both saves not named: {text}"));
        }
    }
    // What the text asks: the save beside its game, under the game's name.
    let (keep_at, other) = if game_new {
        (&new_save, &old_save)
    } else {
        (&old_save, &new_save)
    };
    match spot {
        SaveSpot::Both => std::fs::rename(other, aside.join("moved aside.srm")).unwrap(),
        SaveSpot::Neither => std::fs::rename(aside.join("b.srm"), keep_at).unwrap(),
        _ => std::fs::rename(other, keep_at).unwrap(),
    }
    let (said, _) =
        super::game_rename::undo_rename_by_id_with_held(&journal, &id, &AtomicBool::new(false));
    let text = match said {
        Ok(text) | Err(text) => text,
    };
    back(&text)?;
    if census() != before {
        return Err(format!("the last Undo lost or overwrote a file: {text}"));
    }
    Ok(())
}

/// ORACLE (2026-12-24), one table for the rule: an in-flight save is settled
/// from where it and its game are; otherwise only its game is held, named
/// with where everything is, and the advice leads to the end. Every row:
/// end state, text, every file's content kept, Undo pressed repeatedly.
#[test]
fn every_place_a_played_save_can_be_after_an_interruption_ends_without_a_dead_end() {
    let mut failed = Vec::new();
    for spot in [
        SaveSpot::Old,
        SaveSpot::New,
        SaveSpot::Both,
        SaveSpot::Neither,
    ] {
        for changed in [false, true] {
            for rolling_back in [false, true] {
                for game_new in [false, true] {
                    for many in [false, true] {
                        if let Err(why) =
                            played_save_row(spot, changed, rolling_back, game_new, many)
                        {
                            failed.push(format!(
                                "{spot:?} changed={changed} rolling_back={rolling_back} game_new={game_new} many={many}: {why}"
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(
        failed.is_empty(),
        "{} of 64 rows:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// Review D1: a sync program replaced b's save during the rename (its file
/// number freed), so the save entry failed; the game was played and the new
/// save may get the freed number. It is still a save made since: kept with
/// its game, named, never "everything is back".
#[test]
fn a_save_made_after_a_replaced_save_failed_is_never_taken_for_the_runs_own() {
    fn replace_b_save(source: &Path) {
        if source.file_name().is_some_and(|n| n == "b.srm") {
            replace(source, b"b replaced by sync");
            return;
        }
        crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(replace_b_save));
    }
    let mut lib = Lib::new();
    let names = ["a", "b"];
    let games: Vec<PathBuf> = names
        .iter()
        .map(|n| lib.game("snes", &format!("{n}.sfc"), "snes"))
        .collect();
    let folder = lib.root.join("snes");
    std::fs::write(folder.join("b.srm"), b"b before").unwrap();
    let locations = RetroArchSaveLocations::default();
    let renames: Vec<(PathBuf, String)> = games
        .iter()
        .zip(names)
        .map(|(g, n)| (g.clone(), format!("{} (USA).sfc", n.to_uppercase())))
        .collect();
    let pairs: Vec<(&Path, &str)> = renames
        .iter()
        .map(|(g, n)| (g.as_path(), n.as_str()))
        .collect();
    let mut plan = lib.plan(OrganisationMode::RenameInPlace, &pairs);
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &locations), 0);
    let approved = approved_suggested(&plan);
    let extra = bulk_save_entries(&lib.db, &plan, &approved, &locations).unwrap();
    prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
    let mut transaction = build_organisation_transaction(&plan, &approved, 1).unwrap();
    let mut all = approved.clone();
    transaction.entries.extend(extra.entries);
    all.extend(extra.approved);
    let journal = lib.journal();
    let id = transaction.transaction_id.clone();
    crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(replace_b_save));
    let _ = apply_organisation_transaction(
        &mut transaction,
        &all,
        1,
        crate::safe_read::TrustedRoots::from_paths([lib.root.clone()]),
        &journal,
        &AtomicBool::new(false),
        OrganisationMode::RenameInPlace,
        &lib.root,
        &lib.db,
    );
    crate::dat::rename_apply::executor::set_test_before_rename_hook(None);
    assert!(folder.join("B (USA).sfc").exists() && folder.join("b.srm").exists());
    // Played: the new save, possibly on the freed file number.
    std::fs::write(folder.join("B (USA).srm"), b"b played since").unwrap();
    let (said, _) =
        super::game_rename::undo_rename_by_id_with_held(&journal, &id, &AtomicBool::new(false));
    let text = match said {
        Ok(text) | Err(text) => text,
    };
    assert_eq!(
        std::fs::read(folder.join("B (USA).srm")).ok().as_deref(),
        Some(&b"b played since"[..]),
        "{text}"
    );
    assert_eq!(
        std::fs::read(folder.join("b.srm")).ok().as_deref(),
        Some(&b"b replaced by sync"[..]),
        "{text}"
    );
    assert!(
        folder.join("B (USA).sfc").exists(),
        "kept with its newest save: {text}"
    );
    assert!(folder.join("a.sfc").exists(), "{text}");
    assert!(text.contains("B (USA).sfc"), "named: {text}");
    assert!(
        !text.contains("every name, save and sheet is back"),
        "{text}"
    );
}

/// a, b renamed in place, b with its save b.srm; applied in full.
fn applied_pair(
    lib: &mut Lib,
) -> (
    PathBuf,
    String,
    PathBuf,
    crate::dat::rename_apply::RenameTransaction,
) {
    let names = ["a", "b"];
    let games: Vec<PathBuf> = names
        .iter()
        .map(|n| lib.game("snes", &format!("{n}.sfc"), "snes"))
        .collect();
    let folder = lib.root.join("snes");
    std::fs::write(folder.join("b.srm"), b"b save").unwrap();
    let locations = RetroArchSaveLocations::default();
    let renames: Vec<(PathBuf, String)> = games
        .iter()
        .zip(names)
        .map(|(g, n)| (g.clone(), format!("{} (USA).sfc", n.to_uppercase())))
        .collect();
    let pairs: Vec<(&Path, &str)> = renames
        .iter()
        .map(|(g, n)| (g.as_path(), n.as_str()))
        .collect();
    let mut plan = lib.plan(OrganisationMode::RenameInPlace, &pairs);
    assert_eq!(guard_bulk_rename_plan(&lib.db, &mut plan, &locations), 0);
    let approved = approved_suggested(&plan);
    let extra = bulk_save_entries(&lib.db, &plan, &approved, &locations).unwrap();
    prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
    let mut transaction = build_organisation_transaction(&plan, &approved, 1).unwrap();
    let mut all = approved.clone();
    transaction.entries.extend(extra.entries);
    all.extend(extra.approved);
    let journal = lib.journal();
    let id = transaction.transaction_id.clone();
    apply_organisation_transaction(
        &mut transaction,
        &all,
        1,
        crate::safe_read::TrustedRoots::from_paths([lib.root.clone()]),
        &journal,
        &AtomicBool::new(false),
        OrganisationMode::RenameInPlace,
        &lib.root,
        &lib.db,
    )
    .unwrap();
    assert!(folder.join("B (USA).srm").exists());
    (journal, id, folder, transaction)
}

/// Review (2026-12-24) b: the automatic put-back after a failed step holds a
/// copy that differs from the sealed journal (here the journal still says
/// in flight). The journal is verified and taken as it is; the put-back is
/// never refused for the difference.
#[test]
fn a_put_back_with_a_copy_that_differs_from_the_sealed_journal_goes_ahead() {
    use crate::dat::rename_apply::model::TransactionState;
    let mut lib = Lib::new();
    let (journal, id, folder, memory) = applied_pair(&mut lib);
    let path = crate::dat::rename_apply::journal_path(&journal, &id).unwrap();
    let mut on_disk = crate::dat::rename_apply::read_journal(&path).unwrap();
    on_disk.state = TransactionState::Applying;
    crate::dat::rename_apply::journal::write_journal(&journal, &on_disk).unwrap();
    let mut copy = memory.clone();
    assert_ne!(copy, on_disk);
    let done = super::rollback_organisation_transaction(
        &mut copy,
        &journal,
        &AtomicBool::new(false),
        &lib.root,
    )
    .expect("not refused for the difference");
    assert_eq!(
        done.rollback.result,
        crate::dat::rename_apply::RollbackResult::FullyRolledBack
    );
    for name in ["a.sfc", "b.sfc", "b.srm"] {
        assert!(folder.join(name).exists(), "{name} back");
    }
}

/// Review (2026-12-24): a save changed by playing is recorded with its
/// identity of now on the entry that moved it, never on a failed entry with
/// the same new name (Undo would then be refused every time).
#[test]
fn a_played_save_is_recorded_on_the_entry_that_moved_it_not_a_failed_one() {
    use crate::dat::rename_apply::model::EntryState;
    let mut lib = Lib::new();
    let (journal, id, folder, _) = applied_pair(&mut lib);
    let path = crate::dat::rename_apply::journal_path(&journal, &id).unwrap();
    let mut on_disk = crate::dat::rename_apply::read_journal(&path).unwrap();
    let at = on_disk
        .entries
        .iter()
        .position(|e| e.source_path.ends_with("b.srm"))
        .unwrap();
    let mut failed = on_disk.entries[at].clone();
    failed.state = EntryState::ApplyFailed;
    failed.failure_reason = Some("made-up earlier failure".into());
    on_disk.entries.insert(at, failed);
    crate::dat::rename_apply::journal::write_journal(&journal, &on_disk).unwrap();
    // Played since: the save is changed in place.
    std::fs::write(folder.join("B (USA).srm"), b"b save, played longer").unwrap();
    let (said, _) =
        super::game_rename::undo_rename_by_id_with_held(&journal, &id, &AtomicBool::new(false));
    let text = match said {
        Ok(text) | Err(text) => text,
    };
    assert!(folder.join("b.sfc").exists(), "{text}");
    assert_eq!(
        std::fs::read(folder.join("b.srm")).ok().as_deref(),
        Some(&b"b save, played longer"[..]),
        "the newest save went back with its game: {text}"
    );
}

/// Window C (2026-12-24): a game held because the old name of its save is
/// taken was described as "not reached yet". The save is named first with
/// what to put right; the game says it stays with that save.
#[test]
fn a_game_held_with_its_save_says_why_and_names_what_to_put_right_first() {
    let mut lib = Lib::new();
    let (journal, id, folder, _) = applied_pair(&mut lib);
    std::fs::write(folder.join("b.srm"), b"made since under the old name").unwrap();
    let (said, _) =
        super::game_rename::undo_rename_by_id_with_held(&journal, &id, &AtomicBool::new(false));
    let said = match said {
        Ok(text) | Err(text) => text,
    };
    assert!(folder.join("a.sfc").exists(), "{said}");
    assert!(folder.join("B (USA).sfc").exists(), "b held: {said}");
    let path = crate::dat::rename_apply::journal_path(&journal, &id).unwrap();
    let recorded = crate::dat::rename_apply::read_journal(&path).unwrap();
    let text = super::game_rename::files_left_renamed_message(&recorded);
    assert!(!text.contains("not reached yet"), "{text}");
    let save = text.find("B (USA).srm: something else now has its old name");
    let game = text.find("B (USA).sfc: kept where it is so it stays with B (USA).srm");
    assert!(save.is_some() && game.is_some() && save < game, "{text}");
}

/// Review (2026-12-24): two saves with the same date as shown are never
/// called "newer"; the words say they carry the same date.
#[test]
fn two_saves_with_the_same_date_are_not_called_newer() {
    let mut lib = Lib::new();
    let (journal, id, folder, _) = applied_pair(&mut lib);
    let path = crate::dat::rename_apply::journal_path(&journal, &id).unwrap();
    let mut recorded = crate::dat::rename_apply::read_journal(&path).unwrap();
    for entry in &mut recorded.entries {
        if entry.source_path.ends_with("b.srm") || entry.source_path.ends_with("b.sfc") {
            entry.state = crate::dat::rename_apply::model::EntryState::Applying;
        }
    }
    recorded.state = crate::dat::rename_apply::model::TransactionState::Applying;
    crate::dat::rename_apply::journal::write_journal(&journal, &recorded).unwrap();
    std::fs::write(folder.join("b.srm"), b"played under the old name").unwrap();
    let stamp = std::time::SystemTime::now();
    for name in ["b.srm", "B (USA).srm"] {
        std::fs::File::options()
            .write(true)
            .open(folder.join(name))
            .unwrap()
            .set_modified(stamp)
            .unwrap();
    }
    let (said, _) =
        super::game_rename::undo_rename_by_id_with_held(&journal, &id, &AtomicBool::new(false));
    let said = match said {
        Ok(text) | Err(text) => text,
    };
    assert!(said.contains("there twice"), "{said}");
    assert!(!said.contains("newer"), "{said}");
    assert!(said.contains("both carry the same date"), "{said}");
    assert!(!said.contains("save held:"), "{said}");
}

/// Review (2026-12-24): next to a game held for its save, a game that could
/// not go back for another reason is named with why, never only counted.
#[test]
fn a_game_left_for_another_reason_is_named_beside_a_held_save() {
    let mut lib = Lib::new();
    let (journal, id, folder, _) = applied_pair(&mut lib);
    let path = crate::dat::rename_apply::journal_path(&journal, &id).unwrap();
    let mut recorded = crate::dat::rename_apply::read_journal(&path).unwrap();
    for entry in &mut recorded.entries {
        if entry.source_path.ends_with("b.srm") || entry.source_path.ends_with("b.sfc") {
            entry.state = crate::dat::rename_apply::model::EntryState::Applying;
        }
    }
    recorded.state = crate::dat::rename_apply::model::TransactionState::Applying;
    crate::dat::rename_apply::journal::write_journal(&journal, &recorded).unwrap();
    // b: its save under both names (held). a: its old name taken by another file.
    std::fs::write(folder.join("b.srm"), b"played under the old name").unwrap();
    std::fs::write(folder.join("a.sfc"), b"another file under a's old name").unwrap();
    let (said, _) =
        super::game_rename::undo_rename_by_id_with_held(&journal, &id, &AtomicBool::new(false));
    let said = match said {
        Ok(text) | Err(text) => text,
    };
    assert!(said.contains("there twice"), "b held and said: {said}");
    assert!(
        said.contains("a.sfc:") || said.contains("A (USA).sfc:"),
        "a named with why: {said}"
    );
    assert_eq!(
        std::fs::read(folder.join("a.sfc")).ok().as_deref(),
        Some(&b"another file under a's old name"[..]),
        "never overwritten"
    );
}

/// Window C (2026-12-24): Organise Undo's bar stood at "0 of 150" until the
/// whole organisation was back. Each entry is told as it goes back, once, and
/// the Undo itself is unchanged.
#[test]
fn each_entry_put_back_is_told_as_it_goes_for_the_progress_count() {
    let mut lib = Lib::new();
    let (journal, _, folder, mut transaction) = applied_pair(&mut lib);
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = std::sync::Arc::clone(&seen);
    let counting = crate::dat::rename_apply::progress::observe_entries_done(Some(
        std::sync::Arc::new(move |entry| {
            record.lock().unwrap().push(entry.source_path.clone());
        }),
    ));
    let done = super::rollback_organisation_transaction(
        &mut transaction,
        &journal,
        &AtomicBool::new(false),
        &lib.root,
    )
    .unwrap();
    assert_eq!(
        done.rollback.result,
        crate::dat::rename_apply::RollbackResult::FullyRolledBack
    );
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3, "a, b and b's save, each once: {seen:?}");
    for name in ["a.sfc", "b.sfc", "b.srm"] {
        assert!(folder.join(name).exists());
        assert!(
            seen.iter().any(|path| path.ends_with(name)),
            "{name}: {seen:?}"
        );
    }
    drop(counting);
}

/// ORACLE (2026-12-25): the same count while applying. Each entry is told once
/// as it is applied, so Organise's bar moves while files move.
#[test]
fn each_entry_applied_is_told_as_it_goes_for_the_progress_count() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = std::sync::Arc::clone(&seen);
    let counting = crate::dat::rename_apply::progress::observe_entries_done(Some(
        std::sync::Arc::new(move |entry| {
            record.lock().unwrap().push(entry.destination_path.clone());
        }),
    ));
    let mut lib = Lib::new();
    let (_, _, folder, _) = applied_pair(&mut lib);
    drop(counting);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3, "a, b and b's save, each once: {seen:?}");
    for name in ["A (USA).sfc", "B (USA).sfc", "B (USA).srm"] {
        assert!(folder.join(name).exists());
        assert!(
            seen.iter().any(|path| path.ends_with(name)),
            "{name}: {seen:?}"
        );
    }
}

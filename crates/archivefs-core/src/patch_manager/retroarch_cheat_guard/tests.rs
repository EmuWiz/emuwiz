use super::super::cheat_install_plan::{
    CheatDestinationRequest, CheatInstallPreviewRequest, build_cheat_install_preview,
    resolve_cheat_destination, stage_generated_cheat_file,
};
use super::super::cht_document::ChtInstallEntry;
use super::super::shared_preview::PreviewMatchStrength;
use super::super::shared_transaction::{
    SharedApplyConfirmation, SharedApplyStatus, SharedRollbackConfirmation,
    build_shared_transaction_plan, preview_shared_rollback,
};
use super::*;
use std::fs;
use std::path::PathBuf;

const OWN: &str = "cheats = 1\n\ncheat0_desc = \"My own\"\ncheat0_code = \"AAAA\"\n\
                   cheat0_enable = true\n";

/// The Cheats & Mods route on disposable folders.
struct Bench {
    _dir: tempfile::TempDir,
    root: PathBuf,
    file: PathBuf,
}

fn bench(existing: Option<&str>) -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let file = root.join("cheats/Core/Game.cht");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    if let Some(text) = existing {
        fs::write(&file, text).unwrap();
    }
    Bench {
        _dir: dir,
        root,
        file,
    }
}

impl Bench {
    fn plan(&self, name: &str) -> (SharedPreviewReport, SharedTransactionPlan) {
        let cheats = self.root.join("cheats");
        let destination = resolve_cheat_destination(&CheatDestinationRequest {
            profile_cheat_root: cheats.clone(),
            retroarch_core: Some("Core".into()),
            retroarch_core_required: true,
            platform: Some("NES".into()),
            content_basename: Some("Game".into()),
            playlist_name: None,
            catalogue_name: "Game".into(),
        })
        .unwrap();
        assert_eq!(destination.path, self.file);
        let staging = self.root.join(format!("staging-{name}"));
        let staged = stage_generated_cheat_file(
            &staging,
            "Game",
            &[ChtInstallEntry {
                description: name.into(),
                code: "BBBB".into(),
                enabled: false,
                extra_fields: Vec::new(),
            }],
            &[],
        )
        .unwrap();
        let report = build_cheat_install_preview(&CheatInstallPreviewRequest {
            selected_archive: self.root.join("Game.zip"),
            platform: Some("NES".into()),
            verified_identity: "game".into(),
            destination,
            profile_cheat_root: cheats,
            staged,
            match_strength: PreviewMatchStrength::VerifiedExact,
        })
        .unwrap()
        .report;
        let plan = build_shared_transaction_plan(&report, "profile", "test", &staging).unwrap();
        (report, plan)
    }

    fn options(&self, plan: &SharedTransactionPlan, id: &str) -> SharedApplyOptions {
        SharedApplyOptions {
            dry_run: false,
            // Approved in full: approval is not a way round the guard.
            confirmation: Some(SharedApplyConfirmation {
                plan_id: plan.plan_id.clone(),
                general_approved: true,
                replacement_approved: true,
            }),
            operation_id: id.into(),
            timestamp_unix_seconds: 1_700_000_000,
            current_context: plan.context.clone(),
            history_root: self.root.join("shared-cheat-history"),
            backup_root: self.root.join("backups"),
        }
    }

    fn apply(&self, name: &str, idle: Idle<'_>) -> Result<SharedApplyResult, String> {
        let (_, plan) = self.plan(name);
        apply_with(&plan, &self.options(&plan, name), idle)
    }
}

fn closed(_: &Path) -> Result<(), String> {
    Ok(())
}

fn running(_: &Path) -> Result<(), String> {
    Err("RetroArch is running".into())
}

#[test]
fn a_players_own_or_uncertain_cheat_file_is_never_replaced() {
    for text in [
        OWN,
        // Its count is missing, and it is not a cheat file at all.
        "cheat0_desc = \"My own\"\ncheat0_code = \"AAAA\"\n",
        "not a cheat file\n",
        "#include \"other.cht\"\ncheats = 0\n",
    ] {
        let bench = bench(Some(text));
        let (report, _) = bench.plan("offered");
        let history = bench.root.join("shared-cheat-history");
        assert_eq!(
            retroarch_preview_replaceable(&report, &history),
            Err(OWN_CHEATS_KEPT.into()),
            "{text}"
        );
        assert_eq!(bench.apply("new", &closed).unwrap_err(), OWN_CHEATS_KEPT);
        assert_eq!(fs::read_to_string(&bench.file).unwrap(), text);
        assert!(!bench.root.join("backups").exists());
    }
}

#[test]
fn an_empty_start_and_emuwizs_own_unchanged_file_still_install() {
    for start in [None, Some("cheats = 0\n")] {
        let bench = bench(start);
        for name in ["first", "second"] {
            let result = bench.apply(name, &closed).unwrap();
            assert_eq!(result.journal.status, SharedApplyStatus::Success, "{name}");
            assert!(fs::read_to_string(&bench.file).unwrap().contains(name));
        }
        // Once anything else has changed it, it is no longer EmuWiz's alone.
        let changed = fs::read_to_string(&bench.file).unwrap() + "\n";
        fs::write(&bench.file, &changed).unwrap();
        assert_eq!(bench.apply("third", &closed).unwrap_err(), OWN_CHEATS_KEPT);
        assert_eq!(fs::read_to_string(&bench.file).unwrap(), changed);
    }
}

#[test]
fn a_running_retroarch_refuses_both_install_and_undo() {
    let bench = bench(None);
    assert!(
        bench
            .apply("early", &running)
            .unwrap_err()
            .contains("running")
    );
    assert!(!bench.file.exists());
    // It starts between the first check and the write.
    let asked = std::cell::Cell::new(0);
    let starts = |_: &Path| {
        asked.set(asked.get() + 1);
        if asked.get() > 1 {
            running(Path::new("/"))
        } else {
            Ok(())
        }
    };
    assert!(bench.apply("late", &starts).is_err());
    assert!(!bench.file.exists());

    let result = bench.apply("installed", &closed).unwrap();
    let written = fs::read(&bench.file).unwrap();
    let preview = preview_shared_rollback(
        result.journal_path.as_ref().unwrap(),
        &bench.root.join("cheats"),
        &bench.root.join("backups"),
    );
    let options = SharedRollbackOptions {
        confirmation: SharedRollbackConfirmation {
            preview_id: preview.preview_id.clone(),
            approved: true,
        },
        rollback_operation_id: "undo".into(),
        timestamp_unix_seconds: 1_700_000_001,
        history_root: bench.root.join("shared-cheat-history"),
        backup_root: bench.root.join("backups"),
    };
    assert!(rollback_with(&preview, &options, &running).is_err());
    assert_eq!(fs::read(&bench.file).unwrap(), written);
    let undone = rollback_with(&preview, &options, &closed).unwrap();
    assert_eq!(undone.status, SharedApplyStatus::Success);
    assert!(!bench.file.exists());
}

/// The data folder of the bench: the history is below it, as in the program.
fn data(bench: &Bench) -> PathBuf {
    bench.root.clone()
}

/// What `execute_guarded_cheat_apply` does for the older route, and what the
/// page's own write does through `record_tie`.
fn tie(bench: &Bench, game: &Path) {
    record_tie(&data(bench), game, &bench.file).unwrap();
}

#[test]
fn only_a_cheat_file_tied_to_this_games_contents_and_left_unchanged_is_offered() {
    let bench = bench(None);
    let game = bench.root.join("Game.zip");
    fs::write(&game, b"game one").unwrap();
    let data = data(&bench);
    assert_eq!(written_cht_for_game(&game, &data), WrittenCht::None);
    bench.apply("first", &closed).unwrap();
    // The older route records the tie by itself.
    assert_eq!(
        written_cht_for_game(&game, &data),
        WrittenCht::Ours(bench.file.clone())
    );
    assert_eq!(
        written_cht_for_game(&bench.root.join("Other.zip"), &data),
        WrittenCht::None
    );
    // Another file moved to the same path is not this game.
    fs::write(&game, b"game two").unwrap();
    assert!(matches!(
        written_cht_for_game(&game, &data),
        WrittenCht::Unusable { why, .. } if why.contains("not the game file")
    ));
    fs::write(&game, b"game one").unwrap();
    assert!(matches!(
        written_cht_for_game(&game, &data),
        WrittenCht::Ours(_)
    ));
    // Changed outside EmuWiz: the player is asked once, with the names.
    let kept = fs::read_to_string(&bench.file).unwrap();
    fs::write(&bench.file, kept.clone() + "\n").unwrap();
    assert!(matches!(
        written_cht_for_game(&game, &data),
        WrittenCht::Ask(_)
    ));
    fs::write(&bench.file, kept).unwrap();
    assert!(matches!(
        written_cht_for_game(&game, &data),
        WrittenCht::Ours(_)
    ));
}

#[test]
fn a_renamed_game_keeps_its_cheats_and_a_rename_undone_has_them_too() {
    let bench = bench(None);
    let (old, new) = (bench.root.join("Game.zip"), bench.root.join("New Name.zip"));
    fs::write(&old, b"game one").unwrap();
    let data = data(&bench);
    bench.apply("first", &closed).unwrap();
    assert!(matches!(
        written_cht_for_game(&old, &data),
        WrittenCht::Ours(_)
    ));
    let moved = bench.file.with_file_name("New Name.cht");

    // What a rename does: the game and its cheat file, nothing else.
    fs::rename(&old, &new).unwrap();
    fs::rename(&bench.file, &moved).unwrap();
    assert_eq!(
        written_cht_for_game(&new, &data),
        WrittenCht::Ours(moved.clone())
    );
    // Another game under that name is never given these cheats.
    fs::write(&new, b"game two").unwrap();
    assert_eq!(written_cht_for_game(&new, &data), WrittenCht::None);
    fs::write(&new, b"game one").unwrap();

    // A change made under the new name, recorded as every write is.
    let changed = fs::read_to_string(&moved).unwrap() + "\n";
    fs::write(&moved, changed).unwrap();
    assert!(matches!(
        written_cht_for_game(&new, &data),
        WrittenCht::Ask(_)
    ));
    tie_to_current_contents(&new, &data).unwrap();
    assert!(matches!(
        written_cht_for_game(&new, &data),
        WrittenCht::Ours(_)
    ));

    // Undo of the rename.
    fs::rename(&new, &old).unwrap();
    fs::rename(&moved, &bench.file).unwrap();
    assert_eq!(
        written_cht_for_game(&old, &data),
        WrittenCht::Ours(bench.file.clone())
    );
}

#[test]
fn every_emuwiz_write_records_the_new_state_and_the_file_with_the_players_own_cheats_is_judged_as_left()
 {
    // The Cheats & Mods button writes through cht_add, not the shared engine:
    // it records through record_tie after each write (add, switch, Undo).
    let bench = bench(Some(OWN));
    let game = bench.root.join("Game.gb");
    fs::write(&game, b"game one").unwrap();
    let data = data(&bench);
    // The player's own cheat is in the file and nothing of EmuWiz's yet.
    assert!(matches!(
        written_cht_for_game(&game, &data),
        WrittenCht::None
    ));
    // EmuWiz adds a cheat (simulated by rewriting) and records it.
    let added =
        format!("{OWN}\ncheat1_desc = \"Added\"\ncheat1_code = \"CCCC\"\ncheat1_enable = true\n");
    fs::write(&bench.file, &added).unwrap();
    tie(&bench, &game);
    assert_eq!(
        written_cht_for_game(&game, &data),
        WrittenCht::Ours(bench.file.clone())
    );
    // A later switch by EmuWiz records again; the old state is no longer the answer.
    let switched = added.replace("cheat1_enable = true", "cheat1_enable = false");
    fs::write(&bench.file, &switched).unwrap();
    assert!(matches!(
        written_cht_for_game(&game, &data),
        WrittenCht::Ask(_)
    ));
    tie(&bench, &game);
    assert_eq!(
        written_cht_for_game(&game, &data),
        WrittenCht::Ours(bench.file.clone())
    );
}

#[test]
fn a_file_without_a_record_asks_once_and_is_tied_only_after_the_player_agreed() {
    let bench = bench(None);
    let game = bench.root.join("Game.zip");
    fs::write(&game, b"game one").unwrap();
    let data = data(&bench);
    bench.apply("first", &closed).unwrap();
    fs::remove_dir_all(bench.root.join("retroarch-cheat-bindings")).unwrap();
    assert_eq!(
        written_cht_for_game(&game, &data),
        WrittenCht::Ask(bench.file.clone())
    );
    // The history is untouched by the record: older versions read it as before.
    assert!(
        !discover_shared_apply_history(&bench.root.join("shared-cheat-history"))
            .journals
            .is_empty()
    );
    tie_to_current_contents(&game, &data).unwrap();
    assert_eq!(
        written_cht_for_game(&game, &data),
        WrittenCht::Ours(bench.file.clone())
    );
}

#[test]
fn a_different_file_moved_to_the_same_path_never_gets_the_cheats() {
    let bench = bench(None);
    let game = bench.root.join("Game.zip");
    fs::write(&game, b"game one").unwrap();
    let data = data(&bench);
    bench.apply("first", &closed).unwrap();
    let before = fs::metadata(&game).unwrap().modified().unwrap();
    // Same size, same name, the old modification date: only the contents differ.
    fs::remove_file(&game).unwrap();
    fs::write(&game, b"game two").unwrap();
    fs::File::options()
        .write(true)
        .open(&game)
        .unwrap()
        .set_modified(before)
        .unwrap();
    assert!(matches!(
        written_cht_for_game(&game, &data),
        WrittenCht::Unusable { why, .. } if why.contains("not the game file")
    ));
}

#[test]
fn fingerprints_follow_a_link_to_a_file_and_refuse_sheets_and_what_is_not_one_file() {
    let bench = bench(None);
    let real = bench.root.join("real.gb");
    fs::write(&real, b"rom").unwrap();
    let link = bench.root.join("link.gb");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_eq!(game_fingerprint(&link), game_fingerprint(&real));
    assert!(game_fingerprint(&real).is_ok());
    let sheet = bench.root.join("Disc.cue");
    fs::write(&sheet, b"FILE \"a.bin\" BINARY\n").unwrap();
    assert!(game_fingerprint(&sheet).unwrap_err().contains("disc sheet"));
    assert!(
        game_fingerprint(&bench.root)
            .unwrap_err()
            .contains("not a single file")
    );
    assert!(
        game_fingerprint(&bench.root.join("missing.gb"))
            .unwrap_err()
            .contains("cannot be read")
    );
}

/// A switch by an earlier version left a record of the file, not of the game:
/// the cheat is on, so the player is asked instead of nothing being said.
#[test]
fn a_cheat_an_earlier_version_switched_on_is_asked_about() {
    use crate::cheat_finder::cht_add::{ChtPlace, cheats_of, switch};
    let bench = bench(Some(&OWN.replace("= true", "= false")));
    let game = bench.root.join("Game.gg");
    fs::write(&game, b"game one").unwrap();
    let place = |folder: &str| ChtPlace {
        cheat_root: bench.root.join("cheats"),
        folder: folder.into(),
        file_name: "Game.cht".into(),
    };
    let here = place("Core");
    let data = data(&bench);
    assert_eq!(written_cht_for_game(&game, &data), WrittenCht::None);
    let shown = cheats_of(&here).unwrap();
    switch(&here, &shown, shown[0].0, true, &data, &closed).unwrap();
    assert_eq!(
        written_cht_for_game(&game, &data),
        WrittenCht::Ask(bench.file.clone())
    );
    assert_eq!(
        written_cht_for_game(&bench.root.join("Other.gg"), &data),
        WrittenCht::None
    );
    tie_to_current_contents(&game, &data).unwrap();
    assert_eq!(
        written_cht_for_game(&game, &data),
        WrittenCht::Ours(bench.file.clone())
    );
    // The same name in two cores' folders does not say which is meant.
    let other = place("Another Core");
    fs::create_dir_all(other.path().parent().unwrap()).unwrap();
    fs::write(other.path(), OWN).unwrap();
    let shown = cheats_of(&other).unwrap();
    switch(&other, &shown, shown[0].0, false, &data, &closed).unwrap();
    fs::remove_dir_all(data.join("retroarch-cheat-bindings")).unwrap();
    assert_eq!(written_cht_for_game(&game, &data), WrittenCht::None);
}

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
            history_root: self.root.join("history"),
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
        let history = bench.root.join("history");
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
        history_root: bench.root.join("history"),
        backup_root: bench.root.join("backups"),
    };
    assert!(rollback_with(&preview, &options, &running).is_err());
    assert_eq!(fs::read(&bench.file).unwrap(), written);
    let undone = rollback_with(&preview, &options, &closed).unwrap();
    assert_eq!(undone.status, SharedApplyStatus::Success);
    assert!(!bench.file.exists());
}

#[test]
fn only_a_cheat_file_tied_to_this_games_contents_and_left_unchanged_is_offered() {
    let bench = bench(None);
    let game = bench.root.join("Game.zip");
    fs::write(&game, b"game one").unwrap();
    let history = bench.root.join("history");
    assert_eq!(written_cht_for_game(&game, &history), WrittenCht::None);
    bench.apply("first", &closed).unwrap();
    assert_eq!(
        written_cht_for_game(&game, &history),
        WrittenCht::Ours(bench.file.clone())
    );
    // Another game is not this one.
    assert_eq!(
        written_cht_for_game(&bench.root.join("Other.zip"), &history),
        WrittenCht::None
    );
    // Another file moved to the same path, with an older date, is not this game.
    fs::write(&game, b"game two").unwrap();
    assert!(matches!(
        written_cht_for_game(&game, &history),
        WrittenCht::Unusable { why, .. } if why.contains("not the game file")
    ));
    fs::write(&game, b"game one").unwrap();
    assert!(matches!(
        written_cht_for_game(&game, &history),
        WrittenCht::Ours(_)
    ));
    // The player (or RetroArch) changed the cheat file since.
    let kept = fs::read_to_string(&bench.file).unwrap();
    fs::write(&bench.file, kept.clone() + "\n").unwrap();
    assert!(matches!(
        written_cht_for_game(&game, &history),
        WrittenCht::Unusable { why, .. } if why.contains("changed since EmuWiz wrote it")
    ));
    fs::write(&bench.file, kept).unwrap();
    assert!(matches!(
        written_cht_for_game(&game, &history),
        WrittenCht::Ours(_)
    ));
}

#[test]
fn a_file_of_an_earlier_version_is_tied_to_the_game_only_after_the_player_agreed() {
    let bench = bench(None);
    let game = bench.root.join("Game.zip");
    fs::write(&game, b"game one").unwrap();
    let history = bench.root.join("history");
    bench.apply("first", &closed).unwrap();
    // A journal written before the fingerprint existed has no record beside it.
    fs::remove_dir_all(bench.root.join("retroarch-cheat-bindings")).unwrap();
    assert_eq!(
        written_cht_for_game(&game, &history),
        WrittenCht::Earlier(bench.file.clone())
    );
    // The same journal still reads as before: the history holds nothing new.
    assert!(!discover_shared_apply_history(&history).journals.is_empty());
    tie_to_current_contents(&game, &history).unwrap();
    assert_eq!(
        written_cht_for_game(&game, &history),
        WrittenCht::Ours(bench.file.clone())
    );
    // Refused once the file changed.
    fs::remove_dir_all(bench.root.join("retroarch-cheat-bindings")).unwrap();
    fs::write(&bench.file, fs::read_to_string(&bench.file).unwrap() + "\n").unwrap();
    assert!(tie_to_current_contents(&game, &history).is_err());
}

#[test]
fn a_different_file_moved_to_the_same_path_never_gets_the_cheats() {
    let bench = bench(None);
    let game = bench.root.join("Game.zip");
    fs::write(&game, b"game one").unwrap();
    let history = bench.root.join("history");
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
        written_cht_for_game(&game, &history),
        WrittenCht::Unusable { why, .. } if why.contains("not the game file")
    ));
    // A game that cannot be read is never fingerprinted.
    assert!(game_fingerprint(&bench.root.join("missing.gb")).is_none());
    // A game file that is a link to another file is never fingerprinted.
    let link = bench.root.join("Link.gb");
    std::os::unix::fs::symlink(&game, &link).unwrap();
    assert!(game_fingerprint(&link).is_none());
}

use super::*;
use crate::cheat_finder::native_undo::{self, UndoState};
use crate::patch_manager::{
    CheatDestinationRequest, CheatInstallPreviewRequest, PreviewMatchStrength,
    SharedApplyConfirmation, SharedApplyOptions, SharedApplyStatus, build_cheat_install_preview,
    build_shared_transaction_plan, execute_shared_apply, resolve_cheat_destination,
    stage_generated_cheat_file,
};
use std::fs;

const OWN: &str = "cheats = 2\n\ncheat0_desc = \"Mine\"\ncheat0_code = \"AAAA-AAAA\"\n\
                   cheat0_enable = true\n\ncheat1_desc = \"Memory\"\ncheat1_code = \"\"\n\
                   cheat1_enable = false\ncheat1_handler = \"1\"\ncheat1_address = \"16\"\n\
                   cheat1_value = \"9\"\ncheat1_cheat_type = \"1\"\n\
                   cheat1_memory_search_size = \"3\"\n";

struct Bench {
    _dir: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
    place: ChtPlace,
}

fn bench(existing: Option<&str>) -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let place = ChtPlace {
        cheat_root: root.join("cheats"),
        folder: "Core".into(),
        file_name: "Game.cht".into(),
    };
    fs::create_dir_all(place.path().parent().unwrap()).unwrap();
    fs::create_dir(root.join("data")).unwrap();
    if let Some(text) = existing {
        fs::write(place.path(), text).unwrap();
    }
    Bench {
        data: root.join("data"),
        _dir: dir,
        root,
        place,
    }
}

impl Bench {
    fn now(&self) -> String {
        fs::read_to_string(self.place.path()).unwrap()
    }
    fn names(&self) -> Vec<String> {
        let file = read_certain(self.now().as_bytes()).unwrap();
        file.entries
            .iter()
            .map(ChtEntry::effective_description)
            .collect()
    }
    fn add(&self, cheats: &[ChtInstallEntry]) -> String {
        let plan = plan(cheats, &self.place).unwrap();
        apply(&plan, "test", &self.data, &|_| Ok(())).unwrap()
    }
    fn undo(&self, run: &str) {
        let (records, _) = native_undo::records(&self.data);
        let record = records.iter().find(|r| r.run_id == run).unwrap();
        assert_eq!(record.state, UndoState::Available, "{record:?}");
        native_undo::undo(&self.data, run, &|_| Ok(())).unwrap();
    }
    /// As RetroArch leaves the file when the game closes.
    fn play(&self) {
        fs::write(self.place.path(), self.now().replace("\n\n", "\n") + "\n").unwrap();
    }
}

fn cheat(name: &str, code: &str) -> ChtInstallEntry {
    ChtInstallEntry {
        description: name.into(),
        code: code.into(),
        enabled: true,
        extra_fields: Vec::new(),
    }
}

#[test]
fn several_cheats_go_in_beside_the_players_own_and_come_out_after_play() {
    let bench = bench(Some(OWN));
    let wanted = [
        cheat("Lives", "BBBB-BBBB+CCCC-CCCC"),
        cheat("Already mine", "aaaa-aaaa"),
        cheat("mine", "DDDD-DDDD"),
        cheat("Energy", "EEEE-EEEE"),
    ];
    let planned = plan(&wanted, &bench.place).unwrap();
    assert_eq!(planned.added, ["Lives", "Energy"]);
    assert_eq!(planned.there, ["Already mine"]);
    assert_eq!(planned.clash, ["mine"]);
    let first = bench.add(&wanted);
    assert_eq!(bench.names(), ["Mine", "Memory", "Lives", "Energy"]);
    assert!(
        bench
            .now()
            .contains("cheat2_code = \"BBBB-BBBB+CCCC-CCCC\"")
    );
    // A second time, and after a game: only what is new goes in.
    bench.play();
    let second = bench.add(&[cheat("Energy", "EEEE-EEEE"), cheat("Speed", "FFFF-FFFF")]);
    bench.play();
    assert_eq!(
        bench.names(),
        ["Mine", "Memory", "Lives", "Energy", "Speed"]
    );
    bench.undo(&first);
    assert_eq!(bench.names(), ["Mine", "Memory", "Speed"]);
    bench.undo(&second);
    let left = read_certain(bench.now().as_bytes()).unwrap().entries;
    let own = read_certain(OWN.as_bytes()).unwrap().entries;
    assert_eq!(left.len(), own.len());
    for (a, b) in left.iter().zip(&own) {
        assert!(same_cheat(b, a) && a.enabled_by_default == b.enabled_by_default);
    }
}

#[test]
fn nothing_is_written_when_unsure_running_or_there_is_nothing_to_add() {
    for text in ["not a cheat file\n", "cheat0_code = \"A\"\n"] {
        let bench = bench(Some(text));
        assert!(plan(&[cheat("Lives", "BBBB")], &bench.place).is_err());
        assert_eq!(bench.now(), text);
    }
    let bench = bench(Some(OWN));
    let ready = plan(&[cheat("Lives", "BBBB")], &bench.place).unwrap();
    assert!(apply(&ready, "test", &bench.data, &|_| Err("running".into())).is_err());
    let nothing = plan(&[cheat("x", "AAAA-AAAA")], &bench.place).unwrap();
    assert!(apply(&nothing, "test", &bench.data, &|_| Ok(())).is_err());
    assert_eq!(bench.now(), OWN);
    // The file changed after the check.
    bench.play();
    let changed = bench.now();
    assert!(apply(&ready, "test", &bench.data, &|_| Ok(())).is_err());
    assert_eq!(bench.now(), changed);
}

/// The fault of 2026-12-21, made with the writer those versions used: the whole
/// file replaced, then a game played, so its own Undo refuses.
#[test]
fn cheats_an_earlier_version_replaced_come_back_beside_the_new_ones() {
    let bench = bench(Some(OWN));
    let staging = bench.root.join("staging");
    let destination = resolve_cheat_destination(&CheatDestinationRequest {
        profile_cheat_root: bench.place.cheat_root.clone(),
        retroarch_core: Some("Core".into()),
        retroarch_core_required: true,
        platform: Some("NES".into()),
        content_basename: Some("Game".into()),
        playlist_name: None,
        catalogue_name: "Game".into(),
    })
    .unwrap();
    let staged = stage_generated_cheat_file(&staging, "Game", &[cheat("New", "9999")], &[]);
    let report = build_cheat_install_preview(&CheatInstallPreviewRequest {
        selected_archive: bench.root.join("Game.zip"),
        platform: Some("NES".into()),
        verified_identity: "game".into(),
        destination,
        profile_cheat_root: bench.place.cheat_root.clone(),
        staged: staged.unwrap(),
        match_strength: PreviewMatchStrength::VerifiedExact,
    })
    .unwrap()
    .report;
    let old = build_shared_transaction_plan(&report, "profile", "test", &staging).unwrap();
    let result = execute_shared_apply(
        &old,
        &SharedApplyOptions {
            dry_run: false,
            confirmation: Some(SharedApplyConfirmation {
                plan_id: old.plan_id.clone(),
                general_approved: true,
                replacement_approved: true,
            }),
            operation_id: "old-version".into(),
            timestamp_unix_seconds: 7,
            current_context: old.context.clone(),
            history_root: bench.data.join("shared-cheat-history"),
            backup_root: bench.data.join("shared-cheat-backups"),
        },
    );
    assert_eq!(result.journal.status, SharedApplyStatus::Success);
    bench.play();
    assert_eq!(bench.names(), ["New"]);

    let (lost, notes) = lost_cheats(&bench.data);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(lost.len(), 1);
    assert_eq!((lost[0].at, lost[0].cheats.len()), (7, 2));
    assert_eq!(lost[0].place, bench.place);
    assert_eq!(fs::read_to_string(&lost[0].backup).unwrap(), OWN);
    let run = bench.add(&lost[0].cheats);
    assert_eq!(bench.names(), ["New", "Mine", "Memory"]);
    let back = read_certain(bench.now().as_bytes()).unwrap().entries;
    let own = read_certain(OWN.as_bytes()).unwrap().entries;
    assert!(same_cheat(&own[0], &back[1]) && back[1].enabled_by_default);
    assert!(same_cheat(&own[1], &back[2]) && !back[2].enabled_by_default);
    // Nothing is offered twice, and bringing them back can be undone.
    assert!(lost_cheats(&bench.data).0.is_empty());
    bench.play();
    bench.undo(&run);
    assert_eq!(bench.names(), ["New"]);

    // A backup that is not what EmuWiz recorded is never used.
    fs::write(&lost[0].backup, "cheats = 0\n").unwrap();
    let (lost, notes) = lost_cheats(&bench.data);
    assert!(lost.is_empty());
    assert!(notes[0].contains("missing or was altered"), "{notes:?}");
}

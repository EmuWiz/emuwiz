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

    let (lost, notes) = lost_cheats(&bench.data, &|_, _| None);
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
    assert!(lost_cheats(&bench.data, &|_, _| None).0.is_empty());
    bench.play();
    bench.undo(&run);
    assert_eq!(bench.names(), ["New"]);

    // The folder was named after the core's file, and RetroArch reads another:
    // what is in the old file and what it replaced are offered for that one.
    let own = |_: &Path, folder: &str| (folder == "Core").then(|| "Real Core".to_string());
    let (stray, notes) = lost_cheats(&bench.data, &own);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(stray.len(), 2);
    assert!(stray.iter().all(|lost| lost.place.folder == "Real Core"));
    let old = stray.iter().find(|lost| lost.misplaced).unwrap();
    assert_eq!((&old.backup, old.cheats.len()), (&bench.place.path(), 1));
    let before = bench.now();
    assert!(old.now.is_empty());
    // Only while the file is what the player was shown.
    let real = old.place.path();
    fs::create_dir_all(real.parent().unwrap()).unwrap();
    fs::write(&real, OWN).unwrap();
    let why = bring_back(old, &bench.data, &|_| Ok(())).unwrap_err();
    assert!(why.contains("has changed"), "{why}");
    assert_eq!(fs::read_to_string(&real).unwrap(), OWN);
    let (stray, _) = lost_cheats(&bench.data, &own);
    let old = stray.iter().find(|lost| lost.misplaced).unwrap();
    let now: Vec<_> = old.now.iter().map(named).collect();
    assert_eq!(now, ["Mine (on)", "Memory (off)"]);
    let (added, _) = bring_back(old, &bench.data, &|_| Ok(())).unwrap();
    assert_eq!((added.kept, added.added.len()), (2, 1));
    assert!(old.place.path().is_file());
    assert_eq!(bench.now(), before, "the old file stays");
    let (stray, _) = lost_cheats(&bench.data, &own);
    assert!(stray.iter().all(|lost| !lost.misplaced), "offered once");

    // A backup that is not what EmuWiz recorded is never used.
    fs::write(&lost[0].backup, "cheats = 0\n").unwrap();
    let (lost, notes) = lost_cheats(&bench.data, &|_, _| None);
    assert!(lost.is_empty());
    assert!(notes[0].contains("missing or was altered"), "{notes:?}");
}

/// The command line's `--core`: a catalogue goes into the file the core reads
/// for the game's own file, beside the player's cheats, and only for games the
/// core plays.
#[test]
fn a_catalogue_goes_into_the_file_the_chosen_core_reads() {
    use crate::emulator_environment::HostReadOnlyFilesystem;
    use crate::patch_manager::{
        CatalogueGameEvidence, build_cheat_availability_report, load_cheat_catalogue_snapshot,
    };
    let bench = bench(Some(OWN));
    let system = bench
        .root
        .join("catalogue/Nintendo - Super Nintendo Entertainment System");
    fs::create_dir_all(&system).unwrap();
    for name in ["Alpha (USA)", "Beta (USA)"] {
        fs::write(
            system.join(format!("{name}.cht")),
            "cheats = 1\ncheat0_desc = \"Lives\"\ncheat0_code = \"7E0000:FF\"\n",
        )
        .unwrap();
    }
    let game = |archive_id, name: &str| CatalogueGameEvidence {
        archive_id,
        is_present: true,
        display_name: name.into(),
        normalized_name: name.to_lowercase(),
        platform: Some("SNES".into()),
        region: None,
        serial: None,
        executable_crc: None,
    };
    let host = HostReadOnlyFilesystem;
    let snapshot = load_cheat_catalogue_snapshot(&host, "t", &bench.root.join("catalogue"));
    let report = build_cheat_availability_report(
        &host,
        &snapshot,
        &[game(1, "Alpha (USA)"), game(2, "Beta (USA)")],
        None,
        Some(&bench.place.cheat_root),
    );
    assert!(report.entries.iter().all(|entry| entry.staging_candidate));
    // The core does not play game 2.
    let files = |id| (id == 1).then(|| PathBuf::from("/games/Game.zip"));
    let run = |write: Option<Write>| {
        add_for_core(
            &report.entries,
            &files,
            &bench.place.cheat_root,
            "Core",
            write,
        )
    };

    let shown = run(None);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].destination, bench.place.path());
    assert_eq!((shown[0].kept, &shown[0].run_id), (2, &None));
    assert_eq!(bench.now(), OWN, "looking writes nothing");

    let running = run(Some((&bench.data, &|_| Err("RetroArch is running".into()))));
    assert_eq!(running[0].refused.as_deref(), Some("RetroArch is running"));
    assert_eq!(bench.now(), OWN);

    let written = run(Some((&bench.data, &|_| Ok(()))));
    assert_eq!(written[0].added, ["Lives"]);
    assert_eq!(bench.names(), ["Mine", "Memory", "Lives"]);
    bench.play();
    bench.undo(written[0].run_id.as_deref().unwrap());
    assert_eq!(bench.names(), ["Mine", "Memory"]);
}

#[test]
fn a_cheat_is_switched_in_the_players_own_file_and_undone_after_play() {
    let bench = bench(Some(OWN));
    let shown = cheats_of(&bench.place).unwrap();
    let names: Vec<_> = shown.iter().map(|(_, cheat)| named(cheat)).collect();
    assert_eq!(names, ["Mine (on)", "Memory (off)"]);
    let switch =
        |shown: &Numbered, on| switch(&bench.place, shown, 0, on, &bench.data, &|_| Ok(()));
    let run = switch(&shown, false).unwrap();
    assert_eq!(bench.now(), OWN.replace("enable = true", "enable = false"));
    // The page still shows it as on.
    assert!(switch(&shown, true).unwrap_err().contains("has changed"));
    bench.play();
    bench.undo(&run);
    let back: Vec<_> = cheats_of(&bench.place).unwrap();
    assert_eq!(named(&back[0].1), "Mine (on)");
}

/// A file the player wrote: several switches, undone newest first, leave it as
/// it was to the last byte, line ends, notes and spacing included. The older
/// one waits for the newer one and says so.
#[test]
fn several_switches_undone_newest_first_give_back_the_exact_file() {
    let own = "# my notes\r\ncheats = 2\r\n\r\ncheat0_desc = \"Mine\"\r\n\
               cheat0_code = \"AAAA-AAAA\"\r\ncheat0_enable=true\r\n\r\n\
               cheat1_desc = \"Other\"\r\ncheat1_code = \"BBBB-BBBB\"\r\n\
               cheat1_enable   =   \"false\"\r\n";
    let bench = bench(Some(own));
    let switch = |index, on| {
        let shown = cheats_of(&bench.place).unwrap();
        switch(&bench.place, &shown, index, on, &bench.data, &|_| Ok(())).unwrap()
    };
    let (older, newer) = (switch(0, false), switch(1, true));
    let both = bench.now();
    assert_ne!(both, own);
    let why = native_undo::undo(&bench.data, &older, &|_| Ok(())).unwrap_err();
    assert!(why.contains("Undo that one first"), "{why}");
    assert_eq!(bench.now(), both);
    bench.undo(&newer);
    bench.undo(&older);
    assert_eq!(bench.now(), own);
}

#[test]
fn a_cheat_without_an_on_or_off_line_is_left_alone_and_explained() {
    let own = "cheats = 1\ncheat0_desc = \"Mine\"\ncheat0_code = \"AAAA-AAAA\"\n";
    let bench = bench(Some(own));
    let shown = cheats_of(&bench.place).unwrap();
    let why = switch(&bench.place, &shown, 0, true, &bench.data, &|_| Ok(())).unwrap_err();
    assert!(why.contains("does not say whether"), "{why}");
    assert_eq!(bench.now(), own);
}

/// The command line of earlier versions made new files in a folder named after
/// the core's file; those are offered too, and the Cheat Finder's own are not.
#[test]
fn a_file_the_old_command_line_misplaced_is_offered() {
    let bench = bench(None);
    bench.add(&[cheat("New", "9999")]);
    let own = |_: &Path, folder: &str| (folder == "Core").then(|| "Real Core".to_string());
    assert!(lost_cheats(&bench.data, &own).0.is_empty());
    // The same record, as the command line wrote it.
    let runs = history_options(&bench.data).journal_root;
    let journal = fs::read_dir(runs).unwrap().next().unwrap().unwrap().path();
    let text = fs::read_to_string(&journal).unwrap();
    assert!(text.contains(CATALOGUE_SOURCE));
    fs::write(&journal, text.replace(CATALOGUE_SOURCE, "local-catalogue")).unwrap();
    let (lost, notes) = lost_cheats(&bench.data, &own);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(lost.len(), 1);
    assert!(lost[0].misplaced);
    assert_eq!(lost[0].place.folder, "Real Core");
    assert_eq!(lost[0].backup, bench.place.path());
}

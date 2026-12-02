use super::*;
use crate::cheat_finder::cheat_store::{KIND_FREEZE, SavedCheat, Stage};
use crate::cheat_finder::native_export::{GAME_BOY_PROFILE, RetroArchTarget, install, plan};

fn gb(name: &str, address: u32, value: u32) -> SavedCheat {
    SavedCheat {
        id: SavedCheat::new_id().unwrap(),
        name: name.into(),
        stage: Stage::BehaviourVerified,
        evidence: "seen here".into(),
        profile: GAME_BOY_PROFILE.into(),
        region: "RAM 0xc000-0xcfff".into(),
        address,
        ty: "u8".into(),
        value,
        kind: KIND_FREEZE.into(),
        enabled: false,
        core_sha256: "ab".repeat(32),
        saved_at: 1,
        carried: None,
        also_verified: Vec::new(),
        revisions: Vec::new(),
        more: Vec::new(),
    }
}

struct Rig {
    _d: tempfile::TempDir,
    data: PathBuf,
    target: RetroArchTarget,
    dest: PathBuf,
}

fn rig() -> Rig {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("cheats");
    std::fs::create_dir_all(&root).unwrap();
    Rig {
        data: d.path().join("data"),
        dest: root.join("Gambatte/G.cht"),
        target: RetroArchTarget {
            rule: crate::cheat_finder::native_export::rule_for(GAME_BOY_PROFILE).unwrap(),
            cheat_root: root,
            core_file: None,
        },
        _d: d,
    }
}

impl Rig {
    fn export(&self, run: &str, at: u64, cheats: &[SavedCheat]) {
        let p = plan(
            cheats,
            Path::new("/g/G.gb"),
            &self.target,
            Some(&"ab".repeat(32)),
        )
        .unwrap();
        let dir = self.data.join("cheat-exports/retroarch");
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join(format!("G-{run}.cht"));
        std::fs::write(&source, &p.text).unwrap();
        let out = install(
            &p,
            &source,
            &"ef".repeat(32),
            &self.data,
            run,
            at,
            true,
            &|_| Ok(()),
        )
        .unwrap();
        assert!(out.run.entries[0].applied, "{:?}", out.run.entries[0]);
    }
    fn get(&self, run: &str) -> CheatFileRecord {
        let (all, warnings) = records(&self.data);
        assert!(warnings.is_empty(), "{warnings:?}");
        all.into_iter().find(|r| r.run_id == run).unwrap()
    }
    fn undo(&self, run: &str) -> Result<String, String> {
        undo(&self.data, run, &self.target.cheat_root, &|_| Ok(()))
    }
    fn text(&self) -> String {
        std::fs::read_to_string(&self.dest).unwrap()
    }
}

fn time() -> SavedCheat {
    gb("Level time held", 0xcfe1, 2)
}
fn tribe() -> SavedCheat {
    gb("Tribesmen held", 0xc100, 9)
}

#[test]
fn an_export_and_an_update_are_listed_and_undone_newest_first() {
    let r = rig();
    r.export("run-1", 5, &[time()]);
    let first = r.text();
    r.export("run-2", 6, &[time(), tribe()]);
    let (all, _) = records(&r.data);
    assert_eq!(
        all.iter().map(|x| x.run_id.as_str()).collect::<Vec<_>>(),
        ["run-2", "run-1"]
    );
    let update = r.get("run-2");
    assert!(update.update && update.game == "G");
    assert_eq!(update.state, UndoState::Available);
    assert_eq!(update.did, ["\"Tribesmen held\" was added."]);
    // The export is behind the update: that one first.
    let export = r.get("run-1");
    assert!(!export.update);
    assert_eq!(export.did, ["\"Level time held\" was added."]);
    assert_eq!(export.state, UndoState::Refused);
    assert!(export.why[0].contains("Undo that one first"), "{export:?}");
    assert!(r.undo("run-1").unwrap_err().contains("Undo that one first"));

    assert!(r.undo("run-2").unwrap().contains("exactly the file"));
    assert_eq!(r.text(), first);
    assert_eq!(r.get("run-2").state, UndoState::AlreadyUndone);
    assert!(r.undo("run-2").is_err());
    assert_eq!(r.get("run-1").state, UndoState::Available);
    assert!(r.undo("run-1").unwrap().contains("was removed"));
    assert!(!r.dest.exists());
}

#[test]
fn retroarchs_rewrite_is_refused_and_named() {
    let r = rig();
    r.export("run-1", 5, &[time()]);
    let rewritten = include_str!("../native_export/testdata/retroarch-rewrite.cht");
    std::fs::write(&r.dest, rewritten).unwrap();
    let rec = r.get("run-1");
    assert_eq!(rec.state, UndoState::Refused);
    let why = rec.why.join(" ");
    assert!(why.contains("rewrites the file when it closes"), "{why}");
    assert!(why.contains("\"Level time held\" was turned on."), "{why}");
    assert!(r.undo("run-1").is_err());
    assert_eq!(r.text(), rewritten);
    // An update from there is undone back to RetroArch's own file; the
    // export itself stays refused.
    r.export("run-2", 6, &[time(), tribe()]);
    r.undo("run-2").unwrap();
    assert_eq!(r.text(), rewritten);
    assert_eq!(r.get("run-1").state, UndoState::Refused);
}

#[test]
fn a_hand_added_cheat_is_never_discarded() {
    let r = rig();
    r.export("run-1", 5, &[time()]);
    let text = r.text().replace("cheats = 1", "cheats = 2")
        + "cheat1_desc = \"Mine\"\ncheat1_code = \"010ACFE1\"\ncheat1_enable = \"true\"\n";
    std::fs::write(&r.dest, &text).unwrap();
    let why = r.get("run-1").why.join(" ");
    assert!(
        why.contains("outside EmuWiz") && why.contains("\"Mine\" was added."),
        "{why}"
    );
    assert!(r.undo("run-1").unwrap_err().contains("\"Mine\" was added."));
    assert_eq!(r.text(), text);
    // Removed by hand: left removed.
    std::fs::remove_file(&r.dest).unwrap();
    assert_eq!(r.get("run-1").state, UndoState::NothingToUndo);
    assert!(r.undo("run-1").is_err());
    assert!(!r.dest.exists());
}

#[test]
fn another_retroarch_folder_or_a_missing_backup_is_refused() {
    let r = rig();
    r.export("run-1", 5, &[time()]);
    r.export("run-2", 6, &[time(), tribe()]);
    let before = r.text();
    let no = undo(&r.data, "run-2", Path::new("/elsewhere"), &|_| Ok(())).unwrap_err();
    assert!(no.contains("cheat folder is now"), "{no}");
    let dir = r.data.join("cheat-install-backups");
    for f in std::fs::read_dir(&dir).unwrap().flatten() {
        std::fs::write(f.path(), "tampered").unwrap();
    }
    let rec = r.get("run-2");
    assert_eq!(rec.state, UndoState::Refused);
    assert!(rec.why[0].contains("backup"), "{rec:?}");
    assert!(r.undo("run-2").is_err());
    assert_eq!(r.text(), before);
}

/// RetroArch running: nothing is undone, whether it is seen at first or only
/// right before the change; closed again, the same Undo works.
#[test]
fn undo_waits_for_retroarch_to_close() {
    let r = rig();
    r.export("run-1", 5, &[time()]);
    let before = r.text();
    let root = r.target.cheat_root.clone();
    for seen_at in [1, 2] {
        let asked = std::cell::Cell::new(0);
        let no = undo(&r.data, "run-1", &root, &|_| {
            asked.set(asked.get() + 1);
            if asked.get() >= seen_at {
                Err("RetroArch is running".into())
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert_eq!(no, "RetroArch is running");
        assert_eq!(asked.get(), seen_at);
        assert_eq!(r.text(), before);
        assert_eq!(r.get("run-1").state, UndoState::Available);
    }
    // Started only after the change: done, and said.
    let asked = std::cell::Cell::new(0);
    let said = undo(&r.data, "run-1", &root, &|_| {
        asked.set(asked.get() + 1);
        if asked.get() == 3 {
            Err("x".into())
        } else {
            Ok(())
        }
    })
    .unwrap();
    assert!(said.contains("was removed") && said.contains("started meanwhile"));
}

#[test]
fn the_cli_rollback_waits_too_but_only_for_our_records() {
    let r = rig();
    r.export("run-1", 5, &[time()]);
    let no = |_: &Path| Err("running".to_string());
    let journal = r.get("run-1").journal;
    assert!(cli_rollback(&journal, &r.target.cheat_root, &no).is_err());
    let other = r.data.join("other.json");
    let text = std::fs::read_to_string(&journal).unwrap();
    std::fs::write(&other, text.replace(CATALOGUE_SOURCE, "libretro")).unwrap();
    assert!(cli_rollback(&other, &r.target.cheat_root, &no).is_ok());
}

/// The same export again after the file was taken away: both records match
/// the file, and only the newer one is offered.
#[test]
fn identical_files_are_undone_newest_first() {
    let r = rig();
    r.export("run-1", 5, &[time()]);
    std::fs::remove_file(&r.dest).unwrap();
    r.export("run-2", 6, &[time()]);
    assert_eq!(r.get("run-2").state, UndoState::Available);
    let older = r.get("run-1");
    assert_eq!(older.state, UndoState::Refused);
    assert!(older.why[0].contains("Undo that one first"));
    assert!(r.undo("run-1").is_err());
    r.undo("run-2").unwrap();
    assert_eq!(r.get("run-1").state, UndoState::NothingToUndo);
}

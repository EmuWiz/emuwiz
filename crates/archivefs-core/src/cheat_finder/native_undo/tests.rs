use super::*;
use crate::cheat_finder::cheat_store::{KIND_FREEZE, SavedCheat, Stage};
use crate::cheat_finder::native_export::{GAME_BOY_PROFILE, RetroArchTarget, install, plan};

fn gb(name: &str, address: u32, value: u32) -> SavedCheat {
    SavedCheat {
        id: SavedCheat::new_id().unwrap(),
        name: name.into(),
        description: String::new(),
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
            applies_on_load: None,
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

/// The file as RetroArch saves it when a game closes: every field of every
/// cheat, sorted by name, the count last.
fn as_retroarch_saves_it(text: &str) -> String {
    let doc = read_certain(text.as_bytes()).unwrap();
    let mut lines = Vec::new();
    for e in &doc.entries {
        let i = e.index;
        lines.push(format!(
            "cheat{i}_code = \"{}\"",
            e.code.clone().unwrap_or_default()
        ));
        lines.push(format!(
            "cheat{i}_desc = \"{}\"",
            e.description.clone().unwrap()
        ));
        lines.push(format!("cheat{i}_enable = \"{}\"", e.enabled_by_default));
        let mut extra = e.extra_fields.clone();
        for (k, v) in [
            ("handler", "0"),
            ("rumble_type", "0"),
            ("big_endian", "false"),
        ] {
            if extra.iter().all(|(have, _)| have != k) {
                extra.push((k.into(), v.into()));
            }
        }
        lines.extend(extra.iter().map(|(k, v)| format!("cheat{i}_{k} = \"{v}\"")));
    }
    lines.sort();
    lines.push(format!("cheats = \"{}\"", doc.entries.len()));
    lines.join("\n") + "\n"
}

fn names(text: &str) -> Vec<String> {
    let doc = read_certain(text.as_bytes()).unwrap();
    assert_eq!(doc.declared_count, Some(doc.entries.len() as u32));
    doc.entries
        .iter()
        .map(ChtEntry::effective_description)
        .collect()
}

/// RetroArch's own rewrite after a game: Undo still takes our cheat out.
#[test]
fn undo_still_works_after_retroarch_rewrote_the_file() {
    let r = rig();
    r.export("run-1", 5, &[time()]);
    let rewritten = include_str!("../native_export/testdata/retroarch-rewrite.cht");
    std::fs::write(&r.dest, rewritten).unwrap();
    let rec = r.get("run-1");
    assert!(
        rec.state == UndoState::Available && rec.only_added,
        "{rec:?}"
    );
    // An update from there is undone back to RetroArch's own file first.
    r.export("run-2", 6, &[time(), tribe()]);
    assert_eq!(r.get("run-1").state, UndoState::Refused);
    r.undo("run-2").unwrap();
    assert_eq!(r.text(), rewritten);
    let said = r.undo("run-1").unwrap();
    assert!(said.contains("\"Level time held\" was taken out"), "{said}");
    assert!(names(&r.text()).is_empty(), "{}", r.text());
    assert_eq!(r.get("run-1").state, UndoState::AlreadyUndone);
    assert!(r.undo("run-1").is_err());
    // The Undo is in History itself, and undoing it brings the file back.
    let (all, _) = records(&r.data);
    let out = all.iter().find(|x| x.took_out).unwrap();
    assert_eq!(out.did, ["\"Level time held\" was removed."]);
    let run = out.run_id.clone();
    r.undo(&run).unwrap();
    assert_eq!(r.text(), rewritten);
    assert_eq!(r.get("run-1").state, UndoState::Available);
}

/// The player's cheats, their later changes and RetroArch's own settings stay.
#[test]
fn undo_after_playing_keeps_everything_that_is_not_ours() {
    let r = rig();
    let mut own = String::from("# my notes\ncheats = 11\nmine = \"1\"\n");
    for i in 0..11 {
        own += &format!(
            "cheat{i}_desc = \"Own {i}\"\ncheat{i}_code = \"0{i:02}0C0D1+0{i:02}1C0D2\"\ncheat{i}_enable = false\n"
        );
    }
    std::fs::create_dir_all(r.dest.parent().unwrap()).unwrap();
    std::fs::write(&r.dest, &own).unwrap();
    r.export("run-1", 5, &[time()]);
    // They play; RetroArch saves. Then they add one and switch another on.
    let saved = as_retroarch_saves_it(&r.text())
        .replace("cheat3_enable = \"false\"", "cheat3_enable = \"true\"")
        .replace("cheat3_rumble_type = \"0\"", "cheat3_rumble_type = \"4\"")
        .replace("cheats = \"12\"", "cheats = \"13\"")
        + "cheat12_code = \"010ACFE1\"\ncheat12_desc = \"Later\"\ncheat12_enable = \"true\"\n";
    std::fs::write(&r.dest, &saved).unwrap();
    r.undo("run-1").unwrap();
    let after = r.text();
    let mut want: Vec<String> = (0..11).map(|i| format!("Own {i}")).collect();
    want.push("Later".into());
    assert_eq!(names(&after), want);
    // Every line but ours is there, only "Later" moved up by one.
    let expected: String = saved
        .split_inclusive('\n')
        .filter(|l| !l.starts_with("cheat11_"))
        .map(|l| {
            l.replace("cheat12_", "cheat11_")
                .replace("\"13\"", "\"12\"")
        })
        .collect();
    assert_eq!(after, expected);
}

/// Two changes, played after both: each can go on its own, in any order.
#[test]
fn each_added_cheat_can_be_taken_out_after_playing() {
    let r = rig();
    r.export("run-1", 5, &[time()]);
    r.export("run-2", 6, &[time(), tribe()]);
    std::fs::write(&r.dest, as_retroarch_saves_it(&r.text())).unwrap();
    r.undo("run-1").unwrap();
    assert_eq!(names(&r.text()), ["Tribesmen held"]);
    r.undo("run-2").unwrap();
    assert!(names(&r.text()).is_empty());
}

#[test]
fn a_cheat_that_cannot_be_told_for_sure_is_left_alone() {
    let r = rig();
    r.export("run-1", 5, &[time()]);
    let saved = as_retroarch_saves_it(&r.text());
    let twice = saved.replace("cheats = \"1\"", "cheats = \"2\"")
        + &saved
            .lines()
            .filter(|l| l.starts_with("cheat0_"))
            .map(|l| l.replace("cheat0_", "cheat1_") + "\n")
            .collect::<String>();
    let changed = saved.replace("value = \"2\"", "value = \"3\"");
    assert_ne!(changed, saved);
    let renamed = saved.replace("Level time held", "My name");
    let odd = saved.replace("cheats = \"1\"", "cheats = \"4\"");
    for (text, says) in [
        (twice, "more than once"),
        (changed, "was changed since"),
        (renamed, "was changed since"),
        (odd, "cannot be read with certainty"),
    ] {
        std::fs::write(&r.dest, &text).unwrap();
        let rec = r.get("run-1");
        assert_eq!(rec.state, UndoState::Refused);
        assert!(r.undo("run-1").unwrap_err().contains(says), "{rec:?}");
        assert_eq!(r.text(), text);
    }
    // Taken out by the player already: nothing left to undo.
    std::fs::write(&r.dest, "cheats = 0\n\n").unwrap();
    assert_eq!(r.get("run-1").state, UndoState::NothingToUndo);
}

/// The file changes between reading the record and writing: nothing happens.
#[test]
fn a_change_at_the_last_moment_stops_the_undo() {
    let r = rig();
    r.export("run-1", 5, &[time()]);
    let saved = as_retroarch_saves_it(&r.text());
    std::fs::write(&r.dest, &saved).unwrap();
    let asked = std::cell::Cell::new(0);
    let no = undo(&r.data, "run-1", &r.target.cheat_root, &|_| {
        asked.set(asked.get() + 1);
        if asked.get() == 2 {
            std::fs::write(&r.dest, format!("{saved}# new\n")).unwrap();
        }
        Ok(())
    })
    .unwrap_err();
    assert!(no.contains("Nothing was changed"), "{no}");
    assert_eq!(r.text(), format!("{saved}# new\n"));
}

/// An Undo that did not happen, or that RetroArch wrote over, can be done again.
#[test]
fn a_cheat_that_is_still_there_is_never_called_undone() {
    let r = rig();
    r.export("run-1", 5, &[time()]);
    let saved = as_retroarch_saves_it(&r.text());
    // Stopped after its record and before the change: the same file. Then
    // RetroArch's own next save: a slightly different one.
    for back in [
        saved.clone(),
        saved.replace("rumble_type = \"0\"", "rumble_type = \"1\""),
    ] {
        std::fs::write(&r.dest, &saved).unwrap();
        r.undo("run-1").unwrap();
        assert_eq!(r.get("run-1").state, UndoState::AlreadyUndone);
        std::fs::write(&r.dest, &back).unwrap();
        assert_eq!(r.get("run-1").state, UndoState::Available);
        r.undo("run-1").unwrap();
        assert!(names(&r.text()).is_empty());
    }
    // One that was really undone may be the player's own now: it says so.
    std::fs::write(
        &r.dest,
        saved.replace("rumble_type = \"0\"", "rumble_type = \"2\""),
    )
    .unwrap();
    let rec = r.get("run-1");
    assert!(
        rec.back_again && rec.why[0].contains("added it yourself"),
        "{rec:?}"
    );
    r.undo("run-1").unwrap();
    // Added again later: that is the newer change's cheat.
    r.export("run-2", 6, &[time()]);
    assert_eq!(r.get("run-1").state, UndoState::AlreadyUndone);
    std::fs::write(&r.dest, as_retroarch_saves_it(&r.text())).unwrap();
    assert_eq!(r.get("run-1").state, UndoState::AlreadyUndone);
    assert_eq!(r.get("run-2").state, UndoState::Available);
}

/// What the records of an Undo say once the file has moved on.
#[test]
fn a_taken_out_record_explains_itself() {
    let r = rig();
    r.export("run-1", 5, &[time(), tribe()]);
    r.export("run-2", 6, &[time(), tribe(), gb("Third", 0xc200, 1)]);
    std::fs::write(&r.dest, as_retroarch_saves_it(&r.text())).unwrap();
    let last = |r: &Rig| records(&r.data).0.into_iter().find(|x| x.took_out).unwrap();
    r.undo("run-2").unwrap();
    let first = last(&r).run_id;
    r.undo("run-1").unwrap();
    assert!(r.get(&first).why[0].contains("Undo that one first"));
    std::fs::write(&r.dest, "cheats = \"0\"\n# saved\n").unwrap();
    let why = r.get(&first).why.join(" ");
    assert!(
        why.contains("add it again") && !why.contains("outside"),
        "{why}"
    );
}

#[test]
fn a_hand_added_cheat_is_never_discarded() {
    let r = rig();
    r.export("run-1", 5, &[time()]);
    let text = r.text().replace("cheats = 1", "cheats = 2")
        + "cheat1_desc = \"Mine\"\ncheat1_code = \"010ACFE1\"\ncheat1_enable = \"true\"\n";
    std::fs::write(&r.dest, &text).unwrap();
    r.undo("run-1").unwrap();
    assert_eq!(names(&r.text()), ["Mine"]);
    assert!(
        r.text()
            .contains("cheat0_code = \"010ACFE1\"\ncheat0_enable = \"true\"\n")
    );
    // Removed by hand: left removed.
    let r = rig();
    r.export("run-1", 5, &[time()]);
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

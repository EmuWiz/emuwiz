use super::*;

fn key() -> GameKey {
    GameKey {
        sha256: [7; 32],
        crc32: 0x43f7_5371,
        size: 26198,
        basename_hint: "Jet Set Willy.z80".into(),
    }
}

fn cheat(name: &str) -> SavedCheat {
    SavedCheat {
        id: SavedCheat::new_id().unwrap(),
        name: name.into(),
        stage: Stage::BehaviourVerified,
        evidence: "Set 0x85cc to 2, read back 2; you said the game changed".into(),
        profile: "spectrum-48k-fuse".into(),
        region: "RAM".into(),
        address: 0x85cc,
        ty: "u8".into(),
        value: 2,
        kind: "set-once".into(),
        enabled: false,
        core_sha256: "5d07fc75358a76be".into(),
        saved_at: 1,
        carried: None,
        also_verified: Vec::new(),
        revisions: Vec::new(),
        more: Vec::new(),
    }
}

fn names(store: &CheatStore) -> Vec<String> {
    store
        .list(&key())
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect()
}

#[test]
fn a_saved_cheat_is_listed_again_and_its_file_is_checked() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("cheat-workshop");
    let store = CheatStore::open(&root).unwrap();
    assert!(store.list(&key()).unwrap().is_empty());
    store.add(&key(), cheat("Lives")).unwrap();
    store.add(&key(), cheat("Items")).unwrap();
    // A fresh open (another session) reads the same.
    let again = CheatStore::open(&root).unwrap();
    assert_eq!(again.read_only(), None);
    assert_eq!(names(&again), vec!["Lives", "Items"]);
    let listed = again.list(&key()).unwrap();
    assert!(listed.iter().all(|c| !c.enabled), "never enabled by itself");
    // Folders are private; every journal entry is marked done.
    use std::os::unix::fs::PermissionsExt;
    for sub in ["", "games", "journal"] {
        let mode = fs::metadata(root.join(sub)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{sub}");
    }
    let journal: Vec<String> = fs::read_dir(root.join("journal"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(journal.iter().filter(|n| n.ends_with(".json")).count(), 2);
    assert_eq!(journal.iter().filter(|n| n.ends_with("-done")).count(), 2);
}

/// Found live: a Mega Drive cheat (0xFFFE24) was saved, and the next session
/// refused the whole file.
#[test]
fn a_24_bit_cheat_is_read_again_and_only_where_its_machine_may_be_written() {
    for b in core_ram::BINDINGS {
        let span = b.proved_span();
        let at = |address: u64| {
            let mut c = cheat("Clock").to_json();
            c["profile"] = b.profile_id.into();
            c["address"] = address.into();
            SavedCheat::from_json(&c)
        };
        let (first, end) = (u64::from(span.start), span.end);
        for good in [first, end - 1] {
            assert_eq!(u64::from(at(good).unwrap().address), good);
        }
        for bad in [
            first.checked_sub(1),
            Some(end),
            Some(1 << 32),
            Some(u64::MAX),
        ]
        .into_iter()
        .flatten()
        {
            assert!(at(bad).is_err(), "{} {bad:#x}", b.profile_id);
        }
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("cheat-workshop");
        let store = CheatStore::open(&root).unwrap();
        store.add(&key(), at(end - 1).unwrap()).unwrap();
        let again = CheatStore::open(&root).unwrap().list(&key()).unwrap();
        assert_eq!(u64::from(again[0].address), end - 1);
    }
    let mut c = cheat("Lives").to_json();
    c["address"] = 0x1_0000.into();
    assert!(SavedCheat::from_json(&c).is_err(), "a 16-bit machine");
}

#[test]
fn a_changed_file_is_never_used_or_repaired() {
    let d = tempfile::tempdir().unwrap();
    let store = CheatStore::open(d.path()).unwrap();
    store.add(&key(), cheat("Lives")).unwrap();
    let path = store.game_path(&key());
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("\"value\":2", "\"value\":9");
    fs::write(&path, &text).unwrap();
    let e = store.list(&key()).unwrap_err();
    assert!(e.contains("checksum"), "{e}");
    assert!(store.add(&key(), cheat("More")).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), text, "not repaired");
    // Another game's file under this game's name is refused too.
    let mut other = key();
    other.sha256 = [8; 32];
    assert!(parse(&other, render(&key(), &[cheat("x")]).as_bytes()).is_err());
}

#[test]
fn limits_names_and_a_held_lock_are_refused() {
    let d = tempfile::tempdir().unwrap();
    let store = CheatStore::open(d.path()).unwrap();
    for bad in ["", "   ", "a\nb", &"x".repeat(MAX_NAME_BYTES + 1)] {
        assert!(store.add(&key(), cheat(bad)).is_err(), "{bad:?}");
    }
    for i in 0..MAX_CHEATS {
        store.add(&key(), cheat(&format!("c{i}"))).unwrap();
    }
    let e = store.add(&key(), cheat("one more")).unwrap_err();
    assert!(e.contains("64"), "{e}");
    let held = store.lock().unwrap();
    let e = CheatStore::open(d.path()).unwrap_err();
    assert!(e.contains("another EmuWiz window"), "{e}");
    drop(held);
    assert!(CheatStore::open(d.path()).is_ok());
}

/// Writes a journal entry for an update that stopped part way.
fn interrupted(store: &CheatStore, old: Option<&[u8]>, new: &[u8], temp: &str, stem: &str) {
    let target = store.game_path(&key());
    let entry = json!({
        "target": target.file_name().unwrap().to_string_lossy(),
        "temp": temp,
        "old_hash": old.map(sha_hex),
        "old": old.map(|o| String::from_utf8_lossy(o).into_owned()),
        "new_hash": sha_hex(new),
        "new": String::from_utf8_lossy(new),
    });
    fs::write(
        store.root.join("journal").join(format!("{stem}.json")),
        canonical(&entry),
    )
    .unwrap();
}

#[test]
fn recovery_settles_interrupted_updates_and_refuses_the_unexplained() {
    let d = tempfile::tempdir().unwrap();
    let store = CheatStore::open(d.path()).unwrap();
    store.add(&key(), cheat("Lives")).unwrap();
    let path = store.game_path(&key());
    let current = fs::read(&path).unwrap();
    let next = render(&key(), &[cheat("Lives"), cheat("Items")]);
    // 1. Stopped after the rename: the file is the new side -> done.
    interrupted(&store, Some(b"older"), &current, "x.tmp-1", "1-a-add");
    // 2. Stopped before the rename: the file is the old side -> abandoned,
    //    and its named temp file is removed.
    let temp = format!("{}.tmp-2", path.file_name().unwrap().to_string_lossy());
    fs::write(store.root.join("games").join(&temp), next.as_bytes()).unwrap();
    interrupted(&store, Some(&current), next.as_bytes(), &temp, "2-b-add");
    let reopened = CheatStore::open(d.path()).unwrap();
    assert_eq!(reopened.read_only(), None);
    let j = store.root.join("journal");
    assert!(j.join("1-a-add.json-done").exists());
    assert!(j.join("2-b-add.json-abandoned").exists());
    assert!(!store.root.join("games").join(&temp).exists());
    assert_eq!(names(&reopened), vec!["Lives"]);
    // 3. Neither side, and a temp file no entry names: read-only, reported,
    //    nothing removed.
    interrupted(&store, Some(b"a"), b"b", "y.tmp-3", "3-c-add");
    let stray = store.root.join("games").join("z.json.tmp-9");
    fs::write(&stray, b"?").unwrap();
    let ro = CheatStore::open(d.path()).unwrap();
    let why = ro.read_only().unwrap();
    assert!(
        why.contains("neither side") && why.contains("leftover"),
        "{why}"
    );
    assert!(stray.exists());
    assert!(
        ro.add(&key(), cheat("No"))
            .unwrap_err()
            .contains("read-only")
    );
    assert_eq!(names(&ro), vec!["Lives"], "still readable");
}

#[test]
fn a_change_in_one_window_first_settles_an_update_another_left_unfinished() {
    for after_rename in [false, true] {
        let d = tempfile::tempdir().unwrap();
        let other = CheatStore::open(d.path()).unwrap();
        other.add(&key(), cheat("Lives")).unwrap();
        // Both windows are open before either is interrupted.
        let this = CheatStore::open(d.path()).unwrap();
        let path = other.game_path(&key());
        let old = fs::read(&path).unwrap();
        let next = render(&key(), &[cheat("Lives"), cheat("Items")]);
        let temp = format!("{}.tmp-2", path.file_name().unwrap().to_string_lossy());
        let games = other.root.join("games");
        interrupted(&other, Some(&old), next.as_bytes(), &temp, "1-a-add");
        if after_rename {
            fs::write(&path, next.as_bytes()).unwrap();
        } else {
            fs::write(games.join(&temp), next.as_bytes()).unwrap();
        }
        drop(other);
        this.add(&key(), cheat("Score")).unwrap();
        let expected: &[&str] = if after_rename {
            &["Lives", "Items", "Score"]
        } else {
            &["Lives", "Score"]
        };
        assert_eq!(names(&this), expected);
        // The update is settled, so the next window can still save.
        let next_window = CheatStore::open(d.path()).unwrap();
        assert_eq!(next_window.read_only(), None);
        next_window.add(&key(), cheat("Last")).unwrap();
        assert!(!games.join(&temp).exists());
        let marker = if after_rename { "done" } else { "abandoned" };
        let j = next_window.root.join("journal");
        assert!(j.join(format!("1-a-add.json-{marker}")).exists());
    }
    // An update that cannot be explained: this window refuses, and changes
    // nothing, although its own open was clean.
    let d = tempfile::tempdir().unwrap();
    let this = CheatStore::open(d.path()).unwrap();
    this.add(&key(), cheat("Lives")).unwrap();
    let before = fs::read(this.game_path(&key())).unwrap();
    interrupted(&this, Some(b"a"), b"b", "y.json.tmp-3", "3-c-add");
    let journal = || {
        let mut n: Vec<_> = fs::read_dir(this.root.join("journal"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        n.sort();
        n
    };
    let entries = journal();
    let why = this.add(&key(), cheat("No")).unwrap_err();
    assert!(
        why.contains("read-only") && why.contains("neither side"),
        "{why}"
    );
    assert_eq!(fs::read(this.game_path(&key())).unwrap(), before);
    assert_eq!(journal(), entries, "nothing was written");
    assert_eq!(names(&this), ["Lives"], "still readable");
}

#[test]
fn a_linked_folder_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let real = d.path().join("real");
    fs::create_dir(&real).unwrap();
    let link = d.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(
        CheatStore::open(&link)
            .unwrap_err()
            .contains("not a real folder")
    );
}

#[test]
fn the_checksum_is_over_the_canonical_form() {
    let a = json!({"b": 1, "a": {"d": [1, 2], "c": "x"}});
    assert_eq!(canonical(&a), r#"{"a":{"c":"x","d":[1,2]},"b":1}"#);
    let text = render(&key(), &[cheat("Lives")]);
    assert_eq!(parse(&key(), text.as_bytes()).unwrap().len(), 1);
}

#[test]
fn only_a_cheat_seen_to_change_the_game_is_saved() {
    let d = tempfile::tempdir().unwrap();
    let store = CheatStore::open(&d.path().join("cheat-workshop")).unwrap();
    let mut c = cheat("Seven lives");
    c.stage = Stage::WriteTested;
    let err = store.add(&key(), c).unwrap_err();
    assert!(err.contains("saw change the game"), "{err}");
    assert!(store.list(&key()).unwrap().is_empty());
}

#[test]
fn a_freeze_cheat_is_kept_as_one_and_an_unknown_kind_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("cheat-workshop");
    let store = CheatStore::open(&root).unwrap();
    let mut c = cheat("Infinite lives");
    c.kind = KIND_FREEZE.into();
    c.value = 7;
    store.add(&key(), c).unwrap();
    let listed = CheatStore::open(&root).unwrap().list(&key()).unwrap();
    assert_eq!(listed[0].kind, KIND_FREEZE);
    assert_eq!(listed[0].memory_label(), "Holds 0x85cc at 7");
    assert_eq!(cheat("x").memory_label(), "Sets 0x85cc to 2");
    let mut bad = cheat("Other");
    bad.kind = "poke-forever".into();
    assert!(SavedCheat::from_json(&bad.to_json()).is_err());
}

// ---- W5: rename, delete, export, import, verify ----

fn other_key() -> GameKey {
    GameKey {
        sha256: [9; 32],
        ..key()
    }
}

#[test]
fn rename_keeps_identity_stage_and_evidence() {
    let d = tempfile::tempdir().unwrap();
    let store = CheatStore::open(d.path()).unwrap();
    let c = cheat("Lives");
    store.add(&key(), c.clone()).unwrap();
    store.rename(&key(), &c.id, "Infinite lives").unwrap();
    let got = store.list(&key()).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(
        got[0],
        SavedCheat {
            name: "Infinite lives".into(),
            ..c.clone()
        }
    );
    assert!(store.rename(&key(), &c.id, "").is_err());
    assert!(store.rename(&key(), &"0".repeat(32), "X").is_err());
    let j: Vec<_> = fs::read_dir(store.root.join("journal"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(j.iter().any(|n| n.ends_with("-rename.json")), "{j:?}");
    assert!(j.iter().any(|n| n.ends_with("-rename.json-done")), "{j:?}");
}

#[test]
fn delete_is_journaled_and_an_interrupted_delete_recovers() {
    let d = tempfile::tempdir().unwrap();
    let store = CheatStore::open(d.path()).unwrap();
    let (a, b) = (cheat("Lives"), cheat("Items"));
    store.add(&key(), a.clone()).unwrap();
    store.add(&key(), b.clone()).unwrap();
    let path = store.game_path(&key());
    let both = fs::read(&path).unwrap();
    store.delete(&key(), &a.id).unwrap();
    assert_eq!(names(&store), vec!["Items"]);
    assert!(store.delete(&key(), &a.id).is_err(), "already gone");
    // The journal holds the old file, so the delete can be undone by hand.
    let entry = fs::read_dir(store.root.join("journal"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().ends_with("-delete.json"))
        .unwrap();
    let e: Json = serde_json::from_slice(&fs::read(entry).unwrap()).unwrap();
    assert_eq!(e["old_hash"], sha_hex(&both));
    // Stopped after the journal, before the rename: abandoned, cheat kept.
    fs::write(&path, &both).unwrap();
    let gone = render(&key(), std::slice::from_ref(&b));
    interrupted(
        &store,
        Some(&both),
        gone.as_bytes(),
        "d.tmp-1",
        "5-d-delete",
    );
    let r = CheatStore::open(d.path()).unwrap();
    assert_eq!(r.read_only(), None);
    assert!(
        store
            .root
            .join("journal/5-d-delete.json-abandoned")
            .exists()
    );
    assert_eq!(names(&r), vec!["Lives", "Items"]);
    // Stopped after the rename, before "done": done, cheat gone.
    fs::write(&path, gone.as_bytes()).unwrap();
    interrupted(
        &store,
        Some(&both),
        gone.as_bytes(),
        "d.tmp-2",
        "6-d-delete",
    );
    let r = CheatStore::open(d.path()).unwrap();
    assert_eq!(r.read_only(), None);
    assert!(store.root.join("journal/6-d-delete.json-done").exists());
    assert_eq!(names(&r), vec!["Items"]);
}

#[test]
fn export_then_import_gives_unverified_never_enabled_candidates() {
    let d = tempfile::tempdir().unwrap();
    let home = CheatStore::open(&d.path().join("home")).unwrap();
    let mut freeze = cheat("Infinite lives");
    freeze.kind = KIND_FREEZE.into();
    home.add(&key(), cheat("Lives")).unwrap();
    home.add(&key(), freeze.clone()).unwrap();
    let (all, n) = home.export(&key(), &[]).unwrap();
    assert_eq!(n, 2);
    let (one, n) = home
        .export(&key(), std::slice::from_ref(&freeze.id))
        .unwrap();
    assert_eq!(n, 1);
    let file = d.path().join("cheats.json");
    write_export_file(&file, all.as_bytes()).unwrap();
    assert!(
        write_export_file(&file, one.as_bytes())
            .unwrap_err()
            .contains("already exists"),
        "never replaced"
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), all);
    // Into another store for the same game.
    let away = CheatStore::open(&d.path().join("away")).unwrap();
    let r = away
        .import(&key(), &read_import_file(&file).unwrap())
        .unwrap();
    assert_eq!(r.added, vec!["Lives", "Infinite lives"]);
    let got = away.list(&key()).unwrap();
    for c in &got {
        assert_eq!(c.stage, Stage::Imported);
        assert!(!c.enabled);
        assert_eq!(c.stage_words(), "imported, not verified here");
        assert!(c.carried.as_deref().unwrap().starts_with("stage 3: "));
        assert_eq!(c.evidence, "Imported from a file; not verified here.");
    }
    assert_eq!(got[1].kind, KIND_FREEZE);
    // The same file again: skipped, nothing changes.
    let before = fs::read(away.game_path(&key())).unwrap();
    let r = away.import(&key(), all.as_bytes()).unwrap();
    assert_eq!(r.skipped.len(), 2);
    assert!(r.added.is_empty() && r.refused.is_empty());
    assert_eq!(fs::read(away.game_path(&key())).unwrap(), before);
    // Verified here: stage 3 with this session's evidence; the claim stays.
    away.verify(&key(), &got[1].id, "tried here; yes").unwrap();
    let v = &away.list(&key()).unwrap()[1];
    assert_eq!(v.stage, Stage::BehaviourVerified);
    assert_eq!(v.evidence, "tried here; yes");
    assert_eq!(v.carried, got[1].carried);
    assert!(
        away.verify(&key(), &got[1].id, "again").is_err(),
        "only stage 1"
    );
    assert!(away.verify(&key(), &got[0].id, "").is_ok());
    // Re-importing after verification is still "already here".
    let r = away.import(&key(), all.as_bytes()).unwrap();
    assert_eq!(r.skipped.len(), 2, "{r:?}");
}

#[test]
fn import_refuses_other_games_conflicts_damage_and_bad_fields() {
    let d = tempfile::tempdir().unwrap();
    let home = CheatStore::open(&d.path().join("home")).unwrap();
    let c = cheat("Lives");
    home.add(&key(), c.clone()).unwrap();
    let (text, _) = home.export(&key(), &[]).unwrap();
    let away = CheatStore::open(&d.path().join("away")).unwrap();
    // Another game: refused whole, nothing stored.
    let e = away.import(&other_key(), text.as_bytes()).unwrap_err();
    assert!(e.contains("another game"), "{e}");
    assert!(!away.game_path(&other_key()).exists());
    // Damaged: checksum.
    let bad = text.replace("\"value\":2", "\"value\":3");
    assert!(
        away.import(&key(), bad.as_bytes())
            .unwrap_err()
            .contains("checksum")
    );
    // The store's own game file is not an export.
    let own = fs::read(home.game_path(&key())).unwrap();
    assert!(
        away.import(&key(), &own)
            .unwrap_err()
            .contains("not an EmuWiz cheat export")
    );
    // Oversized.
    let big = vec![b' '; MAX_FILE_BYTES as usize + 1];
    assert!(away.import(&key(), &big).unwrap_err().contains("larger"));
    let bigf = d.path().join("big.json");
    fs::write(&bigf, &big).unwrap();
    assert!(read_import_file(&bigf).unwrap_err().contains("larger"));
    // A link is not read.
    let link = d.path().join("link.json");
    std::os::unix::fs::symlink(&bigf, &link).unwrap();
    assert!(read_import_file(&link).is_err());
    // Fields out of range, with a valid checksum: refused.
    let resign = |mut v: Json| {
        v.as_object_mut().unwrap().remove("checksum");
        let sum = sha_hex(canonical(&v).as_bytes());
        v["checksum"] = json!(sum);
        canonical(&v)
    };
    let mut v: Json = serde_json::from_str(&text).unwrap();
    v["cheats"][0]["value"] = json!(300);
    assert!(
        away.import(&key(), resign(v).as_bytes())
            .unwrap_err()
            .contains("does not fit")
    );
    let mut v: Json = serde_json::from_str(&text).unwrap();
    v["cheats"][0]["stage"] = json!(9);
    assert!(away.import(&key(), resign(v).as_bytes()).is_err());
    // A ROM address: refused for that cheat, reported, nothing stored.
    let mut v: Json = serde_json::from_str(&text).unwrap();
    v["cheats"][0]["address"] = json!(0x1000);
    let r = away.import(&key(), resign(v).as_bytes()).unwrap();
    assert!(r.added.is_empty());
    assert!(r.refused[0].1.contains("may be changed"), "{r:?}");
    assert!(!away.game_path(&key()).exists());
    // Same id, different content: refused, never overwritten.
    away.import(&key(), text.as_bytes()).unwrap();
    let before = fs::read(away.game_path(&key())).unwrap();
    let mut v: Json = serde_json::from_str(&text).unwrap();
    v["cheats"][0]["value"] = json!(7);
    let r = away.import(&key(), resign(v).as_bytes()).unwrap();
    assert!(r.refused[0].1.contains("same id"), "{r:?}");
    assert_eq!(fs::read(away.game_path(&key())).unwrap(), before);
    // Another machine profile: refused for that cheat.
    let mut v: Json = serde_json::from_str(&text).unwrap();
    v["cheats"][0]["profile"] = json!("game-boy-mgba");
    v["cheats"][0]["id"] = json!("ab".repeat(16));
    let r = away.import(&key(), resign(v).as_bytes()).unwrap();
    assert!(r.refused[0].1.contains("cannot be changed here"), "{r:?}");
    // W7: a Game Boy cheat is a single byte in fixed WRAM; two bytes are refused.
    let mut v: Json = serde_json::from_str(&text).unwrap();
    v["cheats"][0]["profile"] = json!("game-boy-gambatte");
    v["cheats"][0]["id"] = json!("ac".repeat(16));
    v["cheats"][0]["address"] = json!(0xc000);
    v["cheats"][0]["type"] = json!("u16le");
    let r = away.import(&key(), resign(v).as_bytes()).unwrap();
    assert!(r.refused[0].1.contains("single bytes only"), "{r:?}");
}

#[test]
fn exports_never_go_into_a_library_folder_even_through_a_link() {
    let d = tempfile::tempdir().unwrap();
    let lib = d.path().join("library/Spectrum");
    let out = d.path().join("data/cheat-exports");
    fs::create_dir_all(&lib).unwrap();
    fs::create_dir_all(&out).unwrap();
    fs::create_dir_all(lib.join("sub")).unwrap();
    let protected = vec![d.path().join("library")];
    // A file name alone: the dedicated folder.
    let p = export_destination(Path::new("jsw.json"), &out, &protected).unwrap();
    assert_eq!(p, fs::canonicalize(&out).unwrap().join("jsw.json"));
    // Inside a library folder, at any depth: refused.
    for bad in [
        lib.join("jsw.json"),
        lib.join("sub/jsw.json"),
        d.path().join("library/x.json"),
    ] {
        let e = export_destination(&bad, &out, &protected).unwrap_err();
        assert!(e.contains("game library"), "{e}");
    }
    // A link (alias) to a library folder, and a path through one: refused.
    let alias = d.path().join("alias");
    std::os::unix::fs::symlink(&lib, &alias).unwrap();
    assert!(export_destination(&alias.join("a.json"), &out, &protected).is_err());
    assert!(export_destination(&alias.join("sub/a.json"), &out, &protected).is_err());
    let dotted = d.path().join("data/../library/Spectrum/a.json");
    assert!(export_destination(&dotted, &out, &protected).is_err());
    // The library root reached through a link is protected too.
    let lib_link = d.path().join("lib-link");
    std::os::unix::fs::symlink(d.path().join("library"), &lib_link).unwrap();
    assert!(export_destination(&lib.join("b.json"), &out, &[lib_link]).is_err());
    // Another safe folder is allowed; a missing folder or no file name is not.
    let safe = d.path().join("elsewhere");
    fs::create_dir_all(&safe).unwrap();
    assert!(export_destination(&safe.join("c.json"), &out, &protected).is_ok());
    assert!(export_destination(&safe.join("none/c.json"), &out, &protected).is_err());
    assert!(export_destination(&safe.join(".."), &out, &protected).is_err());
    // The existing protection stays: never replaces a file or a link.
    let f = export_destination(&safe.join("c.json"), &out, &protected).unwrap();
    write_export_file(&f, b"one").unwrap();
    assert!(write_export_file(&f, b"two").is_err());
    let l = safe.join("l.json");
    std::os::unix::fs::symlink(lib.join("target.json"), &l).unwrap();
    assert!(write_export_file(&l, b"x").is_err());
    assert!(
        !lib.join("target.json").exists(),
        "nothing written through the link"
    );
    assert_eq!(
        fs::read_dir(&lib).unwrap().count(),
        1,
        "only sub/ in the library"
    );
}

#[test]
fn a_library_folder_recorded_only_in_the_database_is_protected() {
    let d = tempfile::tempdir().unwrap();
    let lib = d.path().join("db-only-library");
    let out = d.path().join("data/cheat-exports");
    fs::create_dir_all(lib.join("Spectrum")).unwrap();
    fs::create_dir_all(&out).unwrap();
    let db_path = d.path().join("data/library.sqlite3");
    {
        let mut db = crate::Database::open_or_create(&db_path).unwrap();
        db.register_source_folders(std::slice::from_ref(&lib))
            .unwrap();
    }
    let before = fs::read(&db_path).unwrap();
    // No configuration names it; only the database does.
    let roots = database_library_roots(&db_path).unwrap();
    assert!(roots.contains(&lib), "{roots:?}");
    assert_eq!(fs::read(&db_path).unwrap(), before, "read only");
    let e = export_destination(&lib.join("Spectrum/jsw.json"), &out, &roots).unwrap_err();
    assert!(e.contains("game library"), "{e}");
    // Through a link to it, too.
    let alias = d.path().join("alias");
    std::os::unix::fs::symlink(lib.join("Spectrum"), &alias).unwrap();
    assert!(export_destination(&alias.join("jsw.json"), &out, &roots).is_err());
    assert!(!lib.join("Spectrum/jsw.json").exists());
    // A database that is missing (or unreadable) refuses: never assumed safe.
    let e = database_library_roots(&d.path().join("none.sqlite3")).unwrap_err();
    assert!(e.contains("could not be read"), "{e}");
    let junk = d.path().join("junk.sqlite3");
    fs::write(&junk, b"not a database").unwrap();
    assert!(database_library_roots(&junk).is_err());
}

#[test]
fn a_cheat_is_offered_only_for_its_own_core_or_a_measured_compatible_one() {
    let a = "5d07fc75358a76be".repeat(4);
    let b = "ab".repeat(32);
    let c = "cd".repeat(32);
    // Exact match (hex case does not matter).
    assert!(core_compatible(&a, Some(&a)));
    assert!(core_compatible(&a.to_uppercase(), Some(&a)));
    // Mismatch: another build.
    assert!(!core_compatible(&a, Some(&b)));
    // Missing or malformed on either side: never offered.
    assert!(!core_compatible("", Some(&a)));
    assert!(!core_compatible("5d07fc75358a76be", Some(&a)));
    assert!(!core_compatible(&"zz".repeat(32), Some(&a)));
    assert!(!core_compatible(&a, None));
    assert!(!core_compatible(&a, Some("")));
    // Only builds recorded together as measured compatible.
    let measured: &[&[&str]] = &[&[a.as_str(), b.as_str()]];
    assert!(core_compatible_in(&a, Some(&b), measured));
    assert!(core_compatible_in(&b, Some(&a), measured));
    assert!(!core_compatible_in(&a, Some(&c), measured));
    assert!(!core_compatible_in("", Some(&a), measured));
    assert!(MEASURED_COMPATIBLE_CORES.is_empty(), "none measured yet");
}

#[test]
fn reverify_adds_a_record_for_that_cheat_only_and_keeps_its_identity_and_evidence() {
    let d = tempfile::tempdir().unwrap();
    let store = CheatStore::open(d.path()).unwrap();
    let old = "5d".repeat(32);
    let new = "ab".repeat(32);
    let mut one = cheat("Lives");
    one.core_sha256 = old.clone();
    let mut two = cheat("Other");
    two.core_sha256 = old.clone();
    two.address = 0x85cd;
    for c in [&one, &two] {
        store.add(&key(), (*c).clone()).unwrap();
    }
    // Files without records keep their bytes: the field is absent.
    assert!(
        !one.to_json()
            .as_object()
            .unwrap()
            .contains_key("verified_on_cores")
    );
    let before = store.list(&key()).unwrap();
    assert!(!before[0].verified_for(Some(&new)));
    // Refused: a bad fingerprint. (An imported cheat: below.)
    assert!(store.reverify(&key(), &one.id, "abc", "seen").is_err());
    store
        .reverify(&key(), &one.id, &new.to_uppercase(), "seen on the new core")
        .unwrap();
    let after = store.list(&key()).unwrap();
    // That cheat only.
    assert!(after[0].verified_for(Some(&new)) && after[0].verified_for(Some(&old)));
    assert!(
        !after[1].verified_for(Some(&new)),
        "never blanket compatibility"
    );
    // Identity, stage and evidence unchanged; one record added.
    let mut expect = before[0].clone();
    expect.also_verified = after[0].also_verified.clone();
    assert_eq!(after[0], expect);
    assert_eq!(after[0].core_sha256, old);
    assert_eq!(after[0].also_verified.len(), 1);
    assert_eq!(after[0].also_verified[0].core_sha256, new);
    assert_eq!(after[0].also_verified[0].evidence, "seen on the new core");
    // Not twice for the same core; a third build is another record.
    assert!(store.reverify(&key(), &one.id, &new, "again").is_err());
    store
        .reverify(&key(), &one.id, &"cd".repeat(32), "third")
        .unwrap();
    assert_eq!(store.list(&key()).unwrap()[0].also_verified.len(), 2);
    // Export carries them; an import elsewhere never trusts them, and the
    // same file re-imported here is still recognised.
    let (text, _) = store.export(&key(), &[]).unwrap();
    let e = tempfile::tempdir().unwrap();
    let elsewhere = CheatStore::open(e.path()).unwrap();
    elsewhere.import(&key(), text.as_bytes()).unwrap();
    let got = elsewhere.list(&key()).unwrap();
    assert!(
        got.iter()
            .all(|c| c.also_verified.is_empty() && c.stage == Stage::Imported)
    );
    // Owner 2026-11-28: an imported cheat recorded for another core is
    // verified here the same way: stage 3 with this session's evidence,
    // one record for that cheat and core; the file's claim and recorded
    // core stay; the other imported cheat is untouched.
    let fresh = "ef".repeat(32);
    let claim = got[0].carried.clone();
    assert!(claim.is_some() && !got[0].verified_for(Some(&fresh)));
    elsewhere
        .reverify(&key(), &got[0].id, &fresh, "verified here on ef")
        .unwrap();
    let v = elsewhere.list(&key()).unwrap();
    assert_eq!(v[0].stage, Stage::BehaviourVerified);
    assert_eq!(v[0].evidence, "verified here on ef");
    assert_eq!(v[0].carried, claim);
    assert_eq!(v[0].core_sha256, got[0].core_sha256);
    assert_eq!(v[0].also_verified.len(), 1);
    assert!(v[0].verified_for(Some(&fresh)));
    assert_eq!(v[1], got[1], "never blanket");
    let r = store.import(&key(), text.as_bytes()).unwrap();
    assert_eq!(r.skipped.len(), 2, "{r:?}");
}

/// As many cheats as allowed, with long texts: a valid file near the limit.
fn near_the_limit(last: &str) -> Vec<SavedCheat> {
    (0..MAX_CHEATS)
        .map(|i| {
            let mut c = cheat(if i + 1 == MAX_CHEATS { last } else { "Cheat" });
            c.evidence = "e".repeat(MAX_EVIDENCE_BYTES);
            c.also_verified = (0..2)
                .map(|k| CoreRecord {
                    core_sha256: format!("{k:064x}"),
                    evidence: "e".repeat(MAX_EVIDENCE_BYTES),
                    at: 1,
                })
                .collect();
            c
        })
        .collect()
}

#[test]
fn recovery_settles_an_interrupted_update_of_a_file_near_the_limit() {
    let d = tempfile::tempdir().unwrap();
    let store = CheatStore::open(d.path()).unwrap();
    let path = store.game_path(&key());
    let old = render(&key(), &near_the_limit("Old"));
    let new = render(&key(), &near_the_limit("New"));
    assert!(old.len() as u64 > MAX_FILE_BYTES / 2 && old.len() as u64 <= MAX_FILE_BYTES);
    fs::write(&path, &old).unwrap();
    let temp = format!("{}.tmp-1", path.file_name().unwrap().to_string_lossy());
    fs::write(store.root.join("games").join(&temp), &new).unwrap();
    interrupted(
        &store,
        Some(old.as_bytes()),
        new.as_bytes(),
        &temp,
        "1-a-add",
    );
    let reopened = CheatStore::open(d.path()).unwrap();
    assert_eq!(reopened.read_only(), None);
    assert!(store.root.join("journal/1-a-add.json-abandoned").exists());
    assert!(!store.root.join("games").join(&temp).exists());
    assert_eq!(names(&reopened).last().unwrap(), "Old");
}

#[test]
fn an_import_with_the_longest_evidence_can_be_listed_again() {
    let d = tempfile::tempdir().unwrap();
    let home = CheatStore::open(&d.path().join("home")).unwrap();
    let mut c = cheat("Lives");
    c.evidence = "e".repeat(MAX_EVIDENCE_BYTES);
    home.add(&key(), c).unwrap();
    let (text, _) = home.export(&key(), &[]).unwrap();
    let away = CheatStore::open(&d.path().join("away")).unwrap();
    away.add(&key(), cheat("Already here")).unwrap();
    let r = away.import(&key(), text.as_bytes()).unwrap();
    assert_eq!(r.added, vec!["Lives"]);
    assert_eq!(names(&away), vec!["Already here", "Lives"]);
    let got = away.list(&key()).unwrap();
    let carried = got[1].carried.as_deref().unwrap();
    assert_eq!(carried.len(), "stage 3: ".len() + MAX_EVIDENCE_BYTES);
}

/// Runs `f`; if it hangs on the pipe at `path`, lets it go and fails.
fn not_stuck_on<T: Send + 'static>(path: &Path, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || tx.send(f()).unwrap());
    let got = rx.recv_timeout(std::time::Duration::from_secs(5));
    if got.is_err() {
        drop(OpenOptions::new().write(true).open(path));
    }
    t.join().unwrap();
    got.expect("stuck on a named pipe")
}

fn pipe_at(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c` is a valid C string for the whole call.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
}

#[test]
fn a_named_pipe_is_refused_and_never_waited_for() {
    let d = tempfile::tempdir().unwrap();
    let pipe = d.path().join("import.json");
    pipe_at(&pipe);
    let p = pipe.clone();
    let why = not_stuck_on(&pipe, move || read_import_file(&p)).unwrap_err();
    assert!(why.contains("not a plain file"), "{why}");
    let p = pipe.clone();
    let why = not_stuck_on(&pipe, move || read_bounded(&p)).unwrap_err();
    assert!(why.contains("not a plain file"), "{why}");
}

#[test]
fn the_store_opens_where_no_emuwiz_data_folder_exists_yet() {
    let d = tempfile::tempdir().unwrap();
    let data = d.path().join("share/emuwiz");
    let store = CheatStore::open(&data.join("cheat-workshop")).unwrap();
    assert!(store.read_only().is_none());
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(&data).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700, "private");
    // A link where the store should be is still refused.
    let link = d.path().join("link");
    std::os::unix::fs::symlink(&data, &link).unwrap();
    assert!(CheatStore::open(&link).is_err());
}

/// CALIBURN: a published code of several lines is ONE cheat of several
/// changes; stored, listed, exported and imported whole.
fn multi() -> SavedCheat {
    let mut c = cheat("Lives and health");
    c.profile = "nintendo-64-parallel-n64".into();
    c.stage = Stage::Imported;
    c.address = 0x33_B21D;
    c.ty = "u8".into();
    c.value = 0x63;
    c.more = vec![
        Op {
            address: 0x33_B21E,
            ty: "u16be".into(),
            value: 0x0880,
        },
        Op {
            address: 0x33_B220,
            ty: "u16be".into(),
            value: 0xBEEF,
        },
    ];
    c
}

#[test]
fn a_cheat_of_several_changes_round_trips_and_old_files_keep_their_bytes() {
    let c = multi();
    let v = c.to_json();
    assert_eq!(v["operations"].as_array().unwrap().len(), 2);
    let back = SavedCheat::from_json(&v).unwrap();
    assert_eq!(back, c);
    assert_eq!(back.ops().len(), 3);
    assert!(back.memory_label().starts_with("Sets 3 places together"));
    // A one-change cheat has no "operations" field at all.
    assert!(cheat("Lives").to_json().get("operations").is_none());
    // Stored and listed again whole (saving needs a verified cheat).
    let d = tempfile::tempdir().unwrap();
    let store = CheatStore::open(&d.path().join("cheat-workshop")).unwrap();
    let mut c = c;
    c.stage = Stage::BehaviourVerified;
    store.add(&key(), c.clone()).unwrap();
    assert_eq!(store.list(&key()).unwrap()[0].more, c.more);
}

#[test]
fn a_bad_change_refuses_the_whole_cheat() {
    let base = multi().to_json();
    let with = |f: &dyn Fn(&mut Json)| {
        let mut v = base.clone();
        f(&mut v);
        SavedCheat::from_json(&v)
    };
    assert!(
        with(&|v| v["operations"][0]["type"] = json!("u24")).is_err(),
        "type"
    );
    assert!(
        with(&|v| v["operations"][0]["value"] = json!(0x1_0000)).is_err(),
        "fit"
    );
    assert!(
        with(&|v| v["operations"][1]["address"] = json!(0x80_0000)).is_err(),
        "range"
    );
    assert!(
        // A 16-bit value in the last two bytes of RDRAM fits exactly.
        with(&|v| v["operations"][1]["address"] = json!(0x7F_FFFE)).is_ok(),
        "fits"
    );
    assert!(
        with(&|v| v["operations"][0]["address"] = json!(0x33_B21D)).is_err(),
        "overlap"
    );
    assert!(
        with(&|v| v["operations"] = json!([])).is_err(),
        "empty list"
    );
    // A RetroArch work-RAM value is one aligned run.
    assert!(
        with(&|v| v["operations"][0]["address"] = json!(0x33_B21F)).is_err(),
        "unaligned"
    );
    assert!(
        with(&|v| v["operations"] = json!("x")).is_err(),
        "not a list"
    );
    let too_many: Vec<Json> = (0..MAX_OPS as u64)
        .map(|i| json!({"address": 0x10_0000 + 2 * i, "type": "u8", "value": 1}))
        .collect();
    assert!(
        with(&|v| v["operations"] = json!(too_many.clone())).is_err(),
        "too many"
    );
    assert_eq!(type_width("u32le"), Some(4));
    assert_eq!(type_width("u24"), None);
}

#[test]
fn an_export_holding_a_multi_change_cheat_imports_whole_and_tampering_breaks_it() {
    let d = tempfile::tempdir().unwrap();
    let k = key();
    let text = export_text(&k, &[multi()]);
    let theirs = CheatStore::open(&d.path().join("theirs")).unwrap();
    let r = theirs.import(&k, text.as_bytes()).unwrap();
    assert_eq!(r.added.len(), 1, "{:?}", r.refused);
    let got = &theirs.list(&k).unwrap()[0];
    assert_eq!(got.more, multi().more);
    // Change one operation's value: the checksum no longer matches.
    let tampered = text.replacen("48879", "48878", 1);
    assert_ne!(tampered, text);
    let other = CheatStore::open(&d.path().join("other")).unwrap();
    assert!(
        other
            .import(&k, tampered.as_bytes())
            .unwrap_err()
            .contains("checksum")
    );
    // A change outside what the machine may write refuses the whole cheat.
    let mut bad = multi();
    bad.more[1].address = 0x7F_FFFC;
    bad.more.push(Op {
        address: 0x80_0000,
        ty: "u8".into(),
        value: 1,
    });
    let text = export_text(&k, &[bad]);
    assert!(other.import(&k, text.as_bytes()).is_err());
}

/// Review 2026-12-02: a value wider than the machine was shown to change
/// through the gate is refused on import, the whole cheat with it.
#[test]
fn an_import_wider_than_measured_is_refused_whole() {
    let d = tempfile::tempdir().unwrap();
    let mut c = multi();
    c.more[1].ty = "u32be".into();
    c.more[1].value = 0xDEAD_BEEF;
    let text = export_text(&key(), &[c]);
    let store = CheatStore::open(&d.path().join("s")).unwrap();
    // Refused whole: reported, nothing added.
    match store.import(&key(), text.as_bytes()) {
        Ok(r) => {
            assert!(r.added.is_empty(), "{r:?}");
            assert!(r.refused[0].1.contains("wider"), "{r:?}");
        }
        Err(e) => assert!(e.contains("nothing added") || e.contains("wider"), "{e}"),
    }
    assert!(store.list(&key()).unwrap().is_empty());
}

/// CALIBURN: revisions round-trip, are never taken from an imported file,
/// and a confirmation adds this revision once (an imported cheat becomes
/// verified, as `verify`).
#[test]
fn revisions_round_trip_are_not_imported_and_confirm_once() {
    let d = tempfile::tempdir().unwrap();
    let store = CheatStore::open(&d.path().join("s")).unwrap();
    let mut c = cheat("Lives");
    c.revisions = vec!["exe-crc32=0badf00d".into()];
    let back = SavedCheat::from_json(&c.to_json()).unwrap();
    assert_eq!(back.revisions, c.revisions);
    // Older files without the field keep their bytes.
    let mut plain = cheat("Coins");
    plain.revisions.clear();
    assert!(plain.to_json().get("verified_on_revisions").is_none());
    for bad in [
        json!([]),
        json!(["a|b"]),
        json!([""]),
        json!(vec!["x"; 17]),
        json!("x"),
    ] {
        let mut v = c.to_json();
        v["verified_on_revisions"] = bad.clone();
        assert!(SavedCheat::from_json(&v).is_err(), "{bad}");
    }
    // An imported file's revisions are a claim: dropped.
    let text = export_text(&key(), &[c.clone()]);
    let other = key();
    store.import(&other, text.as_bytes()).unwrap();
    let imported = &store.list(&other).unwrap()[0];
    assert!(imported.revisions.is_empty());
    assert_eq!(imported.stage, Stage::Imported);
    // Confirmed on a revision: added once; the stage becomes verified.
    store
        .confirm_revision(&other, &imported.id, "exe-crc32=1a2b3c4d", "seen here")
        .unwrap();
    let now = &store.list(&other).unwrap()[0];
    assert_eq!(now.revisions, ["exe-crc32=1a2b3c4d"]);
    assert_eq!(now.stage, Stage::BehaviourVerified);
    assert!(
        store
            .confirm_revision(&other, &imported.id, "exe-crc32=1a2b3c4d", "again")
            .is_err()
    );
    assert!(
        store
            .confirm_revision(&other, &imported.id, "", "x")
            .is_err()
    );
}

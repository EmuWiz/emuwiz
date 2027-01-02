use super::*;

fn entry(file: &str, crc: Option<&str>) -> Entry {
    Entry {
        file: PathBuf::from(file),
        member: None,
        crc: crc.map(str::to_string),
    }
}

fn list(name: &str, entries: Vec<Entry>) -> PlaylistRead {
    PlaylistRead {
        path: PathBuf::from(name),
        sha256: String::new(),
        entries,
    }
}

fn record(size: Option<u64>, crc: Option<&str>, catalogued: bool) -> RecordedFile {
    RecordedFile {
        size,
        crcs: crc.map(str::to_string).into_iter().collect(),
        catalogued,
    }
}

/// `there`: the files that exist, with their sizes.
fn run(lists: &[PlaylistRead], evidence: &Evidence, there: &[(&str, u64)]) -> Preview {
    let sizes: BTreeMap<PathBuf, u64> = there
        .iter()
        .map(|(path, size)| (PathBuf::from(path), *size))
        .collect();
    let exists = |path: &Path| sizes.contains_key(path);
    let size_of = |path: &Path| sizes.get(path).copied();
    preview(
        lists,
        evidence,
        &Disk {
            exists: &exists,
            size_of: &size_of,
        },
    )
}

fn kind_of<'a>(preview: &'a Preview, old: &str) -> &'a Kind {
    &preview
        .lines
        .iter()
        .find(|line| line.old == Path::new(old))
        .unwrap()
        .kind
}

#[test]
fn a_journal_says_where_a_renamed_file_went() {
    let evidence = Evidence {
        renamed: library::where_files_went(&[
            ("/old/gb/A.gb".into(), "/new/gb/A (World).gb".into()),
            (
                "/new/gb/A (World).gb".into(),
                "/new/gb/A (World) (Rev 1).gb".into(),
            ),
        ]),
        ..Evidence::default()
    };
    let lists = [list("gb.lpl", vec![entry("/old/gb/A.gb", None)])];
    let got = run(&lists, &evidence, &[("/new/gb/A (World) (Rev 1).gb", 10)]);
    assert_eq!(
        kind_of(&got, "/old/gb/A.gb"),
        &Kind::Proven(Proof::Journal, "/new/gb/A (World) (Rev 1).gb".into())
    );
    assert!(kind_of(&got, "/old/gb/A.gb").ticked());
}

#[test]
fn games_found_in_the_same_systems_folder_are_graded_by_what_is_known_of_them() {
    let mut evidence = Evidence::default();
    let mut there = Vec::new();
    for name in ["a", "b", "c", "d"] {
        let new = format!("/new/gb/{name}.gb");
        evidence
            .files
            .insert(new.clone().into(), RecordedFile::default());
        there.push((new, 7_u64));
    }
    // The library recorded a size for the old file of `a`; a catalogue knows `b`.
    evidence
        .files
        .insert("/old/gb/a.gb".into(), record(Some(7), None, false));
    evidence
        .files
        .get_mut(Path::new("/new/gb/b.gb"))
        .unwrap()
        .catalogued = true;
    let lists = [list(
        "gb.lpl",
        ["a", "b", "c", "d"]
            .iter()
            .map(|name| entry(&format!("/old/gb/{name}.gb"), None))
            .collect(),
    )];
    let there: Vec<(&str, u64)> = there
        .iter()
        .map(|(path, size)| (path.as_str(), *size))
        .collect();
    let got = run(&lists, &evidence, &there);
    assert_eq!(
        got.folders.get(Path::new("/old/gb")),
        Some(&PathBuf::from("/new/gb"))
    );
    assert!(matches!(
        kind_of(&got, "/old/gb/a.gb"),
        Kind::Proven(Proof::Size, _)
    ));
    assert!(matches!(
        kind_of(&got, "/old/gb/b.gb"),
        Kind::Proven(Proof::Catalogue, _)
    ));
    // Only the name: shown, never ticked, never in what an apply would write.
    assert!(matches!(kind_of(&got, "/old/gb/c.gb"), Kind::NameOnly(_)));
    assert!(!kind_of(&got, "/old/gb/c.gb").ticked());
    let moves = got.ticked_moves_for(Path::new("gb.lpl"));
    // The size match is shown but not ticked; the catalogue-verified one is.
    assert_eq!(moves.len(), 1);
    assert!(moves.contains_key(Path::new("/old/gb/b.gb")));
    assert!(!moves.contains_key(Path::new("/old/gb/a.gb")));
    assert!(!moves.contains_key(Path::new("/old/gb/c.gb")));
    // Ticked by hand, the size match is written, and only then.
    let by_hand = got.chosen_moves_for(Path::new("gb.lpl"), &BTreeSet::new());
    assert!(by_hand.contains_key(Path::new("/old/gb/a.gb")));
}

#[test]
fn a_saved_checksum_proves_or_refuses() {
    let mut evidence = Evidence::default();
    let mut there = Vec::new();
    for name in ["a", "b", "c"] {
        let new = format!("/new/gba/{name}.gba");
        evidence
            .files
            .insert(new.clone().into(), record(None, Some("AAAAAAAA"), true));
        there.push(new);
    }
    evidence.files.insert(
        "/new/gba/c.gba".into(),
        record(None, Some("BBBBBBBB"), true),
    );
    let lists = [list(
        "gba.lpl",
        vec![
            entry("/old/gba/a.gba", Some("AAAAAAAA")),
            entry("/old/gba/b.gba", Some("AAAAAAAA")),
            entry("/old/gba/c.gba", Some("AAAAAAAA")),
        ],
    )];
    let there: Vec<(&str, u64)> = there.iter().map(|path| (path.as_str(), 1)).collect();
    let got = run(&lists, &evidence, &there);
    assert!(matches!(
        kind_of(&got, "/old/gba/a.gba"),
        Kind::Proven(Proof::Checksum, _)
    ));
    // A different saved checksum is never a match, whatever the name says.
    assert!(matches!(
        kind_of(&got, "/old/gba/c.gba"),
        Kind::Left(Left::ChecksumDiffers(_))
    ));
}

#[test]
fn a_file_of_that_name_in_another_systems_folder_is_said_and_never_used() {
    let mut evidence = Evidence::default();
    evidence
        .files
        .insert("/new/nes/Game.zip".into(), RecordedFile::default());
    let lists = [list("snes.lpl", vec![entry("/old/snes/Game.zip", None)])];
    let got = run(&lists, &evidence, &[("/new/nes/Game.zip", 5)]);
    assert_eq!(
        kind_of(&got, "/old/snes/Game.zip"),
        &Kind::Left(Left::OtherSystemFolder("/new/nes/Game.zip".into()))
    );
    assert!(got.ticked_moves_for(Path::new("snes.lpl")).is_empty());
}

#[test]
fn what_nothing_explains_is_left_and_temporary_copies_are_named() {
    let lists = [list(
        "x.lpl",
        vec![
            entry("/old/x/Gone.zip", None),
            entry("/tmp/emuwiz-launch/Game.zip", None),
        ],
    )];
    let got = run(&lists, &Evidence::default(), &[]);
    assert_eq!(kind_of(&got, "/old/x/Gone.zip"), &Kind::Left(Left::NoMatch));
    assert_eq!(
        kind_of(&got, "/tmp/emuwiz-launch/Game.zip"),
        &Kind::Left(Left::TemporaryCopy)
    );
    assert_eq!(got.total().ticked(), 0);
}

#[test]
fn two_entries_that_would_name_one_file_are_both_left() {
    let mut evidence = Evidence::default();
    evidence
        .renamed
        .insert("/old/a/One.gb".into(), "/new/One.gb".into());
    evidence
        .renamed
        .insert("/old/b/One.gb".into(), "/new/One.gb".into());
    let lists = [list(
        "gb.lpl",
        vec![entry("/old/a/One.gb", None), entry("/old/b/One.gb", None)],
    )];
    let got = run(&lists, &evidence, &[("/new/One.gb", 1)]);
    assert!(matches!(
        kind_of(&got, "/old/a/One.gb"),
        Kind::Left(Left::SameFileAsAnotherEntry(_))
    ));
    assert!(got.ticked_moves_for(Path::new("gb.lpl")).is_empty());
}

#[test]
fn a_dead_entry_is_left_when_a_working_one_of_the_list_names_the_game() {
    let mut evidence = Evidence::default();
    evidence
        .renamed
        .insert("/old/gb/One.gb".into(), "/new/One.gb".into());
    let there = [("/new/One.gb", 1)];
    let dead = entry("/old/gb/One.gb", None);
    let working = entry("/new/One.gb", None);
    for entries in [
        vec![dead.clone(), working.clone()],
        vec![working.clone(), dead.clone()],
    ] {
        let got = run(&[list("gb.lpl", entries)], &evidence, &there);
        assert_eq!(
            kind_of(&got, "/old/gb/One.gb"),
            &Kind::Left(Left::SameFileAsAnotherEntry("/new/One.gb".into()))
        );
        assert!(got.ticked_moves_for(Path::new("gb.lpl")).is_empty());
    }
    // A working entry in another list does not hold this one back.
    let got = run(
        &[list("gb.lpl", vec![dead]), list("other.lpl", vec![working])],
        &evidence,
        &there,
    );
    assert_eq!(got.ticked_moves_for(Path::new("gb.lpl")).len(), 1);
}

#[test]
fn an_entry_whose_file_is_there_is_not_touched() {
    let lists = [list("x.lpl", vec![entry("/here/Game.zip", None)])];
    let got = run(&lists, &Evidence::default(), &[("/here/Game.zip", 1)]);
    assert_eq!((got.fine, got.lines.len()), (1, 0));
}

#[test]
fn a_playlist_that_cannot_be_read_as_a_json_list_is_named_not_read() {
    let folder =
        std::env::temp_dir().join(format!("emuwiz-playlist-repair-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let good = folder.join("good.lpl");
    std::fs::write(
        &good,
        r#"{"version":"1.5","items":[{"path":"/old/a.zip#in.gb","label":"A","crc32":"00000000|crc"},{"path":"/old/b.zip","crc32":"abcd1234|crc"}]}"#,
    )
    .unwrap();
    let junk = folder.join("junk.lpl");
    std::fs::write(&junk, [b'{', 0xff, 0xfe, b'}']).unwrap();
    let legacy = folder.join("legacy.lpl");
    std::fs::write(&legacy, "/old/a.zip\nA\n").unwrap();
    let read = read_playlist(&good).unwrap();
    assert_eq!(read.entries.len(), 2);
    assert_eq!(read.entries[0].member.as_deref(), Some("in.gb"));
    assert_eq!(read.entries[0].crc, None, "an all-zero checksum is none");
    assert_eq!(read.entries[1].crc.as_deref(), Some("ABCD1234"));
    assert!(read_playlist(&junk).is_err());
    assert!(read_playlist(&legacy).is_err());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_list_is_never_followed_into_another_systems_folder_though_many_names_agree() {
    let mut evidence = Evidence::default();
    let mut there = Vec::new();
    for name in ["a", "b", "c", "d"] {
        let new = format!("/new/nes/{name}.zip");
        // Even a size the library recorded for the old file is no reason.
        evidence
            .files
            .insert(new.clone().into(), record(Some(9), None, true));
        evidence.files.insert(
            format!("/old/snes/{name}.zip").into(),
            record(Some(9), None, false),
        );
        there.push(new);
    }
    let lists = [list(
        "snes.lpl",
        ["a", "b", "c", "d"]
            .iter()
            .map(|name| entry(&format!("/old/snes/{name}.zip"), None))
            .collect(),
    )];
    let there: Vec<(&str, u64)> = there.iter().map(|path| (path.as_str(), 9)).collect();
    let got = run(&lists, &evidence, &there);
    assert!(got.folders.is_empty());
    assert!(matches!(
        kind_of(&got, "/old/snes/a.zip"),
        Kind::Left(Left::OtherSystemFolder(_))
    ));
    assert_eq!(got.total().ticked(), 0);
}

#[test]
fn a_folder_inside_the_same_systems_folder_is_the_same_system() {
    let mut evidence = Evidence::default();
    let mut there = Vec::new();
    for name in ["a", "b", "c"] {
        let new = format!("/new/gba/collection/{name}.zip");
        evidence
            .files
            .insert(new.clone().into(), record(None, None, true));
        there.push(new);
    }
    let lists = [list(
        "gba.lpl",
        ["a", "b", "c"]
            .iter()
            .map(|name| entry(&format!("/old/gba/{name}.zip"), None))
            .collect(),
    )];
    let there: Vec<(&str, u64)> = there.iter().map(|path| (path.as_str(), 1)).collect();
    let got = run(&lists, &evidence, &there);
    assert_eq!(
        got.folders.get(Path::new("/old/gba")),
        Some(&PathBuf::from("/new/gba/collection"))
    );
    assert!(matches!(
        kind_of(&got, "/old/gba/a.zip"),
        Kind::Proven(Proof::Catalogue, _)
    ));
}

mod apply_tests {
    use super::super::apply::{self, ListPlan, State};
    use super::super::sha256_hex;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    const LIST: &str = "{\n  \"version\": \"1.5\",\n  \"default_core_path\": \"\",\n  \"items\": [\n    {\n      \"path\": \"/old/gb/A.gb\",\n      \"label\": \"A\",\n      \"core_path\": \"DETECT\",\n      \"crc32\": \"12345678|crc\",\n      \"db_name\": \"gb.lpl\",\n      \"unknown_field\": 7\n    },\n    {\n      \"path\": \"/old/gb/B.gb\",\n      \"label\": \"B\",\n      \"core_path\": \"DETECT\",\n      \"crc32\": \"DETECT\",\n      \"db_name\": \"gb.lpl\"\n    }\n  ]\n}\n";

    struct Setup {
        _dir: tempfile::TempDir,
        folder: PathBuf,
        list: PathBuf,
        plan: ListPlan,
    }

    fn setup() -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("records");
        std::fs::create_dir_all(&folder).unwrap();
        let list = dir.path().join("gb.lpl");
        std::fs::write(&list, LIST).unwrap();
        // Only A is planned; B stays as it is.
        let plan = ListPlan {
            playlist: list.clone(),
            before_sha256: sha256_hex(LIST.as_bytes()),
            moves: BTreeMap::from([("/old/gb/A.gb".into(), "/new/gb/A.gb".into())]),
        };
        Setup {
            _dir: dir,
            folder,
            list,
            plan,
        }
    }

    #[test]
    fn only_planned_entries_change_and_undo_restores_the_list_byte_for_byte() {
        let s = setup();
        let done = apply::apply(
            &s.folder,
            "pr-1",
            std::slice::from_ref(&s.plan),
            false,
            100,
            &|_| None,
        )
        .unwrap();
        assert_eq!((done.written.len(), done.entries), (1, 1));
        let after = std::fs::read_to_string(&s.list).unwrap();
        assert_eq!(after, LIST.replace("/old/gb/A.gb", "/new/gb/A.gb"));
        assert!(
            after.contains("/old/gb/B.gb"),
            "an entry not planned is untouched"
        );
        let record = apply::load(&s.folder, "pr-1").unwrap();
        assert_eq!(record.lists[0].state, State::Written);
        assert_eq!(
            std::fs::read_to_string(&record.lists[0].backup).unwrap(),
            LIST
        );

        let undone = apply::undo(&s.folder, "pr-1", false, 200).unwrap();
        assert_eq!(undone.restored, vec![s.list.clone()]);
        assert_eq!(std::fs::read_to_string(&s.list).unwrap(), LIST);
        assert_eq!(
            apply::load(&s.folder, "pr-1").unwrap().lists[0].state,
            State::Undone
        );
    }

    #[test]
    fn nothing_is_written_while_the_front_end_runs() {
        let s = setup();
        let error = apply::apply(
            &s.folder,
            "pr-1",
            std::slice::from_ref(&s.plan),
            true,
            100,
            &|_| None,
        )
        .unwrap_err();
        assert_eq!(error, apply::RUNNING);
        assert_eq!(std::fs::read_to_string(&s.list).unwrap(), LIST);
        assert!(
            apply::load(&s.folder, "pr-1").is_err(),
            "no record, nothing started"
        );
        assert!(apply::undo(&s.folder, "pr-1", true, 1).is_err());
    }

    #[test]
    fn a_list_that_changed_since_the_preview_is_left_exactly_as_it_is() {
        let s = setup();
        let changed = LIST.replace("\"label\": \"B\"", "\"label\": \"My B\"");
        std::fs::write(&s.list, &changed).unwrap();
        let done = apply::apply(
            &s.folder,
            "pr-1",
            std::slice::from_ref(&s.plan),
            false,
            100,
            &|_| None,
        )
        .unwrap();
        assert!(done.written.is_empty());
        assert_eq!(done.skipped.len(), 1);
        assert_eq!(std::fs::read_to_string(&s.list).unwrap(), changed);
        assert!(apply::load(&s.folder, "pr-1").is_err());
    }

    #[test]
    fn a_list_written_to_since_gets_only_this_repairs_paths_put_back() {
        let s = setup();
        apply::apply(
            &s.folder,
            "pr-1",
            std::slice::from_ref(&s.plan),
            false,
            100,
            &|_| None,
        )
        .unwrap();
        // RetroArch adds an entry and edits a label after the repair.
        let later = std::fs::read_to_string(&s.list)
            .unwrap()
            .replace("\"label\": \"B\"", "\"label\": \"My B\"");
        std::fs::write(&s.list, &later).unwrap();
        let undone = apply::undo(&s.folder, "pr-1", false, 200).unwrap();
        assert_eq!(undone.by_path, vec![s.list.clone()]);
        assert_eq!(
            std::fs::read_to_string(&s.list).unwrap(),
            LIST.replace("\"label\": \"B\"", "\"label\": \"My B\"")
        );
    }

    #[test]
    fn the_fingerprint_follows_the_bytes_and_every_move() {
        let s = setup();
        let one = apply::fingerprint(std::slice::from_ref(&s.plan));
        let mut other = s.plan.clone();
        other
            .moves
            .insert("/old/gb/B.gb".into(), "/new/gb/B.gb".into());
        assert_ne!(one, apply::fingerprint(&[other]));
        let mut changed = s.plan.clone();
        changed.before_sha256 = sha256_hex(b"x");
        assert_ne!(one, apply::fingerprint(&[changed]));
        assert_eq!(one, apply::fingerprint(std::slice::from_ref(&s.plan)));
    }

    #[test]
    fn a_list_the_writer_would_reformat_is_left_and_an_archive_made_plain_loses_its_member() {
        assert!(apply::only_paths_and_labels_differ(
            LIST,
            &LIST.replace("A.gb", "Z.gb")
        ));
        let reordered = LIST.replace(
            "\"db_name\": \"gb.lpl\",\n      \"unknown_field\": 7",
            "\"unknown_field\": 7,\n      \"db_name\": \"gb.lpl\"",
        );
        assert!(!apply::only_paths_and_labels_differ(LIST, &reordered));
        let moves = BTreeMap::from([(
            PathBuf::from("/old/zx/Game.7z"),
            PathBuf::from("/new/zx/Game (1987).tzx"),
        )]);
        let text = "{\n  \"items\": [\n    {\n      \"path\": \"/old/zx/Game.7z#Game.tzx\",\n      \"label\": \"Custom\"\n    }\n  ]\n}\n";
        let (after, _) = crate::retroarch_playlist_relink::relink_paths_only(text, &moves)
            .unwrap()
            .unwrap();
        assert!(after.contains("\"/new/zx/Game (1987).tzx\""), "{after}");
        assert!(!after.contains('#'), "{after}");
    }
    #[test]
    fn a_repair_never_replaces_the_record_of_an_earlier_one_of_the_same_name() {
        let s = setup();
        apply::apply(
            &s.folder,
            "pr-1",
            std::slice::from_ref(&s.plan),
            false,
            100,
            &|_| None,
        )
        .unwrap();
        let record = std::fs::read(s.folder.join("pr-1.playlist-repair")).unwrap();
        let again = apply::apply(
            &s.folder,
            "pr-1",
            std::slice::from_ref(&s.plan),
            false,
            101,
            &|_| None,
        );
        assert!(again.is_err());
        assert_eq!(
            std::fs::read(s.folder.join("pr-1.playlist-repair")).unwrap(),
            record
        );
        // The first repair can still be taken back.
        let undone = apply::undo(&s.folder, "pr-1", false, 200).unwrap();
        assert_eq!(undone.restored, vec![s.list.clone()]);
    }

    #[test]
    fn a_play_time_log_follows_a_repaired_game_and_its_undo_and_never_replaces_one() {
        let s = setup();
        let logs = s.folder.parent().unwrap().join("logs");
        let core = logs.join("Gambatte");
        std::fs::create_dir_all(&core).unwrap();
        std::fs::write(core.join("A.lrtl"), "played").unwrap();
        // Another game's log is not the repaired game's.
        std::fs::write(core.join("Z.lrtl"), "other").unwrap();
        let mut plan = s.plan.clone();
        plan.moves = BTreeMap::from([("/old/gb/A.gb".into(), "/new/gb/A (World).gb".into())]);
        let done = apply::apply(
            &s.folder,
            "pr-1",
            std::slice::from_ref(&plan),
            false,
            100,
            &|_| Some(logs.clone()),
        )
        .unwrap();
        assert_eq!(done.logs_moved, 1);
        assert_eq!(
            std::fs::read_to_string(core.join("A (World).lrtl")).unwrap(),
            "played"
        );
        assert!(!core.join("A.lrtl").exists());
        assert_eq!(
            std::fs::read_to_string(core.join("Z.lrtl")).unwrap(),
            "other"
        );
        let back = apply::undo(&s.folder, "pr-1", false, 200).unwrap();
        assert_eq!(back.logs_back, 1);
        assert_eq!(
            std::fs::read_to_string(core.join("A.lrtl")).unwrap(),
            "played"
        );
        assert!(!core.join("A (World).lrtl").exists());
    }

    /// Two installs, each with a list of its own (`A` in one, `B` in the
    /// other) and logs beside it; both hold a log named `A`.
    fn two_installs(dir: &Path) -> (PathBuf, Vec<ListPlan>) {
        let folder = dir.join("records");
        std::fs::create_dir_all(&folder).unwrap();
        let mut plans = Vec::new();
        for (install, game) in [("flatpak", "B"), ("native", "A")] {
            let lists = dir.join(install).join("playlists");
            let core = lists.join("logs/Gambatte");
            std::fs::create_dir_all(&core).unwrap();
            for log in ["A", game] {
                std::fs::write(core.join(format!("{log}.lrtl")), install).unwrap();
            }
            let list = lists.join("gb.lpl");
            std::fs::write(&list, LIST).unwrap();
            plans.push(ListPlan {
                playlist: list,
                before_sha256: sha256_hex(LIST.as_bytes()),
                moves: BTreeMap::from([(
                    format!("/old/gb/{game}.gb").into(),
                    format!("/new/gb/{game} (World).gb").into(),
                )]),
            });
        }
        (folder, plans)
    }

    #[test]
    fn each_list_takes_the_logs_of_its_own_install() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, plans) = two_installs(dir.path());
        let done = apply::apply(
            &folder,
            "pr-1",
            &plans,
            false,
            100,
            &super::super::logs::beside,
        )
        .unwrap();
        assert_eq!(done.logs_moved, 2, "{:?}", done.logs_left);
        let there = |path: &str| dir.path().join(path).exists();
        assert!(there("native/playlists/logs/Gambatte/A (World).lrtl"));
        assert!(there("flatpak/playlists/logs/Gambatte/B (World).lrtl"));
        // The other install's log of that name is not this list's.
        assert!(there("flatpak/playlists/logs/Gambatte/A.lrtl"));
    }

    #[test]
    fn undo_leaves_the_logs_of_a_list_that_stayed_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, plans) = two_installs(dir.path());
        apply::apply(
            &folder,
            "pr-1",
            &plans,
            false,
            100,
            &super::super::logs::beside,
        )
        .unwrap();
        // The native list cannot go back: its copy is not what it was.
        let record = apply::load(&folder, "pr-1").unwrap();
        let native = record
            .lists
            .iter()
            .find(|list| list.playlist == plans[1].playlist)
            .unwrap();
        std::fs::write(&native.backup, "damaged").unwrap();
        let undone = apply::undo(&folder, "pr-1", false, 200).unwrap();
        assert_eq!(undone.restored, vec![plans[0].playlist.clone()]);
        assert_eq!((undone.logs_back, undone.left.len()), (1, 1));
        let logs = |install: &str| dir.path().join(install).join("playlists/logs/Gambatte");
        assert!(logs("flatpak").join("B.lrtl").exists());
        assert!(logs("native").join("A (World).lrtl").exists());
        // Once its copy is right again, a second Undo takes both back.
        std::fs::write(&native.backup, LIST).unwrap();
        let undone = apply::undo(&folder, "pr-1", false, 300).unwrap();
        assert_eq!(undone.restored, vec![plans[1].playlist.clone()]);
        assert_eq!(undone.logs_back, 1);
        assert!(logs("native").join("A.lrtl").exists());
        assert!(apply::load(&folder, "pr-1").unwrap().logs.is_empty());
    }

    #[test]
    fn a_repair_stopped_in_the_middle_says_so_and_can_be_taken_back() {
        let s = setup();
        let second = s.list.with_file_name("gb2.lpl");
        std::fs::write(&second, LIST).unwrap();
        let mut plans = vec![s.plan.clone(), s.plan.clone()];
        plans[1].playlist = second.clone();
        // The record cannot be written any more once the first list is done:
        // a file lies where its folder was for the second list's steps.
        let aside = s.folder.with_file_name("aside");
        let asked = std::cell::Cell::new(0);
        let done = apply::apply_watching(
            &s.folder,
            "pr-1",
            &plans,
            false,
            &|| {
                asked.set(asked.get() + 1);
                if asked.get() == 2 {
                    std::fs::rename(&s.folder, &aside).unwrap();
                    std::fs::write(&s.folder, "in the way").unwrap();
                }
                false
            },
            100,
            &|_| None,
        )
        .expect("a list was written, so this is no refusal");
        assert!(done.stopped.is_some());
        assert_eq!(done.written, vec![s.list.clone()]);
        assert_eq!(std::fs::read_to_string(&second).unwrap(), LIST);
        std::fs::remove_file(&s.folder).unwrap();
        std::fs::rename(&aside, &s.folder).unwrap();
        let record = apply::load(&s.folder, "pr-1").unwrap();
        assert_eq!(
            (record.lists[0].state, record.lists[1].state),
            (State::Written, State::Started)
        );
        let undone = apply::undo(&s.folder, "pr-1", false, 200).unwrap();
        assert_eq!(undone.restored, vec![s.list.clone()]);
        assert_eq!(std::fs::read_to_string(&s.list).unwrap(), LIST);
        // The one never reached is not counted as repaired and taken back.
        let record = apply::load(&s.folder, "pr-1").unwrap();
        assert_eq!(record.lists[1].state, State::Skipped);
    }

    #[test]
    fn a_log_already_under_the_new_name_is_kept_and_reported() {
        let s = setup();
        let logs = s.folder.parent().unwrap().join("logs");
        let core = logs.join("Gambatte");
        std::fs::create_dir_all(&core).unwrap();
        std::fs::write(core.join("A.lrtl"), "old").unwrap();
        std::fs::write(core.join("A (World).lrtl"), "new").unwrap();
        let mut plan = s.plan.clone();
        plan.moves = BTreeMap::from([("/old/gb/A.gb".into(), "/new/gb/A (World).gb".into())]);
        let done = apply::apply(
            &s.folder,
            "pr-1",
            std::slice::from_ref(&plan),
            false,
            100,
            &|_| Some(logs.clone()),
        )
        .unwrap();
        assert_eq!((done.logs_moved, done.logs_left.len()), (0, 1));
        assert_eq!(std::fs::read_to_string(core.join("A.lrtl")).unwrap(), "old");
        assert_eq!(
            std::fs::read_to_string(core.join("A (World).lrtl")).unwrap(),
            "new"
        );
    }

    #[test]
    fn a_third_log_wanting_a_name_two_others_asked_for_is_left_too() {
        let dir = tempfile::tempdir().unwrap();
        let core = dir.path().join("Gambatte");
        std::fs::create_dir_all(&core).unwrap();
        let mut lists = Vec::new();
        for name in ["X", "Y", "Z"] {
            std::fs::write(core.join(format!("{name}.lrtl")), name).unwrap();
            lists.push(BTreeMap::from([(
                PathBuf::from(format!("/old/gb/{name}.gb")),
                PathBuf::from("/new/gb/New.gb"),
            )]));
        }
        let per_list: Vec<(&Path, &BTreeMap<PathBuf, PathBuf>)> = lists
            .iter()
            .map(|moves| (Path::new("/p/gb.lpl"), moves))
            .collect();
        let plan = super::super::logs::plan(dir.path(), &per_list);
        assert!(plan.moves.is_empty(), "{:?}", plan.moves);
        assert_eq!(plan.left.len(), 3, "{:?}", plan.left);
    }

    #[test]
    fn a_list_is_not_written_once_the_front_end_has_been_opened() {
        let s = setup();
        let done = apply::apply_watching(
            &s.folder,
            "pr-1",
            std::slice::from_ref(&s.plan),
            false,
            &|| true,
            100,
            &|_| None,
        )
        .unwrap();
        assert!(done.written.is_empty());
        assert_eq!(done.skipped.len(), 1, "{:?}", done.skipped);
        assert_eq!(std::fs::read_to_string(&s.list).unwrap(), LIST);
    }
}

#[test]
fn a_size_match_is_never_ticked_by_default_and_never_called_verified() {
    let size = Kind::Proven(Proof::Size, "/new/gb/A.gb".into());
    assert!(!size.ticked());
    assert!(Kind::Proven(Proof::Checksum, "/new/gb/A.gb".into()).ticked());
    assert!(Kind::Proven(Proof::Catalogue, "/new/gb/A.gb".into()).ticked());
    assert!(!Proof::Size.label().contains("same file"));
    assert!(Proof::Size.label().contains("not verified"));
}

#[test]
fn a_repair_changes_no_label_even_one_made_from_the_old_file_name() {
    let text = "{\n  \"items\": [\n    {\n      \"path\": \"/old/gb/Game.gb\",\n      \"label\": \"Game\"\n    }\n  ]\n}\n";
    let moves = BTreeMap::from([(
        PathBuf::from("/old/gb/Game.gb"),
        PathBuf::from("/new/gb/Game (World).gb"),
    )]);
    let (after, n) = crate::retroarch_playlist_relink::relink_paths_only(text, &moves)
        .unwrap()
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(
        after,
        text.replace("/old/gb/Game.gb", "/new/gb/Game (World).gb")
    );
    // A rename still renames the title it derived.
    let (renamed, _) = crate::retroarch_playlist_relink::relink_text(text, &moves)
        .unwrap()
        .unwrap();
    assert!(renamed.contains("\"label\": \"Game (World)\""));
}

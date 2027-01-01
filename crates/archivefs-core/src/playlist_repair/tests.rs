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
    let mut evidence = Evidence::default();
    evidence
        .renamed
        .insert("/old/gb/A.gb".into(), "/new/gb/A (World).gb".into());
    evidence.renamed.insert(
        "/new/gb/A (World).gb".into(),
        "/new/gb/A (World) (Rev 1).gb".into(),
    );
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
    assert_eq!(moves.len(), 2);
    assert!(!moves.contains_key(Path::new("/old/gb/c.gb")));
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

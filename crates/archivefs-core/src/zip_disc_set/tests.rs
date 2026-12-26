use super::*;
use std::io::Write;
use std::path::PathBuf;

fn zip_of(dir: &Path, members: &[(&str, &[u8])]) -> PathBuf {
    let path = dir.join("game.zip");
    let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
    for (name, bytes) in members {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
    path
}

const CUE_TWO_TRACKS: &[u8] = b"FILE \"Made Up (Track 1).bin\" BINARY\r\n  TRACK 01 MODE2/2352\r\n    INDEX 01 00:00:00\r\nFILE \"Made Up (Track 2).bin\" BINARY\r\n  TRACK 02 AUDIO\r\n    INDEX 01 00:00:00\r\n";

#[test]
fn a_cue_and_its_tracks_are_one_disc_and_keep_their_names() {
    let temp = tempfile::tempdir().unwrap();
    let zip = zip_of(
        temp.path(),
        &[
            ("Made Up.cue", CUE_TWO_TRACKS),
            ("Made Up (Track 1).bin", &[1; 4096]),
            ("Made Up (Track 2).bin", &[2; 2048]),
            ("readme.txt", b"not part of the disc"),
        ],
    );
    let set = disc_set_in_zip(&zip).unwrap();
    assert_eq!(set.cue, "Made Up.cue");
    assert_eq!(
        set.file_names().collect::<Vec<_>>(),
        [
            "Made Up.cue",
            "Made Up (Track 1).bin",
            "Made Up (Track 2).bin"
        ]
    );
    assert_eq!(set.copy_bytes(), CUE_TWO_TRACKS.len() as u64 + 4096 + 2048);
}

#[test]
fn only_the_disc_is_unpacked_and_removed_when_dropped() {
    let temp = tempfile::tempdir().unwrap();
    let zip = zip_of(
        temp.path(),
        &[
            ("Made Up.cue", CUE_TWO_TRACKS),
            ("Made Up (Track 1).bin", &[1; 4096]),
            ("Made Up (Track 2).bin", &[2; 2048]),
            ("readme.txt", b"not part of the disc"),
        ],
    );
    let before = std::fs::read(&zip).unwrap();
    let work = temp.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let set = disc_set_in_zip(&zip).unwrap();
    let mut told = Vec::new();
    let staged = stage_set_for_play(
        &zip,
        &set,
        &work,
        &AtomicBool::new(false),
        &mut |done, total| told.push((done, total)),
    )
    .unwrap();
    let cue = staged.path().to_path_buf();
    assert_eq!(cue.file_name().unwrap(), "Made Up.cue");
    let folder = cue.parent().unwrap().to_path_buf();
    assert_eq!(std::fs::read(&cue).unwrap(), CUE_TWO_TRACKS);
    assert_eq!(
        std::fs::read(folder.join("Made Up (Track 2).bin")).unwrap(),
        vec![2; 2048]
    );
    assert!(!folder.join("readme.txt").exists());
    assert_eq!(told.last().unwrap().0, set.copy_bytes());
    assert_eq!(
        std::fs::read(&zip).unwrap(),
        before,
        "the ZIP is never changed"
    );
    drop(staged);
    assert!(!folder.exists(), "the copy goes with the play");
}

#[test]
fn a_cue_naming_a_file_the_zip_lacks_is_refused_by_name_before_anything_is_written() {
    let temp = tempfile::tempdir().unwrap();
    let zip = zip_of(
        temp.path(),
        &[
            ("Made Up.cue", CUE_TWO_TRACKS),
            ("Made Up (Track 1).bin", &[1; 64]),
        ],
    );
    let error = disc_set_in_zip(&zip).unwrap_err();
    assert!(error.contains("Made Up (Track 2).bin"), "{error}");
    assert!(error.contains("not in the ZIP"), "{error}");
}

#[test]
fn a_difference_only_in_capital_letters_is_said_and_nothing_is_renamed() {
    let temp = tempfile::tempdir().unwrap();
    let zip = zip_of(
        temp.path(),
        &[
            ("Made Up.cue", b"FILE \"disc.bin\" BINARY\n"),
            ("DISC.BIN", &[1; 64]),
        ],
    );
    let error = disc_set_in_zip(&zip).unwrap_err();
    assert!(error.contains("capital letters differ"), "{error}");
    assert!(error.contains("DISC.BIN"), "{error}");
}

#[test]
fn several_discs_in_one_zip_are_never_resolved_by_taking_the_first() {
    let temp = tempfile::tempdir().unwrap();
    let zip = zip_of(
        temp.path(),
        &[
            ("Disc 1.cue", b"FILE \"d1.bin\" BINARY\n"),
            ("d1.bin", &[1; 64]),
            ("Disc 2.cue", b"FILE \"d2.bin\" BINARY\n"),
            ("d2.bin", &[2; 64]),
        ],
    );
    let error = disc_set_in_zip(&zip).unwrap_err();
    assert!(error.contains("2 discs"), "{error}");
    assert!(
        error.contains("Disc 1.cue") && error.contains("Disc 2.cue"),
        "{error}"
    );
}

#[test]
fn a_cue_in_a_folder_finds_its_tracks_in_that_folder_and_one_that_reaches_out_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let zip = zip_of(
        temp.path(),
        &[
            ("Game/Game.cue", b"FILE \"Game.bin\" BINARY\n"),
            ("Game/Game.bin", &[1; 64]),
        ],
    );
    assert_eq!(disc_set_in_zip(&zip).unwrap().cue, "Game/Game.cue");
    let out = zip_of(
        temp.path(),
        &[("a.cue", b"FILE \"../a.bin\" BINARY\n"), ("a.bin", &[1; 8])],
    );
    assert!(
        disc_set_in_zip(&out)
            .unwrap_err()
            .contains("another folder")
    );
}

#[test]
fn cancel_leaves_nothing_behind() {
    let temp = tempfile::tempdir().unwrap();
    let zip = zip_of(
        temp.path(),
        &[("a.cue", b"FILE \"a.bin\" BINARY\n"), ("a.bin", &[1; 8192])],
    );
    let work = temp.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let set = disc_set_in_zip(&zip).unwrap();
    let cancel = AtomicBool::new(false);
    let result = stage_set_for_play(&zip, &set, &work, &cancel, &mut |_, _| {
        cancel.store(true, Ordering::Relaxed);
    });
    assert_eq!(result.unwrap_err(), "cancelled");
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
}

#[test]
fn a_zip_without_a_cue_says_so() {
    let temp = tempfile::tempdir().unwrap();
    let zip = zip_of(temp.path(), &[("game.iso", &[1; 64])]);
    assert_eq!(
        disc_set_in_zip(&zip).unwrap_err(),
        "the ZIP holds no .cue sheet"
    );
}

/// DuckStation names a game's memory card after what it is told to start: with
/// "by file title" it is the file's own name, so a copy under another name would
/// be a different game's card and the saves would seem gone. The unpacked sheet
/// is therefore the very name the ZIP has, whatever the folder.
#[test]
fn the_unpacked_sheet_keeps_the_name_that_names_the_games_card() {
    let temp = tempfile::tempdir().unwrap();
    for (member, track) in [
        (
            "Made Up (Europe) (Disc 1).cue",
            "Made Up (Europe) (Disc 1).bin",
        ),
        ("Folder/Made Up.cue", "Folder/Made Up.bin"),
    ] {
        let zip = zip_of(
            temp.path(),
            &[
                (
                    member,
                    format!("FILE \"{}\" BINARY\n", track.rsplit('/').next().unwrap()).as_bytes(),
                ),
                (track, &[1; 32]),
            ],
        );
        let work = temp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let set = disc_set_in_zip(&zip).unwrap();
        let staged =
            stage_set_for_play(&zip, &set, &work, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        let started = staged
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(started, member.rsplit('/').next().unwrap());
        // The card DuckStation makes for it, "<file title>_1.mcd", is the one a
        // loose copy of the same name already has.
        let card = format!(
            "{}_1.mcd",
            staged.path().file_stem().unwrap().to_string_lossy()
        );
        assert_eq!(
            card,
            format!(
                "{}_1.mcd",
                Path::new(member).file_stem().unwrap().to_string_lossy()
            )
        );
    }
}

fn play_folder(work: &Path, owner: &str) -> PathBuf {
    let folder = work.join(format!("emuwiz-disc-play-{owner}-abc123"));
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("Made Up.cue"), b"x").unwrap();
    folder
}

#[test]
fn a_copy_left_by_a_crash_is_removed_and_nobody_elses_or_one_in_use_is() {
    let temp = tempfile::tempdir().unwrap();
    let work = temp.path();
    // Ours, its maker gone (no such process), nothing has a file in it.
    let abandoned = play_folder(work, "4000000000");
    // Its maker is alive (process 1 always is).
    let alive = play_folder(work, "1");
    // Not named like ours at all.
    let stranger = work.join("somebody-elses-folder");
    std::fs::create_dir(&stranger).unwrap();
    // Maker gone, but a process is running inside it.
    let in_use = play_folder(work, "4000000001");
    // Like DuckStation, it was started with a file inside as its argument.
    let mut child = std::process::Command::new("tail")
        .arg("-f")
        .arg(in_use.join("Made Up.cue"))
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));
    crate::disc_zip_stage::sweep_abandoned(work);
    let _ = child.kill();
    let _ = child.wait();
    assert!(!abandoned.exists(), "the abandoned copy is removed");
    assert!(alive.exists(), "a copy whose maker is running stays");
    assert!(stranger.exists(), "another folder stays");
    assert!(in_use.exists(), "a copy a process is using stays");
}

#[test]
fn a_disc_that_would_leave_too_little_free_is_not_unpacked_and_the_drive_is_named() {
    let temp = tempfile::tempdir().unwrap();
    // Nothing needed, nothing required: fine.
    assert!(check_room_after_unpacking(temp.path(), 1, 0, None).is_ok());
    // A floor no drive can meet: refused, with sizes, the drive, and no Keep
    // sentence when no Keep folder is set.
    let refused =
        check_room_after_unpacking(temp.path(), 5_000_000_000, u64::MAX / 4, None).unwrap_err();
    assert!(refused.contains("not enough room on "), "{refused}");
    assert!(
        !refused.contains("the drive for temporary copies"),
        "{refused}"
    );
    assert!(refused.contains("it needs 5 GB"), "{refused}");
    assert!(refused.contains("Nothing was unpacked"), "{refused}");
    assert!(!refused.contains("Keep folder"), "{refused}");
    // With a Keep folder set, it is offered.
    let kept = check_room_after_unpacking(
        temp.path(),
        5_000_000_000,
        u64::MAX / 4,
        Some(Path::new("/made-up/kept")),
    )
    .unwrap_err();
    assert!(kept.contains("Keep folder"), "{kept}");
    // The real floor is thirty gigabytes.
    assert_eq!(FLOOR_AFTER_UNPACKING_BYTES, 30_000_000_000);
}

#[test]
fn a_disc_that_is_not_the_game_the_library_knows_is_not_started() {
    use crate::launch::duckstation_execution::check_known_serial;
    assert!(check_known_serial(None, "SLES-00001").is_ok());
    assert!(check_known_serial(Some("SLES-00001"), "sles-00001").is_ok());
    let refused = check_known_serial(Some("SLES-00001"), "SLES-00002").unwrap_err();
    assert!(refused.contains("the ZIP has changed"), "{refused}");
    assert!(refused.contains("Scan the library again"), "{refused}");
    assert!(refused.contains("Nothing was started"), "{refused}");
}

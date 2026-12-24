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

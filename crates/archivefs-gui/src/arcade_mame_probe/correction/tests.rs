use super::super::tests::{fake, forget_session, settle, write_script};
use super::super::{Lookup, saved};
use super::*;
use std::time::{Duration, Instant};

/// "aaaa", the one ROM of the stand-in game.
const ROM: &str = r#"<rom name="new.bin" size="4" crc="ad98e545" sha1="70c881d4a26984ddce795f6f71817c9cf4480e79"/>"#;

/// A stand-in MAME that accepts `gam` only when `new.bin` is in a `gam`
/// folder of its ROM path, and counts its ROM checks.
fn mame(root: &Path) -> PathBuf {
    let listing = fake(root, "listing", ROM, "", "unused");
    let exe = root.join("mame");
    write_script(
        &exe,
        &format!(
            r#"#!/bin/sh
case "$*" in
*-verifyroms*)
  echo x >> "{0}/calls"
  paths=$4
  IFS=';'
  for p in $paths; do
    [ "$(cat "$p/gam/new.bin" 2>/dev/null)" = aaaa ] && echo 'romset gam is good' && exit 0
  done
  echo 'gam         : new.bin (4 bytes) - NOT FOUND'
  echo 'romset gam is bad' ;;
*-listclones*) ;;
*) exec "{1}" "$@" ;;
esac
"#,
            root.display(),
            listing.display()
        ),
    );
    exe
}

fn checks(root: &Path) -> usize {
    std::fs::read_to_string(root.join("calls")).map_or(0, |text| text.lines().count())
}

struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        TEST_PLACES.with(|places| *places.borrow_mut() = Places::default());
        saved::TEST_FILE.with(|file| *file.borrow_mut() = None);
    }
}

fn set_up(root: &Path) -> (PathBuf, PathBuf, Reset) {
    let set = root.join("arcade/gam");
    std::fs::create_dir_all(&set).unwrap();
    let play = root.join("play");
    std::fs::create_dir_all(&play).unwrap();
    TEST_PLACES.with(|places| {
        *places.borrow_mut() = Places {
            folder: Some(play.clone()),
            library: None,
        };
    });
    saved::TEST_FILE.with(|file| *file.borrow_mut() = Some(root.join("saved.json")));
    (set, play, Reset)
}

#[test]
fn a_corrected_set_is_playable_is_remembered_and_rests_on_its_links() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (set, play, _places) = set_up(&root);
    std::fs::write(set.join("old.bin"), b"aaaa").unwrap();
    let exe = mame(&root);

    let probe = settle(&exe, &set, &[]);
    assert_eq!(probe.condition, ArcadeSetCondition::Corrected);
    assert_eq!(probe.extra_rompaths.len(), 1, "Play gets the folder");
    assert!(probe.extra_rompaths[0].starts_with(&play));
    let after_first = checks(&root);

    // A restart: the saved answer carries the folder with it.
    forget_session(&set);
    let again = settle(&exe, &set, &[]);
    assert_eq!(again.extra_rompaths, probe.extra_rompaths);
    assert_eq!(again.condition, ArcadeSetCondition::Corrected);
    assert_eq!(
        checks(&root),
        after_first,
        "MAME was asked again for nothing"
    );

    // The cache was emptied: the answer no longer holds and is made again.
    std::fs::remove_dir_all(&play).unwrap();
    std::fs::create_dir(&play).unwrap();
    forget_session(&set);
    let remade = settle(&exe, &set, &[]);
    assert!(checks(&root) > after_first);
    assert!(remade.extra_rompaths[0].join("gam/new.bin").exists());
}

#[test]
fn an_answer_saved_before_the_prepared_set_existed_is_not_reused() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (set, play, _places) = set_up(&root);
    // Saved while the files had the right name: no folder was needed.
    std::fs::write(set.join("new.bin"), b"aaaa").unwrap();
    let exe = mame(&root);
    let before = settle(&exe, &set, &[]);
    assert_eq!(before.condition, ArcadeSetCondition::Ready);
    assert!(before.extra_rompaths.is_empty());

    std::fs::rename(set.join("new.bin"), set.join("old.bin")).unwrap();
    forget_session(&set);
    let after = settle(&exe, &set, &[]);
    assert_eq!(after.condition, ArcadeSetCondition::Corrected);
    assert!(after.extra_rompaths[0].starts_with(&play));
}

#[test]
fn a_game_missing_files_is_checked_again_once_the_collection_was_listed() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (set, _play, _places) = set_up(&root);
    std::fs::write(set.join("readme.txt"), b"hello").unwrap();
    let elsewhere = root.join("arcade/unrelated");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("x.bin"), b"aaaa").unwrap();
    let exe = mame(&root);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(Lookup::Done(probe)) = super::super::lookup_with(&exe, &set, &[], &[])
            && probe.condition == ArcadeSetCondition::Corrected
        {
            break;
        }
        assert!(Instant::now() < deadline, "the other folder was never used");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn only_an_answer_mame_gave_is_ever_saved() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (set, _play, _places) = set_up(&root);
    std::fs::write(set.join("old.bin"), b"aaaa").unwrap();
    let file = root.join("saved.json");
    let exe = mame(&root);
    let kept = |exe: &Path| saved::find(&file, exe, &set, &[]).is_some();

    // Saved by an earlier EmuWiz, without what is kept now: not an answer.
    let earlier = serde_json::json!([{ "executable": exe, "set_path": set, "extras": [] }]);
    std::fs::write(&file, earlier.to_string()).unwrap();
    assert!(!kept(&exe));

    // Stopped before it began, and while MAME was running.
    let job = |exe: &Path| Job {
        id: (exe.to_path_buf(), set.clone(), Vec::new()),
        set: "gam".into(),
        executable: exe.to_path_buf(),
        diagnostics: Vec::new(),
        saved: Some(file.clone()),
        places: places(),
    };
    let cancel = AtomicBool::new(true);
    assert!(super::super::run_job(&job(&exe), &cancel).is_none());
    let slow = root.join("slow");
    write_script(&slow, "#!/bin/sh\nexec sleep 20\n");
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            cancel.store(true, Ordering::Relaxed);
        });
        assert!(super::super::run_job(&job(&slow), &cancel).is_none());
    });
    assert!(!kept(&exe) && !kept(&slow));

    // A MAME that cannot be asked.
    let gone = root.join("no-such-mame");
    settle(&gone, &set, &[]);
    assert!(!kept(&gone));

    // The one that did answer.
    let probe = settle(&exe, &set, &[]);
    assert_eq!(probe.condition, ArcadeSetCondition::Corrected);
    assert!(kept(&exe));
}

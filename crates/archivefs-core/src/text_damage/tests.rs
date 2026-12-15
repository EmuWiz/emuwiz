use super::agi::tests::{Made, objects, separate};
use super::*;
use std::os::unix::fs::PermissionsExt;

struct Lab {
    root: tempfile::TempDir,
    game: PathBuf,
    place: PathBuf,
    scummvm: PathBuf,
}

impl Lab {
    /// `healthy` as a text-mode copy left it, and a ScummVM that knows the
    /// healthy game by the bytes of its main index.
    fn new(healthy: &Made) -> Self {
        let root = tempfile::tempdir().unwrap();
        let top = root.path().canonicalize().unwrap();
        let (game, place) = (top.join("games/quest"), top.join("cache"));
        healthy.damaged().write(&game);
        std::fs::create_dir(&place).unwrap();
        std::fs::write(top.join("known"), &healthy.files["LOGDIR"]).unwrap();
        let scummvm = top.join("scummvm");
        let script = r#"#!/bin/sh
for a in "$@"; do case "$a" in --path=*) p=${a#--path=};; esac; done
here=$(dirname "$0")
row() { printf '%-30s %-58s %s\n' "$1" "$2" "$p"; }
if [ ! -f "$p/LOGDIR" ]; then echo "WARNING: ScummVM could not find any game in $p"; exit 0; fi
if cmp -s "$p/LOGDIR" "$here/known"; then
  if [ -f "$here/refuse" ]; then echo 'WARNING: Illegitimate game copy detected. We provide no support in such cases!' >&2
  else row GameID Description; row ------ -----------; row agi:quest 'Little Quest (1.0/DOS/English)'; exit 0; fi
fi
echo "The game in 'quest' seems to be an unknown game variant."
row GameID Description; row ------ -----------; row agi:agi-fanmade 'Fanmade AGI game'
"#;
        std::fs::write(&scummvm, script).unwrap();
        std::fs::set_permissions(&scummvm, std::fs::Permissions::from_mode(0o755)).unwrap();
        prepared::TEST_PLACE.with_borrow_mut(|held| *held = Some(place.clone()));
        Self {
            root,
            game,
            place,
            scummvm,
        }
    }

    fn assess(&self) -> Assessment {
        assess_in(&self.place, &self.game, &self.scummvm).unwrap()
    }

    fn repaired(&self) -> Option<PathBuf> {
        let start = folder_to_start_in(&self.place, &self.game, &self.scummvm).unwrap();
        assert_eq!(start.repaired.is_none(), start.folder == self.game);
        assert_eq!(start.repaired.is_none(), start.line().is_none());
        start.repaired.map(|_| start.folder)
    }

    fn bytes(&self) -> Vec<(std::ffi::OsString, Vec<u8>)> {
        let mut files: Vec<_> = std::fs::read_dir(&self.game)
            .unwrap()
            .flatten()
            .map(|entry| (entry.file_name(), std::fs::read(entry.path()).unwrap()))
            .collect();
        files.sort();
        files
    }
}

#[test]
fn files_are_judged_by_their_line_endings() {
    let data = |middle: &[u8]| [&[0, 1, 2, 3, 4, 5], middle, &[6, 7, 8]].concat();
    assert_eq!(judge(&data(b"\r\na\r\nb\r\n")), Verdict::Damaged);
    assert_eq!(judge(&data(b"\r\na\r\nb\r\n\n")), Verdict::Healthy);
    assert_eq!(judge(&data(b"\r\na\r\nb\r\n\rc")), Verdict::Healthy);
    assert_eq!(judge(&data(b"\r\na\r\n")), Verdict::CannotTell);
    assert_eq!(judge(b"Read me.\r\nTwo.\r\nThree.\r\n"), Verdict::Text);
    // What was read ends inside a pair.
    assert_eq!(
        judge(&[&data(b"\r\na\r\nb\r\n")[..], b"\r"].concat()),
        Verdict::Damaged
    );
}

#[test]
fn a_damaged_game_plays_from_a_repaired_copy_and_is_never_changed() {
    let healthy = separate();
    let lab = Lab::new(&healthy);
    let before = lab.bytes();
    let found = lab.assess();
    assert_eq!(found.outcome, Outcome::Repaired);
    assert!(!found.recognised);
    assert_eq!(
        found.game,
        Some(("agi:quest".into(), "Little Quest (1.0/DOS/English)".into()))
    );
    // Only the file ScummVM checks is called the original.
    assert_eq!(found.count(Grade::Exact), 1);
    assert_eq!(found.rebuilt[0], ("LOGDIR".into(), Grade::Exact));
    assert_eq!(found.count(Grade::Uncertain), 0);

    let folder = lab.repaired().unwrap();
    for (name, bytes) in &healthy.files {
        assert_eq!(std::fs::read(folder.join(name)).unwrap(), *bytes, "{name}");
    }
    assert!(folder.join("VOL.0").is_symlink());
    assert!(!folder.join("LOGDIR").is_symlink());

    // Deleted by the player or a clean-up: made again, the same.
    std::fs::remove_dir_all(folder.parent().unwrap()).unwrap();
    assert_eq!(lab.repaired(), Some(folder.clone()));
    assert_eq!(
        std::fs::read(folder.join("LOGDIR")).unwrap(),
        healthy.files["LOGDIR"]
    );
    assert_eq!(lab.bytes(), before);
    assert_eq!(
        detect_game(&lab.game, &lab.scummvm).unwrap().game_id,
        "quest"
    );
    assert!(lab.root.path().exists());
}

#[test]
fn play_is_handed_the_repaired_copy() {
    let lab = Lab::new(&separate());
    let command = crate::launch::preflight_scummvm_launch(&crate::launch::ScummVmLaunchRequest {
        selected_game_folder: lab.game.clone(),
        expected_game_key: "agi:quest".into(),
        expected_executable: lab.scummvm.clone(),
        trainer: None,
        offered_content: None,
    })
    .unwrap();
    assert_eq!(command.arguments[1], lab.repaired().unwrap().as_os_str());
    assert!(Path::new(&command.arguments[1]).starts_with(&lab.place));
    assert_eq!(command.arguments[2], "agi:quest");
}

#[test]
fn play_starts_the_game_itself_when_the_cache_cannot_be_made() {
    let lab = Lab::new(&separate());
    let blocked = lab.root.path().join("not-a-folder");
    std::fs::write(&blocked, b"").unwrap();
    prepared::TEST_PLACE.with_borrow_mut(|held| *held = Some(blocked.join("cache")));
    assert!(prepared::play_folder().is_err());
    let start = folder_to_start(&lab.game, &lab.scummvm).unwrap();
    assert_eq!(start.folder, lab.game);
    assert_eq!(start.repaired, None);
}

#[test]
fn a_guess_waits_for_the_player() {
    let mut healthy = separate();
    // Nothing in the game says whether it is "Orb-" or "Orb*".
    healthy.files.insert(
        "OBJECT".into(),
        objects(&[("?", 0), ("ab", 0), ("Orb on a Stick*", 0)]),
    );
    let mut lab = Lab::new(&healthy);
    let sign = |bytes: &[u8]| super::line_endings::copied_as_text(bytes) != bytes;
    if !sign(&healthy.files["OBJECT"]) {
        // The sign has to fall on a line ending for this to test anything.
        for filler in ["abc", "abcd", "abcde", "abcdef", "abcdefg", "abcdefgh"] {
            healthy.files.insert(
                "OBJECT".into(),
                objects(&[("?", 0), (filler, 0), ("Orb on a Stick*", 0)]),
            );
            if sign(&healthy.files["OBJECT"]) {
                break;
            }
        }
        lab = Lab::new(&healthy);
    }
    assert!(sign(&healthy.files["OBJECT"]));
    let found = lab.assess();
    assert_eq!(found.outcome, Outcome::CanTry, "{found:?}");
    assert_eq!(lab.repaired(), None);
    assert_eq!(
        detect_game(&lab.game, &lab.scummvm),
        Err(ScummVmDetectionError::DamagedFiles)
    );
    allow_uncertain(&lab.game, &lab.scummvm, true).unwrap();
    assert!(lab.repaired().is_some());
    assert!(detect_game(&lab.game, &lab.scummvm).is_ok());
    // Another file, another decision.
    std::fs::write(lab.game.join("NOTES.DOC"), b"new").unwrap();
    assert_eq!(lab.repaired(), None);
}

#[test]
fn a_copy_scummvm_refuses_is_never_offered_as_repaired() {
    let lab = Lab::new(&separate());
    std::fs::write(lab.scummvm.with_file_name("refuse"), b"").unwrap();
    assert_eq!(lab.assess().outcome, Outcome::Illegitimate);
    assert_eq!(lab.repaired(), None);
    allow_uncertain(&lab.game, &lab.scummvm, true).unwrap();
    assert_eq!(lab.repaired(), None);
    let left = std::fs::read_dir(&lab.place).unwrap().flatten();
    assert!(
        left.map(|entry| entry.file_name())
            .all(|name| name.to_string_lossy().starts_with("check-"))
    );
}

#[test]
fn another_engines_damaged_files_are_only_explained() {
    let lab = Lab::new(&separate());
    let game = lab.root.path().join("games/other");
    std::fs::create_dir(&game).unwrap();
    std::fs::write(game.join("GAMEPC"), b"\0\x01\x02\r\n\x03\r\n\x04\r\n\x05").unwrap();
    let found = assess_in(&lab.place, &game, &lab.scummvm).unwrap();
    assert_eq!(found.outcome, Outcome::OnlyReplace);
    assert_eq!(found.damaged, ["GAMEPC"]);
    std::fs::write(game.join("GAMEPC"), b"\0\x01\x02\r\n\x03\r\n\x04").unwrap();
    let found = assess_in(&lab.place, &game, &lab.scummvm).unwrap();
    assert_eq!(found.outcome, Outcome::CannotTell);
}

#[test]
fn the_healthy_copy_is_found_by_its_bytes_not_its_name() {
    let root = tempfile::tempdir().unwrap();
    let folder = |name: &str, files: &[(&str, &[u8])]| {
        let folder = root.path().join(name);
        std::fs::create_dir(&folder).unwrap();
        for (name, bytes) in files {
            std::fs::write(folder.join(name), bytes).unwrap();
        }
        folder
    };
    let healthy: &[u8] = b"\0\x01\n\x02\r\x03\r\n\x04";
    let hurt: &[u8] = b"\0\x01\r\n\x02\r\n\x03\r\n\x04";
    let damaged = folder("wizard", &[("GAMEPC", hurt)]);
    let other = folder("wizard (CD)", &[("GAMEPC", b"\0\x01\n\x02\n\x03\n\x05")]);
    let same_damage = folder("copy", &[("GAMEPC", hurt)]);
    let twin = folder("Something Else", &[("gamepc", healthy), ("MORE.DAT", b"x")]);
    let names = ["GAMEPC".to_owned()];
    let found = |candidates: &[PathBuf]| healthy_copy(&damaged, &names, candidates);
    let wrong = [damaged.clone(), other, same_damage];
    assert_eq!(found(&wrong), None);
    let mut all = wrong.to_vec();
    all.push(twin.clone());
    assert_eq!(found(&all), Some(twin));
}

#[test]
fn a_scan_lists_a_damaged_game_by_its_real_name() {
    let lab = Lab::new(&separate());
    let names = std::collections::BTreeSet::from([lab.game.clone()]);
    let found = damaged_games(names.clone(), &lab.scummvm, &|| false);
    assert_eq!(
        found.games,
        [(
            lab.game.clone(),
            Some("Little Quest (1.0/DOS/English)".into())
        )]
    );
    let late = damaged_games(names, &lab.scummvm, &|| true);
    assert!(late.games.is_empty());
    assert_eq!(late.undecided, [lab.game.clone()]);
}

/// `EMUWIZ_DAMAGED_GAMES=<folder of copies> EMUWIZ_SCUMMVM=<program>`, inside
/// `emu-sandbox` (HOME is a scratch folder). What each real game is told.
#[test]
#[ignore = "by hand, on copies of real games"]
fn by_hand() {
    let games = PathBuf::from(std::env::var_os("EMUWIZ_DAMAGED_GAMES").unwrap());
    let scummvm = PathBuf::from(std::env::var_os("EMUWIZ_SCUMMVM").unwrap());
    let mut folders: Vec<PathBuf> = std::fs::read_dir(games)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    folders.sort();
    for folder in &folders {
        let found = assess(folder, &scummvm).unwrap();
        let twin = healthy_copy(folder, &found.damaged, &folders);
        println!(
            "{}\n  {found:?}\n  healthy copy: {twin:?}",
            folder.display()
        );
    }
}

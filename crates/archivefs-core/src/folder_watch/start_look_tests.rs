use super::*;
use std::fs;

struct Fixture {
    _dir: tempfile::TempDir,
    games: PathBuf,
    memory: WatchMemory,
}

/// `games/snes` with a game of its own and three folders holding one each,
/// and `games/gba`.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let games = root.join("games");
    for folder in ["snes/a", "snes/b/inner", "snes/c", "gba"] {
        fs::create_dir_all(games.join(folder)).unwrap();
        fs::write(games.join(folder).join("game.zip"), "game").unwrap();
    }
    fs::write(games.join("snes/top.zip"), "game").unwrap();
    Fixture {
        memory: WatchMemory::beside(&root.join("library.sqlite3")),
        games,
        _dir: dir,
    }
}

impl Fixture {
    fn look(&self) -> StartLook {
        let source = Source {
            path: self.games.clone(),
            systems: vec![self.games.join("gba"), self.games.join("snes")],
            files: Vec::new(),
        };
        let stop = AtomicBool::new(false);
        find(vec![source], Some(&self.memory), &PathGate::new(), &stop)
    }
    fn paths(&self, look: &[PathBuf]) -> Vec<String> {
        look.iter()
            .map(|path| {
                let path = path.strip_prefix(&self.games).unwrap();
                path.display().to_string()
            })
            .collect()
    }
}

#[test]
fn only_folders_that_changed_since_the_last_completed_look_are_looked_at() {
    let f = fixture();
    let first = f.look();
    assert_eq!(
        f.paths(&first.paths),
        ["gba", "snes", "snes/a", "snes/b", "snes/b/inner", "snes/c"],
        "never looked at"
    );
    // Not completed: nothing is taken as seen.
    assert_eq!(f.look().paths, first.paths);
    first.remember(&f.memory, &Arrived::default());
    assert!(f.look().paths.is_empty(), "nothing changed");

    fs::write(f.games.join("snes/b/inner/new.zip"), "game").unwrap();
    let second = f.look();
    assert_eq!(f.paths(&second.paths), ["snes/b/inner"]);
    assert_eq!(f.paths(&second.skip), ["snes/a", "snes/c"]);
    second.remember(&f.memory, &Arrived::default());
    assert!(f.look().paths.is_empty());

    // A whole folder moved in is found with what is below it.
    fs::rename(f.games.join("gba"), f.games.join("snes/a/gba")).unwrap();
    fs::create_dir(f.games.join("gba")).unwrap();
    assert_eq!(f.paths(&f.look().paths), ["gba", "snes/a", "snes/a/gba"]);
}

#[test]
fn storage_that_goes_and_comes_back_is_not_looked_at_as_a_whole() {
    let f = fixture();
    f.look().remember(&f.memory, &Arrived::default());
    let away = f.games.with_file_name("away");
    fs::rename(f.games.join("snes"), &away).unwrap();
    f.look().remember(&f.memory, &Arrived::default());
    fs::rename(&away, f.games.join("snes")).unwrap();
    // Renaming touched the folder itself; the ones below did not change.
    assert_eq!(f.paths(&f.look().paths), ["snes"]);
}

#[test]
fn a_folder_that_did_not_answer_or_has_an_odd_name_is_not_forgotten() {
    use std::os::unix::ffi::OsStrExt;
    let f = fixture();
    let mut first = f.look();
    // As when the drive stopped answering before this folder's turn.
    first.times.insert(f.games.join("snes/b/inner"), LOOK_AGAIN);
    first.remember(&f.memory, &Arrived::default());
    let again = f.look();
    assert_eq!(f.paths(&again.paths), ["snes/b/inner"]);
    again.remember(&f.memory, &Arrived::default());
    assert!(f.look().paths.is_empty());

    let odd = std::ffi::OsStr::from_bytes(b"odd \xff");
    let odd = f.games.join("gba").join(odd);
    fs::create_dir(&odd).unwrap();
    f.look().remember(&f.memory, &Arrived::default());
    fs::write(odd.join("new.zip"), "game").unwrap();
    assert!(f.look().paths.contains(&odd));
}

#[test]
fn what_was_still_changing_refused_or_not_whole_is_looked_at_again() {
    let f = fixture();
    let look = f.look();
    let arrived = Arrived {
        fresh: vec![f.games.join("snes/a/game.zip")],
        unfinished: vec![f.games.join("snes/c/game.zip")],
        ..Arrived::default()
    };
    look.remember(&f.memory, &arrived);
    let again = f.look();
    assert_eq!(f.paths(&again.paths), ["snes/a"]);
    again.remember(&f.memory, &Arrived::default());
    // Finished in place: the folder itself does not change.
    fs::write(f.games.join("snes/c/game.zip"), "the whole game").unwrap();
    let grown = f.look();
    assert_eq!(f.paths(&grown.paths), ["snes/c"]);
    grown.remember(&f.memory, &Arrived::default());
    assert!(f.look().paths.is_empty());

    fs::write(f.games.join("gba/new.zip"), "game").unwrap();
    let refused = Arrived {
        refused: vec![(f.games.clone(), "another drive".into())],
        ..Arrived::default()
    };
    f.look().remember(&f.memory, &refused);
    assert_eq!(f.paths(&f.look().paths), ["gba"]);
}

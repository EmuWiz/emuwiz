use super::*;
use crate::library_cleanup::folders::{folder_cleanups, undo_folder_cleanup};
use crate::scummvm_detection::TEST_EXECUTABLE;
use crate::{Config, scan_and_persist};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// A ScummVM that names every folder with a `queen.1c` in it, or none.
fn scummvm(dir: &Path, name: &str, knows: bool) -> PathBuf {
    let program = dir.join(name);
    let test = if knows { "-e \"$d/queen.1c\"" } else { "1 = 2" };
    let text = format!(
        r#"#!/bin/sh
for a in "$@"; do case "$a" in --path=*) p="${{a#--path=}}";; --version) echo "ScummVM 2.8.0 (test)"; exit 0;; esac; done
rows() {{
  find "$p" -type d | sort | while read -r d; do
    [ {test} ] && printf '%-30s %-58s %s\n' 'queen:queen' 'Flight of the Amazon Queen (CD/DOS/English)' "$d"
  done
}}
out=$(rows)
if [ -z "$out" ]; then echo "WARNING: ScummVM could not find any game in $p"; exit 0; fi
printf '%-30s %-58s %s\n' GameID Description 'Full Path'
printf '%-30s %-58s %s\n' '------------------------------' '----------------------------------------------------------' '---------'
echo "$out"
"#
    );
    fs::write(&program, text).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    program
}

struct Lab {
    dir: tempfile::TempDir,
    db: Database,
    config: Config,
    places: Places,
}

impl Lab {
    fn scan(&mut self, program: &Path) {
        TEST_EXECUTABLE.with(|c| *c.borrow_mut() = Some(program.to_path_buf()));
        let scanned = scan_and_persist(&mut self.db, &self.config, "test");
        TEST_EXECUTABLE.with(|c| *c.borrow_mut() = None);
        scanned.unwrap();
    }

    fn join(&mut self) -> Option<FolderCleanup> {
        join_after_scan(
            &mut self.db,
            &PathGate::new(),
            &self.places,
            &AtomicBool::new(false),
        )
        .unwrap()
    }

    /// What is listed, by the end of its path, with its id.
    fn listed(&self) -> Vec<(String, i64)> {
        let root = self.places.library_roots[0].clone();
        let mut listed: Vec<(String, i64)> = self
            .db
            .load_archives()
            .unwrap()
            .into_iter()
            .inspect(|row| assert!(row.last_verified_missing_at.is_none(), "{row:?}"))
            .map(|row| {
                let at = row.absolute_path.strip_prefix(&root).unwrap();
                (at.display().to_string(), row.id)
            })
            .collect();
        listed.sort();
        listed
    }

    fn names(&self) -> Vec<String> {
        self.listed().into_iter().map(|(name, _)| name).collect()
    }
}

/// A game folder with two files that were listed before ScummVM was asked, and
/// one file outside every game.
fn lab() -> (Lab, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let games = root.join("games");
    for (name, bytes) in [
        ("scummvm/Queen/queen.1c", "the game"),
        ("scummvm/Queen/bonus.gba", "bonus"),
        ("scummvm/Queen/extra/more.gba", "more"),
        ("scummvm/Queen2.gba", "no part of it"),
    ] {
        let path = games.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    let mut lab = Lab {
        db: Database::open_or_create(root.join("library.sqlite3")).unwrap(),
        config: Config {
            configured_source_roots: None,
            source_folders: vec![games.clone()],
            mount_root: root.join("mounts"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        },
        places: Places {
            library_roots: vec![games],
            protected: Vec::new(),
            journal_dir: root.join("journals"),
        },
        dir,
    };
    let none = scummvm(lab.dir.path(), "scummvm-none", false);
    lab.scan(&none);
    assert_eq!(
        lab.names(),
        [
            "scummvm/Queen/bonus.gba",
            "scummvm/Queen/extra/more.gba",
            "scummvm/Queen2.gba"
        ]
    );
    assert!(lab.join().is_none(), "no game is known yet");
    let knows = scummvm(lab.dir.path(), "scummvm", true);
    (lab, knows)
}

#[test]
fn files_listed_on_their_own_join_their_game_and_undo_puts_them_back() {
    let (mut lab, knows) = lab();
    let before = lab.listed();
    let favourites = lab.db.favourites_collection_id().unwrap();
    lab.db
        .add_game_to_collection(favourites, before[0].1)
        .unwrap();
    lab.scan(&knows);
    assert_eq!(lab.names().len(), 4, "the game beside its files");

    let done = lab.join().expect("there is something to join");
    assert_eq!((done.combined, done.stopped), (2, None));
    assert_eq!(lab.names(), ["scummvm/Queen", "scummvm/Queen2.gba"]);
    let game = lab.listed()[0].1;
    let favourite = |lab: &Lab| -> Vec<Option<i64>> {
        let all = lab.db.load_game_collections().unwrap();
        let found = all.into_iter().find(|one| one.id == favourites).unwrap();
        found
            .items
            .iter()
            .map(|item| item.resolved_archive_id)
            .collect()
    };
    assert_eq!(
        favourite(&lab),
        [Some(game)],
        "the favourite is the game now"
    );
    let run = folder_cleanups(lab.db.path()).remove(0);
    assert!(run.scummvm_parts && run.automatic && !run.undone);

    // A later scan adds none of them again, whether ScummVM answers or not.
    lab.scan(&knows);
    assert!(lab.join().is_none());
    let broken = lab.dir.path().join("scummvm-broken");
    fs::write(&broken, "#!/bin/sh\nexit 3\n").unwrap();
    fs::set_permissions(&broken, fs::Permissions::from_mode(0o755)).unwrap();
    lab.scan(&broken);
    assert_eq!(lab.names(), ["scummvm/Queen", "scummvm/Queen2.gba"]);

    undo_folder_cleanup(
        &mut lab.db,
        &lab.places,
        &done.receipt,
        &AtomicBool::new(false),
    )
    .unwrap();
    let back = lab.listed();
    assert!(before.iter().all(|entry| back.contains(entry)), "{back:?}");
    assert_eq!(favourite(&lab), [Some(before[0].1)]);
    lab.scan(&knows);
    assert!(lab.join().is_none(), "what was put back stays");
    assert_eq!(lab.names().len(), 4);
}

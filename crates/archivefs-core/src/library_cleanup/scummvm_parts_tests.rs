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

/// A Game Boy Advance game: a header with the fixed value and its own check.
fn gba_game() -> Vec<u8> {
    let mut rom = vec![0u8; 0x8000];
    rom[0xA0..0xAC].copy_from_slice(b"OWN GAME\0\0\0\0");
    rom[0xAC..0xB2].copy_from_slice(b"AOGE01");
    rom[0xB2] = 0x96;
    rom[0xBD] = crate::gba_header_evidence::compute_complement_check(&rom).unwrap();
    rom
}

/// [`lab`] with the library knowing the game, and these files written over or
/// beside its two data files before the first scan.
fn lab_with(files: &[(&str, Vec<u8>)]) -> Lab {
    let (mut lab, knows) = lab();
    for (name, bytes) in files {
        fs::write(lab.places.library_roots[0].join(name), bytes).unwrap();
    }
    let none = lab.dir.path().join("scummvm-none");
    lab.scan(&none);
    lab.scan(&knows);
    lab
}

fn id_of(lab: &Lab, name: &str) -> i64 {
    let listed = lab.listed();
    let found = listed.iter().find(|(listed, _)| listed == name);
    found.unwrap_or_else(|| panic!("{name}: {listed:?}")).1
}

/// `known` tells the library something about `bonus.gba`. That entry then
/// stays, the ordinary data file beside it still joins the game.
fn stays_when(known: impl FnOnce(&mut Lab, i64)) -> Lab {
    let mut lab = lab_with(&[]);
    let own = id_of(&lab, "scummvm/Queen/bonus.gba");
    known(&mut lab, own);
    let done = lab.join().expect("the data file joins");
    assert_eq!(done.combined, 1);
    assert_eq!(
        lab.names(),
        [
            "scummvm/Queen",
            "scummvm/Queen/bonus.gba",
            "scummvm/Queen2.gba"
        ]
    );
    assert_eq!(id_of(&lab, "scummvm/Queen/bonus.gba"), own);
    assert!(lab.join().is_none(), "and it stays");
    lab
}

fn dat_row(lab: &Lab, id: i64, state: &str) {
    lab.db
        .connection_for_tests()
        .execute(
            "INSERT INTO library_dat_identities (archive_id, dat_source_id, verification_state, \
             completeness, audited_at, facts_json, created_at, updated_at) \
             VALUES (?1, 'a-dat', ?2, 'complete', 't', x'7b7d', 't', 't')",
            rusqlite::params![id, state],
        )
        .unwrap();
}

#[test]
fn a_game_a_catalogue_names_stays_a_game_of_its_own() {
    stays_when(|lab, id| dat_row(lab, id, "verified_single_match"));
}

#[test]
fn a_file_no_catalogue_knows_still_joins_its_game() {
    let mut lab = lab_with(&[]);
    let id = id_of(&lab, "scummvm/Queen/bonus.gba");
    dat_row(&lab, id, "no_match");
    assert_eq!(lab.join().unwrap().combined, 2);
}

#[test]
fn a_game_of_another_system_stays_a_game_of_its_own() {
    stays_when(|lab, id| {
        lab.db
            .assign_platform(id, Some("Game Boy Advance"), "manual")
            .unwrap();
    });
}

#[test]
fn a_game_the_person_named_stays_a_game_of_its_own() {
    use crate::database::library_titles::{TitleOrigin, TitleRequest};
    let lab = stays_when(|lab, id| {
        let receipts = lab.db.path().parent().unwrap().join("title-changes");
        let row = lab.db.load_archives().unwrap();
        let row = row.into_iter().find(|row| row.id == id).unwrap();
        let done = lab
            .db
            .apply_title_changes(
                &receipts,
                &[TitleRequest {
                    path: row.absolute_path,
                    seen_title: row.display_name,
                    new_title: "My Own Game".into(),
                    origin: TitleOrigin::Manual,
                }],
            )
            .unwrap();
        assert_eq!(done.changed, 1, "{:?}", done.skipped);
    });
    let own = id_of(&lab, "scummvm/Queen/bonus.gba");
    let rows = lab.db.load_archives().unwrap();
    let titled = |id: i64| &rows.iter().find(|row| row.id == id).unwrap().display_name;
    assert_eq!(titled(own), "My Own Game");
    assert_ne!(titled(id_of(&lab, "scummvm/Queen")), "My Own Game");
}

/// ScreenScraper's details of the one file never become the game's, and are
/// not lost: the entry they belong to keeps them.
#[test]
fn screenscraper_details_stay_with_their_entry_and_never_reach_the_game() {
    let details = |lab: &Lab| -> Vec<(i64, Vec<u8>)> {
        lab.db
            .connection_for_tests()
            .prepare(
                "SELECT archive_id, CAST(values_json AS BLOB) FROM screenscraper_enrichments \
                 ORDER BY archive_id",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap()
    };
    for the_game_has_its_own in [false, true] {
        let mut before = Vec::new();
        let lab = stays_when(|lab, id| {
            let mut add = vec![(id, "the file's")];
            if the_game_has_its_own {
                add.push((id_of(lab, "scummvm/Queen"), "the game's own"));
            }
            for (id, values) in add {
                lab.db
                    .connection_for_tests()
                    .execute(
                        "INSERT INTO screenscraper_enrichments \
                         (archive_id, values_json, receipt_json, updated_at) \
                         VALUES (?1, ?2, x'00', 't')",
                        rusqlite::params![id, values.as_bytes()],
                    )
                    .unwrap();
            }
            before = details(lab);
        });
        assert_eq!(details(&lab), before);
        assert_eq!(before.len(), 1 + usize::from(the_game_has_its_own));
    }
}

/// The folder name makes the system ScummVM, so only the contents tell.
#[test]
fn a_cartridge_with_its_own_header_stays_loose_zipped_or_linked() {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("own.gba", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut zip, &gba_game()).unwrap();
    let zipped = zip.finish().unwrap().into_inner();
    let mut lab = lab_with(&[
        ("scummvm/Queen/bonus.gba", gba_game()),
        ("scummvm/Queen/own.zip", zipped),
        // Endings of other systems' games, as real ScummVM games have them.
        ("scummvm/Queen/palette.col", vec![0, 30, 30, 0]),
        ("scummvm/Queen/a.st", vec![0xe4, 0, 0, 0, 0x92, 0x39]),
    ]);
    for name in ["bonus.gba", "own.zip"] {
        let id = id_of(&lab, &format!("scummvm/Queen/{name}"));
        let rows = lab.db.load_archives().unwrap();
        let row = rows.iter().find(|row| row.id == id).unwrap();
        assert_eq!(row.platform.as_deref(), Some("ScummVM"), "{name}");
    }
    lab.join().expect("the data files join");
    assert_eq!(
        lab.names(),
        [
            "scummvm/Queen",
            "scummvm/Queen/bonus.gba",
            "scummvm/Queen/own.zip",
            "scummvm/Queen2.gba"
        ]
    );

    let link = lab.dir.path().join("link.gba");
    let own = lab.places.library_roots[0].join("scummvm/Queen/bonus.gba");
    std::os::unix::fs::symlink(own, &link).unwrap();
    let gate = PathGate::new();
    let judged = |path: &Path| {
        let path = path.to_path_buf();
        gate.ask_while_progressing(&path.clone(), move |progress| {
            is_a_data_file(&path, progress)
        })
    };
    assert_eq!(judged(&link), Some(false), "judged by what it leads to");
    assert_eq!(judged(&lab.dir.path().join("gone.gba")), Some(false));
}

/// Every later scan goes on listing what stays, whether ScummVM answers or
/// not: with its own system, and never as missing.
#[test]
fn what_stays_is_still_listed_with_its_system_after_every_later_scan() {
    // A scan takes the system of a Wii disc from its header, whatever its
    // folder is called.
    let mut wii = vec![0u8; 64];
    wii[0x18..0x1c].copy_from_slice(&[0x5d, 0x1c, 0x9e, 0xa3]);
    let mut lab = lab_with(&[
        ("scummvm/Queen/bonus.gba", gba_game()),
        ("scummvm/Queen/own.iso", wii),
        ("scummvm/Queen/listed.gba", b"in a catalogue".to_vec()),
    ]);
    dat_row(
        &lab,
        id_of(&lab, "scummvm/Queen/listed.gba"),
        "verified_single_match",
    );
    let kept = ["bonus.gba", "listed.gba", "own.iso"].map(|name| format!("scummvm/Queen/{name}"));
    let ids: Vec<i64> = kept.iter().map(|name| id_of(&lab, name)).collect();
    let system = |lab: &Lab, id: i64| {
        let rows = lab.db.load_archives().unwrap();
        rows.into_iter().find(|row| row.id == id).unwrap().platform
    };
    assert_eq!(system(&lab, ids[2]).as_deref(), Some("Wii"));
    lab.join().expect("more.gba joins");

    let broken = lab.dir.path().join("scummvm-broken");
    fs::write(&broken, "#!/bin/sh\nexit 3\n").unwrap();
    fs::set_permissions(&broken, fs::Permissions::from_mode(0o755)).unwrap();
    for program in ["scummvm", "scummvm-broken", "scummvm"] {
        let program = lab.dir.path().join(program);
        lab.scan(&program);
        assert!(lab.join().is_none(), "{program:?}");
        // `listed` refuses an entry marked missing.
        assert_eq!(
            lab.names(),
            [
                "scummvm/Queen",
                "scummvm/Queen/bonus.gba",
                "scummvm/Queen/listed.gba",
                "scummvm/Queen/own.iso",
                "scummvm/Queen2.gba"
            ]
        );
        for (name, id) in kept.iter().zip(&ids) {
            assert_eq!(id_of(&lab, name), *id);
        }
        assert_eq!(system(&lab, ids[2]).as_deref(), Some("Wii"), "{program:?}");
    }
    // A file that is new in the folder gets no entry of its own.
    fs::write(
        lab.places.library_roots[0].join("scummvm/Queen/new.gba"),
        gba_game(),
    )
    .unwrap();
    let knows = lab.dir.path().join("scummvm");
    lab.scan(&knows);
    assert_eq!(lab.names().len(), 5);
}

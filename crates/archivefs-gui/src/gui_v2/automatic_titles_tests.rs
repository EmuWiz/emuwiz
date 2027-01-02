use super::*;
use archivefs_core::dat::model::DatGameEntry;
use archivefs_core::dat::title_without_read::{INSIDE_THE_IMAGE, TitleWithoutRead};
use archivefs_core::library_titles::title_receipts;
use archivefs_core::{Config, Database, scan_and_persist};
use std::cell::{Cell, RefCell};

struct Fixture {
    root: tempfile::TempDir,
    config: Config,
    list_read: Cell<usize>,
    backups: Cell<usize>,
    playing: RefCell<Option<String>>,
}

fn fixture(games: &[&str]) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("games");
    std::fs::create_dir(&source).unwrap();
    for game in games {
        std::fs::write(source.join(game), game.as_bytes()).unwrap();
    }
    let f = Fixture {
        config: Config {
            source_folders: vec![source],
            mount_root: root.path().join("mount"),
            ratarmount_bin: "ratarmount".to_string(),
            master_rom_root: None,
            configured_source_roots: None,
        },
        root,
        list_read: Cell::new(0),
        backups: Cell::new(0),
        playing: RefCell::new(None),
    };
    f.scan();
    f
}

impl Fixture {
    fn database(&self) -> PathBuf {
        self.root.path().join("library.sqlite3")
    }
    fn receipts(&self) -> PathBuf {
        self.root.path().join("title-changes")
    }
    fn scan(&self) {
        let mut database = Database::open_or_create(self.database()).unwrap();
        scan_and_persist(&mut database, &self.config, "test").unwrap();
    }
    /// The library as a load shows it: `.zip` are arcade sets, `.lha` Amiga
    /// images with a title inside.
    fn library(&self, inside: &[(&str, &str)]) -> Library {
        let database = Database::open_read_only(self.database()).unwrap();
        let mut archives = database.load_archives().unwrap();
        for archive in &mut archives {
            let zip = archive
                .absolute_path
                .extension()
                .is_some_and(|e| e == "zip");
            archive.platform = Some(if zip { "Arcade" } else { "Amiga" }.into());
        }
        let mut library = Library::new(archives);
        for game in &mut library.games {
            let name = game.archive.absolute_path.file_name().unwrap();
            if let Some((_, title)) = inside.iter().find(|(file, _)| name == *file) {
                game.know_title_without_read(TitleWithoutRead {
                    title: (*title).into(),
                    list: String::new(),
                    made_for: None,
                    source: INSIDE_THE_IMAGE,
                });
            }
        }
        judge(&mut library, TitleFacts::read(&self.receipts()));
        library
    }
    fn pass_with(
        &self,
        library: &Library,
        may_save: &dyn Fn() -> Result<(), String>,
        backup: &dyn Fn(&Path) -> Result<(), String>,
        give_way: bool,
    ) -> Result<Done, Left> {
        let arcade = |systems: &BTreeSet<String>| {
            self.list_read.set(self.list_read.get() + 1);
            let game = |name: &str, title: &str| DatGameEntry {
                name: name.into(),
                description: Some(title.into()),
                ..Default::default()
            };
            let titles = Arc::new(ArcadeTitles::from_games(
                "Test arcade list",
                &[
                    game("madeup", "Made Up Machine (World, set 1)"),
                    game("madeupa", "Made Up Machine (World, set 2)"),
                    game("later", "Later Machine"),
                ],
            ));
            (systems.iter())
                .map(|system| (system.clone(), Arc::clone(&titles)))
                .collect()
        };
        pass(
            library,
            &Around {
                database: &self.database(),
                receipts: &self.receipts(),
                arcade: &arcade,
                lists: &|| "lists".into(),
                may_save,
                backup,
                give_way: &AtomicBool::new(give_way),
                playing: &|| self.playing.borrow().clone(),
            },
        )
    }
    fn pass(&self, library: &Library) -> Done {
        let backup = |_: &Path| {
            self.backups.set(self.backups.get() + 1);
            Ok(())
        };
        self.pass_with(library, &|| Ok(()), &backup, false).unwrap()
    }
    fn titles(&self) -> Vec<String> {
        let database = Database::open_read_only(self.database()).unwrap();
        let mut archives = database.load_archives().unwrap();
        archives.sort_by(|a, b| a.absolute_path.cmp(&b.absolute_path));
        archives.into_iter().map(|a| a.display_name).collect()
    }
    fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files: Vec<_> = std::fs::read_dir(&self.config.source_folders[0])
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .map(|path| (path.clone(), std::fs::read(path).unwrap()))
            .collect();
        files.sort();
        files
    }
}

const INSIDE: [(&str, &str); 2] = [
    ("PuzzleTitans_v1.lha", "Something Else"),
    ("StuntRacer_v1.lha", "Stunt Racer"),
];

/// Owner: titles get better by themselves; file names, verification and what
/// is doubtful stay; what is undone does not come back.
#[test]
fn reliable_titles_are_set_by_themselves_and_an_undo_lasts() {
    let f = fixture(&[
        "PuzzleTitans_v1.lha",
        "StuntRacer_v1.lha",
        "madeup.zip",
        "madeupa.zip",
        "unlisted.zip",
    ]);
    let (before, files) = (f.titles(), f.files());
    let library = f.library(&INSIDE);
    let verified = library.games.iter().filter(|g| g.dat_exact.is_some());
    assert_eq!(verified.count(), 0);
    let done = f.pass(&library);
    assert_eq!(done.set.values().sum::<usize>(), 3);
    assert_eq!((done.set.len(), done.for_review), (2, 1), "one per system");
    let after = f.titles();
    assert_eq!(
        after[1..4],
        [
            "Stunt Racer",
            "Made Up Machine (World, set 1)",
            "Made Up Machine (World, set 2)"
        ]
    );
    assert_eq!((&after[0], &after[4]), (&before[0], &before[4]));
    assert_eq!(f.files(), files, "no file changed");
    assert_eq!((f.backups.get(), f.list_read.get()), (1, 1));

    // Everywhere the library is shown, searched or matched by title.
    let library = f.library(&INSIDE);
    let game = |library: &Library, file: &str| {
        let named = |g: &&Game| g.archive.absolute_path.ends_with(file);
        library.games.iter().find(named).unwrap().clone()
    };
    let arcade = game(&library, "madeup.zip");
    assert!(arcade.search.contains("made up machine"));
    assert!(arcade.list_title().starts_with("Made Up Machine"));
    assert!(!arcade.has_current_dat_verification() && !arcade.identified);
    let from = library
        .title_facts
        .source_of(arcade.archive.id, &arcade.title);
    assert!(from.unwrap().contains("Test arcade list"));
    let doubtful = game(&library, "PuzzleTitans_v1.lha");
    assert_eq!(doubtful.title_to_read(), before[0]);
    assert_eq!(doubtful.title_doubt, Some(TitleDoubt::Differs));

    // Nothing new: nothing is set and the large list is not read again.
    assert!(f.pass(&library).set.is_empty());
    assert_eq!(f.list_read.get(), 1);

    // Undone stays undone, through a scan, later passes and a new game.
    let mut database = Database::open_or_create(f.database()).unwrap();
    for receipt in title_receipts(&f.receipts()) {
        database
            .undo_title_changes(&f.receipts(), &receipt.id)
            .unwrap();
    }
    drop(database);
    assert_eq!(f.titles(), before);
    std::fs::write(f.config.source_folders[0].join("later.zip"), b"new").unwrap();
    f.scan();
    let library = f.library(&INSIDE);
    assert_eq!(
        game(&library, "StuntRacer_v1.lha").title_doubt,
        Some(TitleDoubt::Undone)
    );
    let done = f.pass(&library);
    assert_eq!(done.set.values().sum::<usize>(), 1, "only the new game");
    assert!(f.titles().contains(&"Later Machine".to_owned()));
    assert!(!f.titles().contains(&"Stunt Racer".to_owned()));
}

#[test]
fn nothing_is_saved_beside_other_work_or_without_a_backup() {
    let f = fixture(&["madeup.zip"]);
    let before = f.titles();
    let library = f.library(&[]);
    let (fine, refused) = (|| Ok(()), || Err("another EmuWiz".to_owned()));
    let (made, full) = (
        |_: &Path| Ok(()),
        |_: &Path| Err("the disk is full".to_owned()),
    );
    for held in [
        f.pass_with(&library, &fine, &made, true),
        f.pass_with(&library, &refused, &made, false),
    ] {
        assert!(matches!(held, Err(Left::Later(_))), "{held:?}");
    }
    let held = f.pass_with(&library, &fine, &full, false);
    assert!(matches!(held, Err(Left::NoBackup(_))), "{held:?}");
    assert_eq!(f.titles(), before);
    assert!(title_receipts(&f.receipts()).is_empty());
    // Somebody plays: nothing is saved, and no backup is made.
    *f.playing.borrow_mut() = Some("RetroArch".into());
    let lists_read = f.list_read.get();
    let backup = |_: &Path| -> Result<(), String> { panic!("no backup beside a game") };
    let held = f.pass_with(&library, &fine, &backup, false);
    assert!(matches!(&held, Err(Left::Later(why)) if why.contains("RetroArch")));
    assert_eq!(f.titles(), before);
    assert_eq!(f.list_read.get(), lists_read, "nor is the large list read");
    *f.playing.borrow_mut() = None;
    // Asked again later, it does what was due.
    assert_eq!(f.pass(&library).set.len(), 1);
}

/// EmuWiz was closed after the titles were saved and before the change was
/// noted as done: the next pass finds it there and History offers its Undo.
#[test]
fn a_change_cut_off_at_its_end_gets_its_undo_back() {
    let f = fixture(&["madeup.zip"]);
    let before = f.titles();
    f.pass(&f.library(&[]));
    let id = title_receipts(&f.receipts())[0].id.clone();
    let file = f.receipts().join(format!("{id}.json"));
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("\"Applied\""));
    std::fs::write(&file, text.replace("\"Applied\"", "\"Applying\"")).unwrap();
    assert!(f.pass(&f.library(&[])).set.is_empty());
    assert_eq!(
        title_receipts(&f.receipts())[0].state,
        archivefs_core::library_titles::TitleState::Applied
    );
    Database::open_or_create(f.database())
        .unwrap()
        .undo_title_changes(&f.receipts(), &id)
        .unwrap();
    assert_eq!(f.titles(), before);
}

/// Put off after the library backup was made, the titles do not make another
/// one each time they are tried again.
#[test]
fn putting_the_titles_off_never_makes_a_second_backup() {
    let f = fixture(&["madeup.zip"]);
    let made = Cell::new(0);
    for _ in 0..3 {
        archivefs_core::dat::auto_identify::ensure_one_backup(
            &f.database(),
            "automatic-titles-backup",
            &|path| {
                made.set(made.get() + 1);
                archivefs_core::create_verified_library_backup(
                    path,
                    rules::AUTOMATIC_TITLES_BACKUP_PURPOSE,
                )
            },
        )
        .unwrap();
    }
    assert_eq!(made.get(), 1);
}

/// A record that cannot be read may say a title was undone: none is set.
#[test]
fn nothing_is_set_while_a_record_of_earlier_changes_cannot_be_read() {
    let f = fixture(&["madeup.zip"]);
    let before = f.titles();
    std::fs::create_dir_all(f.receipts()).unwrap();
    let broken = f.receipts().join("titles-1.json");
    std::fs::write(&broken, "{ cut off").unwrap();
    let held = f.pass_with(&f.library(&[]), &|| Ok(()), &|_| Ok(()), false);
    assert!(matches!(held, Err(Left::Failed(_))), "{held:?}");
    assert_eq!(f.titles(), before);
    std::fs::remove_file(&broken).unwrap();
    assert_eq!(f.pass(&f.library(&[])).set.len(), 1);
}

/// A verified game that is still shown by its file's name gets the title its
/// list gives it; its file, and that it is verified, stay as they are.
#[test]
fn a_verified_game_gets_the_title_its_list_gives() {
    let f = fixture(&[
        "Stunt Racer (EU).lha",
        "numbered.lha",
        "stnt.lha",
        "two names.lha",
    ]);
    let (before, files) = (f.titles(), f.files());
    let library = |f: &Fixture| {
        let mut library = f.library(&[]);
        for game in &mut library.games {
            let names: &[&str] = match game.archive.absolute_path.file_name().unwrap().to_str() {
                Some("numbered.lha") => &["0894 - Puzzle Titans (USA)", "Puzzle Titans (USA)"],
                Some("two names.lha") => &["One Name (Europe)", "Other Name (Europe)"],
                _ => &["Stunt Racer (Europe)"],
            };
            game.mark_dat_exact(Some("No-Intro"));
            game.verified_content = Some(Box::new(super::super::library::VerifiedContent {
                names: names.iter().map(|name| (*name).to_owned()).collect(),
                ..Default::default()
            }));
        }
        library
    };
    let shown = library(&f);
    let done = f.pass(&shown);
    assert_eq!(done.set.values().sum::<usize>(), 2);
    assert_eq!(done.for_review, 1, "two names");
    let after = f.titles();
    assert_eq!(after[1..3], ["Puzzle Titans (USA)", "Stunt Racer (Europe)"]);
    assert_eq!((&after[0], &after[3]), (&before[0], &before[3]));
    assert_eq!(f.files(), files);
    let shown = library(&f);
    let stnt = (shown.games.iter())
        .find(|game| game.archive.absolute_path.ends_with("stnt.lha"))
        .unwrap();
    assert!(stnt.has_current_dat_verification());
    let from = (shown.title_facts).source_of(stnt.archive.id, &stnt.title);
    assert_eq!(from, Some("its verified match in No-Intro"));
    // A proof that no longer holds gives nothing.
    let f = fixture(&["stnt.lha"]);
    let mut shown = library(&f);
    shown.games[0].dat_proof_invalidated = true;
    assert!(f.pass(&shown).set.is_empty());
}

/// An Undo that was cut off is finished before anything else, and said.
#[test]
fn a_cut_off_undo_is_finished_by_the_next_pass() {
    let f = fixture(&["madeup.zip"]);
    let before = f.titles();
    f.pass(&f.library(&[]));
    let id = title_receipts(&f.receipts())[0].id.clone();
    let file = f.receipts().join(format!("{id}.json"));
    let text = std::fs::read_to_string(&file).unwrap();
    let noted = text.replace("\"Applied\"", "\"Undone\",\n  \"unfinished\": true");
    assert_ne!(noted, text);
    std::fs::write(&file, noted).unwrap();
    let done = f.pass(&f.library(&[]));
    assert_eq!((done.put_back, done.set.len()), (1, 0));
    assert!(said(&done).unwrap().contains("interrupted"));
    assert_eq!(f.titles(), before);
    assert_eq!(
        f.pass(&f.library(&[])),
        Done {
            for_review: 1,
            ..Done::default()
        }
    );
}

#[test]
fn one_plain_sentence_says_what_changed_and_where_undo_is() {
    assert_eq!(said(&Done::default()), None);
    let done = |set: &[(&str, usize)]| Done {
        set: (set.iter()).map(|(s, n)| ((*s).to_owned(), *n)).collect(),
        for_review: 3,
        put_back: 0,
    };
    assert_eq!(
        said(&done(&[("Amiga", 2400), ("Arcade", 12345)])).unwrap(),
        "12,345 Arcade and 2,400 Amiga games now show their real titles. File names were not \
         changed. Undo is in History."
    );
    let many = [("A", 50), ("B", 7), ("C", 900), ("D", 30), ("E", 1000)];
    let many = said(&done(&many)).unwrap();
    assert!(many.starts_with("1,000 E, 900 C, 50 A and 37 other games now"));
    assert!(
        said(&done(&[("Arcade", 1)]))
            .unwrap()
            .starts_with("1 Arcade game now shows")
    );
}

#[test]
fn the_library_is_read_once_more_after_a_change_and_not_after_none() {
    let mut app = super::super::tests::fixture(&eframe::egui::Context::default());
    let job = |app: &mut super::super::App| {
        let id = app.activity.queue_with(
            "Giving games their real titles",
            super::super::routes::Route::BrowsePlay,
            super::super::activity::CancelPolicy::NotCancellable,
        );
        app.activity.start(id);
        id
    };
    let quiet = job(&mut app);
    app.automatic_titles_ended(quiet, Ok(Done::default()));
    assert!(!app.take_automatic_titles_reload() && app.notice.is_none());
    assert!(!app.activity.jobs.contains_key(&quiet));
    let held = job(&mut app);
    app.automatic_titles_ended(held, Err(Left::Later("a game is running".into())));
    assert!(app.automatic_titles.due && app.notice.is_none());
    let soon = app.automatic_titles.not_before.unwrap();
    let held = job(&mut app);
    app.automatic_titles_ended(held, Err(Left::NoBackup("the disk is full".into())));
    assert!(app.automatic_titles.due && app.notice.is_none());
    assert!(app.automatic_titles.not_before.unwrap() > soon + Duration::from_secs(3600));
    let changed = job(&mut app);
    let set = BTreeMap::from([("Arcade".to_owned(), 5)]);
    app.automatic_titles_ended(
        changed,
        Ok(Done {
            set,
            ..Done::default()
        }),
    );
    assert!(app.notice.as_ref().unwrap().message.contains("5 Arcade"));
    assert!(app.take_automatic_titles_reload());
    assert!(!app.take_automatic_titles_reload(), "once");
}

/// The window still shows the library from before the titles were set, and
/// the person undoes them while the next look is already under way.
#[test]
fn an_undo_during_a_look_stays_too() {
    let f = fixture(&["StuntRacer_v1.lha"]);
    let before = f.titles();
    let library = f.library(&INSIDE);
    assert_eq!(f.pass(&library).set.len(), 1);
    assert_ne!(f.titles(), before);
    let undo = || {
        let mut database = Database::open_existing(f.database()).unwrap();
        for receipt in title_receipts(&f.receipts()) {
            let _ = database.undo_title_changes(&f.receipts(), &receipt.id);
        }
        Ok(())
    };
    // Asked just before titles are saved, after the records were read.
    let done = f.pass_with(&library, &undo, &|_| Ok(()), false).unwrap();
    assert!(done.set.is_empty());
    assert_eq!(f.titles(), before);
}

/// The count and the checks wait for titles that can be set now, and never
/// for ones that cannot.
#[test]
fn nothing_waits_for_titles_that_cannot_be_set_now() {
    let now = Now {
        wanted: true,
        other_work: false,
        game_runs: false,
        count_stands_still: false,
    };
    assert!(go_first(now));
    for held in [
        Now {
            wanted: false,
            ..now
        },
        Now {
            other_work: true,
            ..now
        },
        Now {
            game_runs: true,
            ..now
        },
        Now {
            count_stands_still: true,
            ..now
        },
    ] {
        assert!(!go_first(held), "{held:?}");
    }
}

use super::*;

struct Lib {
    _temp: tempfile::TempDir,
    root: PathBuf,
    db: Database,
    db_path: PathBuf,
    store: PathBuf,
}

impl Lib {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        std::fs::create_dir_all(&root).unwrap();
        let db_path = temp.path().join("lib.sqlite3");
        let mut db = Database::open_or_create(&db_path).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let store = folders::store_path(&db_path);
        Lib {
            _temp: temp,
            root,
            db,
            db_path,
            store,
        }
    }

    fn game(&mut self, relative: &str, system: Option<(&str, &str)>) {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, relative.as_bytes()).unwrap();
        let folder = self.db.list_source_folders().unwrap()[0].id;
        let archive = crate::Archive::from_path_in_root(&path, &self.root).unwrap();
        let id = self
            .db
            .upsert_archive(folder, &self.root, &archive)
            .unwrap()
            .archive_id;
        if let Some((platform, source)) = system {
            self.db.assign_platform(id, Some(platform), source).unwrap();
        }
    }

    fn system_of(&self, relative: &str) -> Option<(String, String)> {
        let path = self.root.join(relative);
        self.db
            .all_folder_games()
            .unwrap()
            .into_iter()
            .find(|game| game.path == path)
            .unwrap()
            .current
    }

    fn look(&mut self) -> Option<Looked> {
        look_again_if_due(&mut self.db, &self.db_path, &self.store).unwrap()
    }
}

fn folder_alias(platform: &str) -> Option<(String, String)> {
    Some((platform.to_string(), "folder_alias".to_string()))
}

#[test]
fn a_folder_name_added_to_the_list_gives_its_games_a_system_once() {
    let mut lib = Lib::new();
    lib.game("dragon-32-slash-64/Game.cas", None);
    lib.game("commodore-cdtv-champion-collection/Disc.chd", None);
    lib.game("commodore-cdtv-champion-collectio/Disc.chd", None);
    // Names that do not say a system keep asking.
    lib.game("roms/Thing.zip", None);
    lib.game("Hacks/Thing.zip", None);
    lib.game("ipf/Disk.ipf", None);
    let looked = lib.look().expect("the first look is due");
    assert_eq!(looked.set, 3);
    assert_eq!(
        lib.system_of("dragon-32-slash-64/Game.cas"),
        folder_alias("Dragon / Tandy CoCo")
    );
    assert_eq!(
        lib.system_of("commodore-cdtv-champion-collection/Disc.chd"),
        folder_alias("Commodore CDTV")
    );
    assert_eq!(
        lib.system_of("commodore-cdtv-champion-collectio/Disc.chd"),
        folder_alias("Commodore CDTV")
    );
    for still_open in ["roms/Thing.zip", "Hacks/Thing.zip", "ipf/Disk.ipf"] {
        assert_eq!(lib.system_of(still_open), None, "{still_open}");
    }
    // Nothing changed in the name list: no second look.
    assert_eq!(lib.look(), None);
}

#[test]
fn hardware_that_differs_from_a_shorter_name_still_asks() {
    let mut lib = Lib::new();
    lib.game("amiga-cd/Game.iso", None);
    lib.game("msx-turbo/Game.dsk", None);
    lib.look();
    assert_eq!(lib.system_of("amiga-cd/Game.iso"), None);
    // The turbo R has its own system, never the shorter "msx".
    assert_eq!(
        lib.system_of("msx-turbo/Game.dsk"),
        folder_alias("MSX turboR")
    );
}

#[test]
fn a_choice_or_identification_is_never_touched() {
    let mut lib = Lib::new();
    lib.game("dragon-32-slash-64/Mine.cas", Some(("PSX", "manual")));
    lib.game(
        "dragon-32-slash-64/Header.cas",
        Some(("NES", "header_identity")),
    );
    lib.game("dragon-32-slash-64/Open.cas", None);
    let looked = lib.look().unwrap();
    assert_eq!(looked.set, 1);
    assert_eq!(
        lib.system_of("dragon-32-slash-64/Mine.cas"),
        Some(("PSX".into(), "manual".into()))
    );
    assert_eq!(
        lib.system_of("dragon-32-slash-64/Header.cas"),
        Some(("NES".into(), "header_identity".into()))
    );
}

#[test]
fn a_guess_from_the_path_gives_way_to_the_folder_name_and_undo_brings_it_back() {
    let mut lib = Lib::new();
    lib.game(
        "dragon-32-slash-64/Guess.cas",
        Some(("Xbox", crate::unsystemed_folders::GUESS_SOURCE)),
    );
    lib.game("dragon-32-slash-64/Open.cas", None);
    let looked = lib.look().unwrap();
    assert_eq!((looked.set, looked.replaced_guess), (2, 1));
    assert_eq!(
        lib.system_of("dragon-32-slash-64/Guess.cas"),
        folder_alias("Dragon / Tandy CoCo")
    );
    assert_eq!(undoable(&lib.db, &lib.db_path), 2);
    // One Undo takes the whole look back.
    assert_eq!(undo(&mut lib.db, &lib.db_path, &lib.store).unwrap(), 2);
    assert_eq!(
        lib.system_of("dragon-32-slash-64/Guess.cas"),
        Some((
            "Xbox".into(),
            crate::unsystemed_folders::GUESS_SOURCE.into()
        ))
    );
    assert_eq!(lib.system_of("dragon-32-slash-64/Open.cas"), None);
    assert_eq!(undoable(&lib.db, &lib.db_path), 0);
}

#[test]
fn undo_leaves_a_game_changed_since_the_look() {
    let mut lib = Lib::new();
    lib.game("dragon-32-slash-64/A.cas", None);
    lib.game("dragon-32-slash-64/B.cas", None);
    lib.look().unwrap();
    let id = lib
        .db
        .all_folder_games()
        .unwrap()
        .into_iter()
        .find(|game| game.path.ends_with("A.cas"))
        .unwrap()
        .archive_id;
    lib.db
        .set_manual_platform_for_archives(&[id], "PSX")
        .unwrap();
    assert_eq!(undo(&mut lib.db, &lib.db_path, &lib.store).unwrap(), 1);
    assert_eq!(
        lib.system_of("dragon-32-slash-64/A.cas"),
        Some(("PSX".into(), "manual".into()))
    );
    assert_eq!(lib.system_of("dragon-32-slash-64/B.cas"), None);
}

#[test]
fn a_folder_the_person_confirmed_is_not_looked_at_again() {
    let mut lib = Lib::new();
    lib.game("dragon-32-slash-64/A.d64", None);
    let folder = lib.root.join("dragon-32-slash-64");
    folders::confirm(&mut lib.db, &lib.store, &[(folder, "Commodore 64".into())]).unwrap();
    let before = lib.system_of("dragon-32-slash-64/A.d64");
    lib.look();
    assert_eq!(lib.system_of("dragon-32-slash-64/A.d64"), before);
}

#[test]
fn the_table_version_is_stable_and_not_empty() {
    assert_eq!(table_version(), table_version());
    assert_eq!(table_version().len(), 16);
}

fn auto(lib: &mut Lib) -> Option<AutoConfirmed> {
    confirm_named_folders(&mut lib.db, &lib.db_path, &lib.store).unwrap()
}

#[test]
fn a_folder_named_for_its_system_is_confirmed_by_itself_and_undo_is_final() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    lib.game("amiga/Bees.adf", Some(("Amiga", "folder_alias")));
    let done = auto(&mut lib).expect("a folder named amiga holding only Amiga games");
    assert_eq!((done.folders, done.games), (1, 2));
    assert_eq!(
        lib.system_of("amiga/Ants.adf"),
        Some((
            "Amiga".into(),
            crate::database::FOLDER_NAME_AUTO_SOURCE.into()
        ))
    );
    // Nothing more to do.
    assert_eq!(auto(&mut lib), None);
    // One Undo, and the person's Undo is never overridden.
    assert_eq!(undoable(&lib.db, &lib.db_path), 2);
    assert_eq!(undo(&mut lib.db, &lib.db_path, &lib.store).unwrap(), 2);
    assert_eq!(lib.system_of("amiga/Ants.adf"), folder_alias("Amiga"));
    assert_eq!(auto(&mut lib), None);
    assert_eq!(lib.system_of("amiga/Ants.adf"), folder_alias("Amiga"));
}

#[test]
fn a_game_with_stronger_evidence_stays_and_does_not_make_the_folder_ask() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    lib.game("amiga/Header.adf", Some(("ZX Spectrum", "header_identity")));
    let done = auto(&mut lib).unwrap();
    assert_eq!(done.games, 1);
    assert_eq!(
        lib.system_of("amiga/Header.adf"),
        Some(("ZX Spectrum".into(), "header_identity".into()))
    );
}

#[test]
fn doubt_still_asks() {
    let mut lib = Lib::new();
    // A folder whose own name is not a system's.
    lib.game("Collection/Ants.adf", Some(("Amiga", "folder_alias")));
    // A system whose discs a folder name must not vouch for.
    lib.game("xbox/Disc.iso", Some(("Xbox", "folder_alias")));
    assert_eq!(auto(&mut lib), None);
    assert_eq!(lib.system_of("xbox/Disc.iso"), folder_alias("Xbox"));
    assert_eq!(lib.system_of("Collection/Ants.adf"), folder_alias("Amiga"));
}

#[test]
fn a_name_never_vouches_for_a_discs_identity_but_a_person_does() {
    use crate::database::{
        CONFIRMED_FOLDER_SOURCE, FOLDER_NAME_AUTO_SOURCE, PlatformProvenanceClass,
        platform_source_vouches_for_disc_identity as vouches,
    };
    assert!(!vouches(FOLDER_NAME_AUTO_SOURCE));
    assert!(vouches(CONFIRMED_FOLDER_SOURCE));
    // A name is a hint, like the folder name it came from.
    assert_eq!(
        PlatformProvenanceClass::of(FOLDER_NAME_AUTO_SOURCE),
        PlatformProvenanceClass::Inferred
    );
    assert!(crate::is_folder_confirmation(FOLDER_NAME_AUTO_SOURCE));
}

#[test]
fn the_person_confirming_a_folder_set_by_name_makes_it_theirs() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    auto(&mut lib).unwrap();
    let folder = lib.root.join("amiga");
    folders::confirm(&mut lib.db, &lib.store, &[(folder, "Amiga".into())]).unwrap();
    assert_eq!(
        lib.system_of("amiga/Ants.adf"),
        Some((
            "Amiga".into(),
            crate::database::CONFIRMED_FOLDER_SOURCE.into()
        ))
    );
}

#[test]
fn nothing_left_to_do_costs_one_query_and_a_later_folder_is_settled_too() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    auto(&mut lib).unwrap();
    assert_eq!(auto(&mut lib), None);
    // A scan that adds an obvious folder later: settled at the next look.
    lib.game("c64/Pac.d64", Some(("Commodore 64", "folder_alias")));
    assert_eq!(auto(&mut lib).unwrap().folders, 1);
    assert_eq!(
        lib.system_of("c64/Pac.d64").unwrap().1,
        crate::database::FOLDER_NAME_AUTO_SOURCE
    );
}

fn id_of(lib: &Lib, relative: &str) -> i64 {
    let path = lib.root.join(relative);
    lib.db
        .all_folder_games()
        .unwrap()
        .into_iter()
        .find(|game| game.path == path)
        .unwrap()
        .archive_id
}

#[test]
fn what_a_person_set_is_never_replaced_by_a_folder_name() {
    use crate::database::{CUSTOM_FOLDER_ALIAS_SOURCE, SOURCE_PLATFORM_ASSIGNMENT_SOURCE};
    // A source's system, the person's own folder name, and a confirmed folder.
    for source in [
        SOURCE_PLATFORM_ASSIGNMENT_SOURCE,
        CUSTOM_FOLDER_ALIAS_SOURCE,
        crate::database::CONFIRMED_FOLDER_SOURCE,
    ] {
        let mut lib = Lib::new();
        lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
        lib.game("amiga/Mine.adf", Some(("Commodore 64", source)));
        auto(&mut lib);
        assert_eq!(
            lib.system_of("amiga/Mine.adf"),
            Some(("Commodore 64".into(), source.into())),
            "{source} must win over the name"
        );
        // And a rescan applying the rules again leaves it.
        folders::apply(&mut lib.db, &lib.store).unwrap();
        assert_eq!(
            lib.system_of("amiga/Mine.adf"),
            Some(("Commodore 64".into(), source.into())),
            "{source} after a rescan"
        );
    }
}

#[test]
fn a_source_set_after_the_automatic_pass_wins_and_stays() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    auto(&mut lib).unwrap();
    let id = id_of(&lib, "amiga/Ants.adf");
    lib.db
        .assign_platform(
            id,
            Some("Commodore 64"),
            crate::database::SOURCE_PLATFORM_ASSIGNMENT_SOURCE,
        )
        .unwrap();
    folders::apply(&mut lib.db, &lib.store).unwrap();
    assert_eq!(lib.system_of("amiga/Ants.adf").unwrap().0, "Commodore 64");
}

#[test]
fn undo_leaves_a_folder_the_person_confirmed_afterwards() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    lib.game("c64/Pac.d64", Some(("Commodore 64", "folder_alias")));
    auto(&mut lib).unwrap();
    let folder = lib.root.join("amiga");
    folders::confirm(&mut lib.db, &lib.store, &[(folder, "Amiga".into())]).unwrap();
    undo(&mut lib.db, &lib.db_path, &lib.store).unwrap();
    // The person's confirmation stays; the automatic one is taken back.
    assert_eq!(
        lib.system_of("amiga/Ants.adf").unwrap().1,
        "confirmed_folder"
    );
    assert_eq!(lib.system_of("c64/Pac.d64"), folder_alias("Commodore 64"));
}

#[test]
fn a_folder_that_disagrees_with_one_above_or_inside_still_asks() {
    let mut lib = Lib::new();
    // The folder above names another system.
    lib.game("amiga/Arcade/Game.iso", Some(("Arcade", "folder_alias")));
    // A system folder inside holds games of another system.
    lib.game("psx/Ants.iso", Some(("PSX", "folder_alias")));
    lib.game(
        "psx/Saturn/Rings.iso",
        Some(("Sega Saturn", "folder_alias")),
    );
    assert_eq!(auto(&mut lib), None);
    assert_eq!(
        lib.system_of("amiga/Arcade/Game.iso"),
        folder_alias("Arcade")
    );
}

#[test]
fn the_pc_folder_stays_out_of_the_automatic_pass() {
    let mut lib = Lib::new();
    lib.game("pc/Game.iso", Some(("PC", "folder_alias")));
    assert_eq!(auto(&mut lib), None);
}

#[test]
fn an_apple_iigs_folder_is_settled_by_its_name_once_the_iigs_is_a_system() {
    let mut lib = Lib::new();
    lib.game("apple-iigs/Game.iso", Some(("Apple IIGS", "folder_alias")));
    assert_eq!(auto(&mut lib).unwrap().folders, 1);
}

#[test]
fn an_unreadable_record_does_nothing_instead_of_starting_again() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    std::fs::write(record_path(&lib.db_path), b"{ not json").unwrap();
    assert!(confirm_named_folders(&mut lib.db, &lib.db_path, &lib.store).is_err());
    assert!(look_again_if_due(&mut lib.db, &lib.db_path, &lib.store).is_err());
    assert_eq!(lib.system_of("amiga/Ants.adf"), folder_alias("Amiga"));
}

#[test]
fn automatic_rules_are_kept_apart_from_the_persons_file() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    auto(&mut lib).unwrap();
    // The file an older version reads has no automatic rule in it.
    let persons = std::fs::read_to_string(&lib.store).unwrap_or_default();
    assert!(!persons.contains("amiga"), "{persons}");
    let rules = folders::load(&lib.store).unwrap();
    assert!(rules.rules.iter().all(|rule| rule.by_name));
    assert_eq!(rules.rules.len(), 1);
}

#[test]
fn the_same_number_of_games_with_a_new_folder_is_still_looked_at() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    auto(&mut lib).unwrap();
    // One game goes (marked missing by a scan) and another comes: the number
    // of present games is the same.
    rusqlite::Connection::open(&lib.db_path)
        .unwrap()
        .execute(
            "UPDATE archives SET last_verified_missing_at = '2026-12-23T00:00:00Z'",
            [],
        )
        .unwrap();
    lib.game("c64/Pac.d64", Some(("Commodore 64", "folder_alias")));
    assert_eq!(auto(&mut lib).unwrap().folders, 1);
    assert_eq!(
        lib.system_of("c64/Pac.d64").unwrap().1,
        crate::database::FOLDER_NAME_AUTO_SOURCE
    );
}

#[test]
fn one_undo_takes_back_every_run_since_the_last_undo() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    auto(&mut lib).unwrap();
    lib.game("c64/Pac.d64", Some(("Commodore 64", "folder_alias")));
    auto(&mut lib).unwrap();
    // The button says how many it takes back: both runs.
    assert_eq!(undoable(&lib.db, &lib.db_path), 2);
    undo(&mut lib.db, &lib.db_path, &lib.store).unwrap();
    assert_eq!(lib.system_of("amiga/Ants.adf"), folder_alias("Amiga"));
    assert_eq!(lib.system_of("c64/Pac.d64"), folder_alias("Commodore 64"));
    assert_eq!(undoable(&lib.db, &lib.db_path), 0);
}

#[test]
fn an_automatic_rule_for_a_folder_in_the_persons_file_is_not_read() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    auto(&mut lib).unwrap();
    let folder = lib.root.join("amiga");
    // The person confirms the same folder; an older version rewrites the
    // file without the separate automatic file knowing.
    folders::confirm(&mut lib.db, &lib.store, &[(folder.clone(), "Amiga".into())]).unwrap();
    let auto_file = lib.store.with_file_name(folders::AUTO_FILE_NAME);
    std::fs::write(
        &auto_file,
        format!(
            "{{\"version\":1,\"rules\":[{{\"folder\":{},\"platform\":\"Amiga\",\"binding\":null,\"confirmed_at_unix\":0}}]}}",
            serde_json::to_string(&folder).unwrap()
        ),
    )
    .unwrap();
    let rules = folders::load(&lib.store).unwrap();
    assert_eq!(rules.rules.len(), 1);
    assert!(!rules.rules[0].by_name, "the person's rule wins");
}

#[test]
fn a_folder_whose_drive_was_away_is_looked_at_again() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    let away = lib.root.join("amiga");
    let hidden = lib.root.join("amiga-away");
    std::fs::rename(&away, &hidden).unwrap();
    assert_eq!(auto(&mut lib), None);
    std::fs::rename(&hidden, &away).unwrap();
    // Nothing else changed in the library: the earlier look must not have
    // been recorded as done.
    assert_eq!(auto(&mut lib).unwrap().folders, 1);
}

#[test]
fn a_name_that_cannot_be_kept_is_left_out_and_not_silently_dropped() {
    use std::os::unix::ffi::OsStrExt;
    let bad = Path::new(std::ffi::OsStr::from_bytes(b"/games/amiga\xff"));
    assert!(!can_keep_a_rule_for(bad));
    assert!(can_keep_a_rule_for(Path::new("/games/amiga")));
}

/// A system folder moved to another drive with a link left in its place:
/// the link cannot carry a confirmed folder (that is tied to the folder's own
/// identity), so it is left out and named, and the other folders are still
/// confirmed. Before, it failed the whole step for every folder.
#[cfg(unix)]
#[test]
fn a_linked_system_folder_is_left_out_and_the_others_are_still_confirmed() {
    let mut lib = Lib::new();
    let elsewhere = lib.root.parent().unwrap().join("fast/c64");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, lib.root.join("c64")).unwrap();
    lib.game("c64/Pac.d64", Some(("Commodore 64", "folder_alias")));
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    let done = auto(&mut lib).expect("the plain folder is still confirmed");
    assert_eq!((done.folders, done.games), (1, 1));
    assert_eq!(done.left_out, vec![lib.root.join("c64")]);
    assert_eq!(
        lib.system_of("amiga/Ants.adf"),
        Some((
            "Amiga".into(),
            crate::database::FOLDER_NAME_AUTO_SOURCE.into()
        ))
    );
    // The linked folder's game keeps the system its folder's name gave it.
    assert_eq!(lib.system_of("c64/Pac.d64"), folder_alias("Commodore 64"));
}

#[test]
fn a_game_set_by_a_look_and_then_a_folder_is_counted_once() {
    let mut lib = Lib::new();
    // No system yet: the look gives it, the folder confirmation then covers it.
    lib.game("amiga/Ants.adf", None);
    lib.game("amiga/Bees.adf", None);
    look_again_if_due(&mut lib.db, &lib.db_path, &lib.store).unwrap();
    auto(&mut lib).unwrap();
    assert_eq!(undoable(&lib.db, &lib.db_path), 2);
    assert_eq!(undo(&mut lib.db, &lib.db_path, &lib.store).unwrap(), 2);
    assert_eq!(lib.system_of("amiga/Ants.adf"), None);
}

#[test]
fn an_undo_that_leaves_a_game_says_so_and_keeps_it_undoable() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", None);
    lib.game("amiga/Bees.adf", None);
    look_again_if_due(&mut lib.db, &lib.db_path, &lib.store).unwrap();
    assert_eq!(undoable(&lib.db, &lib.db_path), 2);
    // One game cannot be written (the write is ignored for it).
    let stays = id_of(&lib, "amiga/Bees.adf");
    let connection = rusqlite::Connection::open(&lib.db_path).unwrap();
    connection
        .execute_batch(&format!(
            "CREATE TRIGGER keep_one BEFORE UPDATE ON platform_assignments \
             WHEN OLD.archive_id = {stays} BEGIN SELECT RAISE(IGNORE); END;"
        ))
        .unwrap();
    drop(connection);
    let done = undo_counted(&mut lib.db, &lib.db_path, &lib.store).unwrap();
    assert_eq!(done, Undone { back: 1, left: 1 });
    // The game that stayed can still be taken back later.
    assert_eq!(undoable(&lib.db, &lib.db_path), 1);
}

#[test]
fn a_folder_left_to_the_person_is_never_confirmed_by_its_name() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    keep_asking_about(&lib.db_path, &lib.root.join("amiga")).unwrap();
    assert_eq!(auto(&mut lib), None);
    assert_eq!(lib.system_of("amiga/Ants.adf"), folder_alias("Amiga"));
}

#[test]
fn a_moved_system_is_corrected_with_undo_but_stronger_sources_stay() {
    let mut lib = Lib::new();
    // Earlier lists folded the IIGS into Apple II.
    lib.game("apple-iigs/Old.iso", Some(("Apple II", "folder_alias")));
    lib.game("apple-iigs/Chosen.iso", Some(("Apple II", "manual")));
    lib.game(
        "apple-iigs/Verified.iso",
        Some(("Apple II", "verified_dat")),
    );
    lib.game(
        "apple-iigs/Header.iso",
        Some(("Apple II", "header_identity")),
    );
    let looked = look_again_if_due(&mut lib.db, &lib.db_path, &lib.store)
        .unwrap()
        .unwrap();
    assert_eq!(looked.set, 1);
    assert_eq!(
        lib.system_of("apple-iigs/Old.iso"),
        folder_alias("Apple IIGS")
    );
    for stays in ["Chosen", "Verified", "Header"] {
        let (platform, _) = lib.system_of(&format!("apple-iigs/{stays}.iso")).unwrap();
        assert_eq!(platform, "Apple II", "{stays} must stay put");
    }
    // The one Undo takes it back to Apple II.
    assert_eq!(undo(&mut lib.db, &lib.db_path, &lib.store).unwrap(), 1);
    assert_eq!(
        lib.system_of("apple-iigs/Old.iso"),
        folder_alias("Apple II")
    );
    // Exactly the earlier state: what the person set by hand is still theirs.
    assert_eq!(
        lib.system_of("apple-iigs/Chosen.iso"),
        Some(("Apple II".to_string(), "manual".to_string()))
    );
    assert_eq!(
        lib.system_of("apple-iigs/Verified.iso"),
        Some(("Apple II".to_string(), "verified_dat".to_string()))
    );
}

#[test]
fn an_apple_ii_game_in_an_apple_ii_folder_stays_apple_ii() {
    let mut lib = Lib::new();
    lib.game("apple-ii/Old.iso", Some(("Apple II", "folder_alias")));
    let looked = look_again_if_due(&mut lib.db, &lib.db_path, &lib.store).unwrap();
    assert!(looked.is_none_or(|looked| looked.set == 0));
    assert_eq!(lib.system_of("apple-ii/Old.iso"), folder_alias("Apple II"));
}

#[test]
fn a_filled_in_choice_saves_nothing_until_the_person_presses_the_button() {
    let mut lib = Lib::new();
    lib.game("msx-collection/Disk.dsk", None);
    lib.game("msxy-things/Other.dsk", None);
    let before: Vec<_> = lib
        .db
        .all_folder_games()
        .unwrap()
        .into_iter()
        .map(|g| g.current)
        .collect();
    let found = crate::unsystemed_folders::unsystemed_folders(
        &lib.db,
        &lib.store,
        &crate::source_availability::SourceProber::live(),
    )
    .unwrap();
    let suggested = |name: &str| {
        found
            .folders
            .iter()
            .find(|folder| folder.folder.ends_with(name))
            .and_then(|folder| folder.suggested.clone())
    };
    assert_eq!(suggested("msx-collection").as_deref(), Some("MSX"));
    // A short system name at the start of an ordinary word fills in nothing.
    assert_eq!(suggested("msxy-things"), None);
    // Nothing was saved by showing the choice.
    let after: Vec<_> = lib
        .db
        .all_folder_games()
        .unwrap()
        .into_iter()
        .map(|g| g.current)
        .collect();
    assert_eq!(before, after);
    assert!(after.iter().all(Option::is_none));
}

#[test]
fn a_file_ending_alone_never_sets_the_iigs_and_a_folder_name_does() {
    let root = std::path::Path::new("/lib");
    assert_eq!(
        system_from_folder_name(&root.join("stuff/Game.2mg"), root),
        FolderNameSays::Ask {
            reason: "No system in the list goes by this folder's name.".into()
        }
    );
    assert_eq!(
        system_from_folder_name(&root.join("apple-iigs/Game.2mg"), root),
        FolderNameSays::System("Apple IIGS".into())
    );
    assert!(matches!(
        system_from_folder_name(&root.join("roms/Game.2mg"), root),
        FolderNameSays::Ask { reason } if reason == "This name does not say a system."
    ));
}

#[test]
fn the_daphne_name_takes_no_game_from_a_system_that_has_it_and_sets_nothing_by_ending() {
    // Folder name only: the system claims no file ending at all.
    let daphne = crate::platform::PLATFORMS
        .iter()
        .find(|platform| platform.id == "Daphne")
        .unwrap();
    assert!(daphne.strong_extensions.is_empty() && daphne.weak_extensions.is_empty());
    let mut lib = Lib::new();
    lib.game("daphne/Verified.iso", Some(("Arcade", "verified_dat")));
    lib.game("daphne/Chosen.iso", Some(("Arcade", "manual")));
    lib.game("daphne/Plain.iso", None);
    // An ordinary Arcade game elsewhere is not touched by the name.
    lib.game("arcade/Other.iso", Some(("Arcade", "folder_alias")));
    look_again_if_due(&mut lib.db, &lib.db_path, &lib.store).unwrap();
    assert_eq!(
        lib.system_of("daphne/Verified.iso"),
        Some(("Arcade".to_string(), "verified_dat".to_string()))
    );
    assert_eq!(
        lib.system_of("daphne/Chosen.iso"),
        Some(("Arcade".to_string(), "manual".to_string()))
    );
    assert_eq!(lib.system_of("daphne/Plain.iso"), folder_alias("Daphne"));
    assert_eq!(lib.system_of("arcade/Other.iso"), folder_alias("Arcade"));
}

#[test]
fn a_folder_named_system_without_endings_never_takes_files_that_clearly_belong_to_another() {
    let mut lib = Lib::new();
    lib.game("apple-iigs/Game.iso", Some(("Apple IIGS", "folder_alias")));
    lib.game("apple-iigs/Other.nes", Some(("Apple IIGS", "folder_alias")));
    lib.game("apple-iigs/Disk.d64", Some(("Apple IIGS", "folder_alias")));
    let candidates = folders::preview(&lib.db, &lib.store).unwrap();
    let iigs = candidates
        .iter()
        .find(|candidate| candidate.folder.ends_with("apple-iigs"))
        .unwrap();
    assert_eq!(iigs.games, 1, "only the file no other system owns");
    assert_eq!(iigs.left_out, 2, "the .nes and the .d64 stay out");
}

#[test]
fn the_look_writes_in_short_steps_stops_between_them_and_resumes_without_repeats() {
    use std::cell::Cell;
    let mut lib = Lib::new();
    let games = crate::database::confirmed_folders::WRITE_BATCH * 2 + 30;
    for index in 0..games {
        lib.game(&format!("amiga/Game{index}.iso"), None);
    }
    lib.game("amiga/Mine.iso", Some(("Atari 2600", "manual")));
    // Stopped after the first step (the window closing).
    let asked = Cell::new(0);
    let first = look_again_stoppable(&mut lib.db, &lib.db_path, &lib.store, &|| {
        asked.set(asked.get() + 1);
        asked.get() > 1
    })
    .unwrap()
    .unwrap();
    assert_eq!(first.set, crate::database::confirmed_folders::WRITE_BATCH);
    // The rest follows at the next start; nothing is written twice.
    let rest = look_again_stoppable(&mut lib.db, &lib.db_path, &lib.store, &|| false)
        .unwrap()
        .unwrap();
    assert_eq!(first.set + rest.set, games);
    // A second start writes nothing at all.
    assert!(
        look_again_stoppable(&mut lib.db, &lib.db_path, &lib.store, &|| false)
            .unwrap()
            .is_none()
    );
    // Everything is one Undo, and the person's own choice was never touched.
    assert_eq!(
        lib.system_of("amiga/Mine.iso"),
        Some(("Atari 2600".to_string(), "manual".to_string()))
    );
    assert_eq!(undoable(&lib.db, &lib.db_path), games);
}

#[test]
fn a_stopped_confirmation_keeps_what_it_wrote_and_the_next_start_finishes_it() {
    let mut lib = Lib::new();
    let games = crate::database::confirmed_folders::WRITE_BATCH * 2 + 30;
    for index in 0..games {
        lib.game(
            &format!("amiga/Game{index}.adf"),
            Some(("Amiga", "folder_alias")),
        );
    }
    let stop = std::sync::atomic::AtomicBool::new(true);
    assert!(
        confirm_named_stoppable(&mut lib.db, &lib.db_path, &lib.store, &stop)
            .unwrap()
            .is_none()
    );
    stop.store(false, std::sync::atomic::Ordering::Relaxed);
    let done = confirm_named_stoppable(&mut lib.db, &lib.db_path, &lib.store, &stop).unwrap();
    // Every game has the folder's system, once, and the stopped run is not
    // repeated at a third start.
    let all = lib.db.all_folder_games().unwrap();
    assert_eq!(
        all.iter()
            .filter(|game| game
                .current
                .as_ref()
                .is_some_and(|(_, source)| source == "folder_name_auto"))
            .count(),
        games
    );
    assert!(done.is_some() || undoable(&lib.db, &lib.db_path) == games);
    assert!(
        confirm_named_stoppable(&mut lib.db, &lib.db_path, &lib.store, &stop)
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_record_written_before_the_library_changes_nothing_when_the_library_never_follows() {
    let mut lib = Lib::new();
    lib.game("amiga/Game.iso", None);
    lib.game("amiga/Mine.iso", Some(("Atari 2600", "manual")));
    let names = from_folder_names(&lib.db, &lib.db_path, &[]).unwrap();
    let planned = lib.db.plan_from_folder_names(&names).unwrap();
    assert_eq!(planned.len(), 1, "only the game without a system");
    // The crash: the record has the step, the library does not.
    let mut record = Record::default();
    record.last.items.extend(
        planned
            .into_iter()
            .map(|(archive_id, platform, before)| Item {
                archive_id,
                platform,
                before,
            }),
    );
    save(&record_path(&lib.db_path), &record).unwrap();
    let undone = undo_counted(&mut lib.db, &lib.db_path, &lib.store).unwrap();
    assert_eq!(undone.back, 0);
    assert_eq!(lib.system_of("amiga/Game.iso"), None);
    assert_eq!(
        lib.system_of("amiga/Mine.iso"),
        Some(("Atari 2600".to_string(), "manual".to_string()))
    );
    // And the next start still does the whole step.
    let looked = look_again_if_due(&mut lib.db, &lib.db_path, &lib.store)
        .unwrap()
        .unwrap();
    assert_eq!(looked.set, 1);
}

#[test]
fn undo_takes_a_game_changed_twice_back_to_its_first_state() {
    let mut lib = Lib::new();
    lib.game("apple-iigs/Game.iso", None);
    let id = lib.db.all_folder_games().unwrap()[0].archive_id;
    // Two looks: none → Apple II, then Apple II → Apple IIGS; and the second
    // step planned twice (a crash between plan and write).
    let first = lib
        .db
        .set_from_folder_names(&[(id, "Apple II".to_string())])
        .unwrap();
    let second = lib
        .db
        .set_from_folder_names(&[(id, "Apple IIGS".to_string())])
        .unwrap();
    let mut record = Record::default();
    for (archive_id, platform, before) in first.into_iter().chain(second.clone()).chain(second) {
        record.last.items.push(Item {
            archive_id,
            platform,
            before,
        });
    }
    save(&record_path(&lib.db_path), &record).unwrap();
    let undone = undo_counted(&mut lib.db, &lib.db_path, &lib.store).unwrap();
    assert_eq!((undone.back, undone.left), (1, 0));
    assert_eq!(lib.system_of("apple-iigs/Game.iso"), None);
}

#[test]
fn steps_are_appended_not_rewritten_and_undo_reads_them_all() {
    let mut lib = Lib::new();
    let games = crate::database::confirmed_folders::WRITE_BATCH * 2 + 5;
    for index in 0..games {
        lib.game(&format!("amiga/Game{index}.iso"), None);
    }
    let asked = std::cell::Cell::new(0);
    look_again_stoppable(&mut lib.db, &lib.db_path, &lib.store, &|| {
        asked.set(asked.get() + 1);
        asked.get() > 2
    })
    .unwrap();
    // Two steps are in the journal, the record file itself was not rewritten.
    let journal = steps_path(&record_path(&lib.db_path));
    assert_eq!(
        std::fs::read_to_string(&journal).unwrap().lines().count(),
        2
    );
    assert!(!record_path(&lib.db_path).exists());
    assert_eq!(
        undoable(&lib.db, &lib.db_path),
        crate::database::confirmed_folders::WRITE_BATCH * 2
    );
    // Finishing merges them into the record and removes the journal.
    look_again_stoppable(&mut lib.db, &lib.db_path, &lib.store, &|| false).unwrap();
    assert!(!journal.exists());
    assert_eq!(undoable(&lib.db, &lib.db_path), games);
}

#[test]
fn a_cut_last_line_is_cut_away_before_the_next_step_and_nothing_is_lost() {
    let mut lib = Lib::new();
    let games = crate::database::confirmed_folders::WRITE_BATCH + 20;
    for index in 0..games {
        lib.game(&format!("amiga/Game{index}.iso"), None);
    }
    let journal = steps_path(&record_path(&lib.db_path));
    // A crash left half a line (planned, never applied).
    std::fs::write(&journal, b"[{\"archive_id\":1,\"platform\":\"Am").unwrap();
    look_again_stoppable(&mut lib.db, &lib.db_path, &lib.store, &|| false).unwrap();
    assert_eq!(undoable(&lib.db, &lib.db_path), games);
}

#[test]
fn an_unreadable_line_in_the_middle_is_an_error_and_the_file_stays() {
    let mut lib = Lib::new();
    lib.game("amiga/Game.iso", None);
    let journal = steps_path(&record_path(&lib.db_path));
    std::fs::write(&journal, b"[]\nnot json\n[]\n").unwrap();
    assert!(look_again_stoppable(&mut lib.db, &lib.db_path, &lib.store, &|| false).is_err());
    assert!(journal.exists());
    assert_eq!(std::fs::read(&journal).unwrap(), b"[]\nnot json\n[]\n");
}

#[test]
fn steps_left_after_the_record_was_saved_count_twice_but_undo_once() {
    let mut lib = Lib::new();
    lib.game("amiga/Game.iso", None);
    let journal = steps_path(&record_path(&lib.db_path));
    look_again_stoppable(&mut lib.db, &lib.db_path, &lib.store, &|| false).unwrap();
    let record = load(&record_path(&lib.db_path)).unwrap();
    // A crash between saving the record and removing the steps file.
    let line = serde_json::to_string(&record.last.items).unwrap();
    std::fs::write(&journal, format!("{line}\n")).unwrap();
    assert_eq!(undoable(&lib.db, &lib.db_path), 1);
    let undone = undo_counted(&mut lib.db, &lib.db_path, &lib.store).unwrap();
    assert_eq!((undone.back, undone.left), (1, 0));
    assert_eq!(lib.system_of("amiga/Game.iso"), None);
}

#[test]
fn a_line_cut_in_a_multi_byte_character_is_only_a_cut_line() {
    let mut lib = Lib::new();
    lib.game("amiga/Game.iso", None);
    let journal = steps_path(&record_path(&lib.db_path));
    // "é" is two bytes; the line stops after the first.
    let mut cut = b"[{\"archive_id\":1,\"platform\":\"".to_vec();
    cut.push(0xC3);
    std::fs::write(&journal, cut).unwrap();
    assert!(load(&record_path(&lib.db_path)).is_ok());
    look_again_stoppable(&mut lib.db, &lib.db_path, &lib.store, &|| false).unwrap();
    assert_eq!(undoable(&lib.db, &lib.db_path), 1);
}

/// Measures the passes on a COPY of a library (never the live one). Run by
/// hand: `MORPHEUS_MEASURE_DIR=<0700 scratch dir with data/library.sqlite3>`.
#[test]
#[ignore]
fn measure_the_automatic_passes_on_a_library_copy() {
    use std::time::Instant;
    let Some(dir) = std::env::var_os("MORPHEUS_MEASURE_DIR").map(PathBuf::from) else {
        return;
    };
    let db_path = dir.join("data/library.sqlite3");
    std::fs::create_dir_all(dir.join("cfg")).unwrap();
    let store = dir.join("cfg/confirmed-platform-folders.json");
    let mut db = Database::open_or_create(&db_path).unwrap();
    for run in 1..=2 {
        let started = Instant::now();
        let last = std::cell::Cell::new(Instant::now());
        let longest = std::cell::Cell::new(std::time::Duration::ZERO);
        let steps = std::cell::Cell::new(0usize);
        let looked = look_again_stoppable(&mut db, &db_path, &store, &|| {
            longest.set(longest.get().max(last.get().elapsed()));
            last.set(Instant::now());
            steps.set(steps.get() + 1);
            false
        })
        .unwrap();
        let look_time = started.elapsed();
        let started = Instant::now();
        let tick = std::cell::Cell::new(Instant::now());
        let slowest = std::cell::Cell::new(std::time::Duration::ZERO);
        let batches = std::cell::Cell::new(0usize);
        let confirmed = confirm_named_watched(
            &mut db,
            &db_path,
            &store,
            &std::sync::atomic::AtomicBool::new(false),
            &mut |_| {
                slowest.set(slowest.get().max(tick.get().elapsed()));
                tick.set(Instant::now());
                batches.set(batches.get() + 1);
            },
        )
        .unwrap();
        println!(
            "MEASURE run {run}: confirm steps {} slowest step (incl. 3 ms pause and planning) {:?}",
            batches.get(),
            slowest.get()
        );
        println!(
            "MEASURE run {run}: look {:?} ({} steps, longest step incl. pause {:?}, set {:?}); confirm {:?} ({:?})",
            look_time,
            steps.get(),
            longest.get(),
            looked.map(|l| l.set),
            started.elapsed(),
            confirmed.map(|c| (c.folders, c.games)),
        );
        for name in [FILE_NAME, "folder-name-systems.steps"] {
            let size = std::fs::metadata(db_path.with_file_name(name)).map_or(0, |m| m.len());
            println!("MEASURE run {run}: {name} {size} bytes");
        }
    }
}

fn offered(lib: &Lib, folder: &str) -> (Option<String>, Vec<&'static str>) {
    let found = crate::unsystemed_folders::unsystemed_folders(
        &lib.db,
        &lib.store,
        &crate::source_availability::SourceProber::live(),
    )
    .unwrap();
    let folder = found
        .folders
        .iter()
        .find(|candidate| candidate.folder.ends_with(folder))
        .unwrap_or_else(|| panic!("{folder} is not asked about"));
    (folder.suggested.clone(), folder.together.clone())
}

#[test]
fn a_collection_folder_offers_the_system_its_name_starts_with_when_one_kind_of_file_fits() {
    let mut lib = Lib::new();
    // The CDTV lists `.iso`, `.cue`, `.bin` and `.chd` but not `.img`.
    lib.game("commodore-cdtv-champion-collection/A.chd", None);
    lib.game("commodore-cdtv-champion-collection/B.iso", None);
    lib.game("commodore-cdtv-champion-collection/C.img", None);
    let before: Vec<_> = lib
        .db
        .all_folder_games()
        .unwrap()
        .into_iter()
        .map(|g| g.current)
        .collect();
    let (suggested, together) = offered(&lib, "commodore-cdtv-champion-collection");
    assert_eq!(suggested.as_deref(), Some("Commodore CDTV"));
    assert!(
        together.contains(&"Commodore CDTV"),
        "the person can choose it"
    );
    // A hint stays a hint: nothing was saved by offering it.
    let after: Vec<_> = lib
        .db
        .all_folder_games()
        .unwrap()
        .into_iter()
        .map(|g| g.current)
        .collect();
    assert_eq!(before, after);
}

#[test]
fn a_name_is_not_offered_against_every_kind_of_file_in_the_folder() {
    let mut lib = Lib::new();
    lib.game("msx-things/A.nes", None);
    lib.game("msx-things/B.nes", None);
    let (suggested, together) = offered(&lib, "msx-things");
    assert_eq!(suggested, None);
    assert!(!together.contains(&"MSX"));
}

#[test]
fn a_name_that_begins_like_two_systems_offers_none_of_them_first() {
    let mut lib = Lib::new();
    lib.game("amiga-cd32-cdtv-mix/A.iso", None);
    let (suggested, _) = offered(&lib, "amiga-cd32-cdtv-mix");
    assert_eq!(suggested, None);
}

#[test]
fn a_mega_drive_guess_on_a_shared_ending_stays_and_keeps_play() {
    let mut lib = Lib::new();
    // The installed app labelled a raw dump under project-egg "Mega Drive" from a
    // `SEGA` header. `.bin` is an ending playable systems use too, so the
    // label stays and so does Play (owner, 31 Dec 2026). A `.md` there is not
    // listed as a game at all, so only detection can meet one (see
    // platform::tests::a_mega_drive_bin_or_md_in_a_folder_only_folder_stays_mega_drive).
    for folder in ["fairchild-channel-f", "mega-duck-slash-cougar-boy"] {
        for name in ["Game.bin"] {
            lib.game(
                &format!("{folder}/{name}"),
                Some(("MegaDrive", "registry_detector")),
            );
        }
    }
    lib.game(Some(("MegaDrive", "registry_detector")));
    lib.game(
        "project-egg/Package.bin",
        Some(("MegaDrive", "registry_detector")),
    );
    // A game with no system yet is named by the folder.
    lib.game("project-egg/Nothing.bin", None);
    // The same guess under a folder that names a REAL Mega Drive stays alone;
    // so do a verified identification and a person's own choice.
    lib.game(
        "megadrive/Sonic.bin",
        Some(("MegaDrive", "registry_detector")),
    );
    lib.game(
        "project-egg/Verified.bin",
        Some(("MegaDrive", "header_identity")),
    );
    lib.game(
        "project-egg/Chosen.bin",
        Some(("MegaDrive", crate::database::MANUAL_PLATFORM_SOURCE)),
    );
    let before = lib.db.all_folder_games().unwrap().len();
    let looked = lib.look().unwrap();
    assert_eq!(looked.set, 1);
    for path in [
        "project-egg/Package.bin",
        "fairchild-channel-f/Game.bin",
        "mega-duck-slash-cougar-boy/Game.bin",
    ] {
        assert_eq!(
            lib.system_of(path),
            Some(("MegaDrive".into(), "registry_detector".into())),
            "{path}"
        );
    }
    assert_eq!(
        lib.system_of("project-egg/Nothing.bin").map(|s| s.0),
        Some("Project EGG".to_string())
    );
    assert_eq!(
        lib.system_of("project-egg/Verified.bin").map(|s| s.1),
        Some("header_identity".to_string())
    );
    assert_eq!(
        lib.system_of("project-egg/Chosen.bin").map(|s| s.1),
        Some(crate::database::MANUAL_PLATFORM_SOURCE.to_string())
    );
    // Nothing was removed or retired: the same games are all still there.
    assert_eq!(lib.db.all_folder_games().unwrap().len(), before);
    // One Undo takes the folder's system back off the game that had none.
    assert_eq!(undo(&mut lib.db, &lib.db_path, &lib.store).unwrap(), 1);
    assert_eq!(lib.system_of("project-egg/Nothing.bin"), None);
}

#[test]
fn a_ds_row_under_a_dsiware_folder_keeps_its_system_and_so_its_play() {
    let mut lib = Lib::new();
    // A DSi folder names no system in r13, and a folder that names a system
    // with no route to play it never takes a playable system away (owner,
    // 31 Dec 2026), so the label stays Nintendo DS. A catalogue match and a
    // person's own choice under such a folder stay too.
    lib.game(
        "nintendo-dsiware/Game.nds",
        Some(("Nintendo DS", "registry_detector")),
    );
    lib.game(
        "nintendo-dsi/Game.dsi",
        Some(("Nintendo DS", "registry_detector")),
    );
    lib.game("aleck64/Game.z64", Some(("N64", "registry_detector")));
    lib.game("fds/Disk.fds", Some(("NES", "registry_detector")));
    lib.game("fds/Matched.fds", Some(("NES", "header_identity")));
    lib.game(
        "aleck64/Chosen.z64",
        Some(("N64", crate::database::MANUAL_PLATFORM_SOURCE)),
    );
    lib.game(
        "aleck64/Guess.z64",
        Some(("N64", crate::unsystemed_folders::GUESS_SOURCE)),
    );
    assert_eq!(lib.look().unwrap().set, 0);
    assert_eq!(
        lib.system_of("fds/Disk.fds").map(|s| s.0),
        Some("NES".to_string())
    );
    assert_eq!(
        lib.system_of("fds/Matched.fds").map(|s| s.1),
        Some("header_identity".to_string())
    );
    assert_eq!(
        lib.system_of("aleck64/Chosen.z64").map(|s| s.1),
        Some(crate::database::MANUAL_PLATFORM_SOURCE.to_string())
    );
    assert_eq!(
        lib.system_of("aleck64/Guess.z64").map(|s| s.0),
        Some("N64".to_string())
    );
    for path in [
        "nintendo-dsiware/Game.nds",
        "nintendo-dsi/Game.dsi",
        "aleck64/Game.z64",
    ] {
        assert_eq!(
            lib.system_of(path).map(|s| s.1),
            Some("registry_detector".to_string()),
            "{path} was relabelled"
        );
    }
    assert_eq!(
        lib.system_of("nintendo-dsiware/Game.nds").map(|s| s.0),
        Some("Nintendo DS".to_string())
    );
}

#[test]
fn a_misfiled_game_under_a_name_only_folder_keeps_its_label() {
    let mut lib = Lib::new();
    // A `.nes` under sg1000 is not one of that system's file endings.
    lib.game("sg1000/Misfiled.nes", Some(("NES", "registry_detector")));
    lib.game("sg1000/Game.sg", Some(("MegaDrive", "registry_detector")));
    lib.game("sg1000/Unlabelled.sg", None);
    assert_eq!(lib.look().unwrap().set, 2);
    assert_eq!(
        lib.system_of("sg1000/Misfiled.nes"),
        Some(("NES".into(), "registry_detector".into()))
    );
    // A detector guess on one of the folder system's own endings is corrected.
    assert_eq!(
        lib.system_of("sg1000/Game.sg").map(|s| s.0),
        Some("SG-1000".to_string())
    );
    assert_eq!(
        lib.system_of("sg1000/Unlabelled.sg").map(|s| s.0),
        Some("SG-1000".to_string())
    );
}

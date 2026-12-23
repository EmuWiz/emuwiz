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
    // Names that do not say a system keep asking.
    lib.game("roms/Thing.zip", None);
    lib.game("Hacks/Thing.zip", None);
    lib.game("ipf/Disk.ipf", None);
    let looked = lib.look().expect("the first look is due");
    assert_eq!(looked.set, 2);
    assert_eq!(
        lib.system_of("dragon-32-slash-64/Game.cas"),
        folder_alias("Dragon / Tandy CoCo")
    );
    assert_eq!(
        lib.system_of("commodore-cdtv-champion-collection/Disc.chd"),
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
    lib.game("msx-turbo/Game.dsk", None);
    lib.look();
    assert_eq!(lib.system_of("msx-turbo/Game.dsk"), None);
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
    assert_eq!(undoable(&lib.db_path), 2);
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
    assert_eq!(undoable(&lib.db_path), 0);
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
    assert_eq!(undoable(&lib.db_path), 2);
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
fn nothing_left_to_do_costs_one_small_read() {
    let mut lib = Lib::new();
    lib.game("amiga/Ants.adf", Some(("Amiga", "folder_alias")));
    auto(&mut lib).unwrap();
    // Even a folder that appears later waits for the next list version.
    lib.game("c64/Pac.d64", Some(("Commodore 64", "folder_alias")));
    assert_eq!(auto(&mut lib), None);
    assert_eq!(lib.system_of("c64/Pac.d64"), folder_alias("Commodore 64"));
}

#[test]
fn a_moved_system_is_corrected_with_undo_but_stronger_sources_stay() {
    let mut lib = Lib::new();
    // Earlier lists folded the IIGS into Apple II.
    lib.game("apple-iigs/Old.2mg", Some(("Apple II", "folder_alias")));
    lib.game("apple-iigs/Chosen.2mg", Some(("Apple II", "manual")));
    lib.game(
        "apple-iigs/Verified.2mg",
        Some(("Apple II", "verified_dat")),
    );
    lib.game(
        "apple-iigs/Header.2mg",
        Some(("Apple II", "header_identity")),
    );
    let looked = look_again_if_due(&mut lib.db, &lib.db_path, &lib.store)
        .unwrap()
        .unwrap();
    assert_eq!(looked.set, 1);
    assert_eq!(
        lib.system_of("apple-iigs/Old.2mg"),
        folder_alias("Apple IIGS")
    );
    for stays in ["Chosen", "Verified", "Header"] {
        let (platform, _) = lib.system_of(&format!("apple-iigs/{stays}.2mg")).unwrap();
        assert_eq!(platform, "Apple II", "{stays} must stay put");
    }
    // The same one Undo takes it back to Apple II.
    assert_eq!(undo(&mut lib.db, &lib.db_path, &lib.store).unwrap(), 1);
    assert_eq!(
        lib.system_of("apple-iigs/Old.2mg"),
        folder_alias("Apple II")
    );
}

#[test]
fn a_file_ending_alone_never_sets_the_iigs_and_a_folder_name_does() {
    let root = std::path::Path::new("/lib");
    assert_eq!(
        system_from_folder_name(&root.join("misc/Game.2mg"), root),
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
    assert_eq!(
        system_from_folder_name(&root.join("daphne/Dragon.zip"), root),
        FolderNameSays::System("Daphne".into())
    );
}

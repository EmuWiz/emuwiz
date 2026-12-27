use super::*;

struct Lib {
    _temp: tempfile::TempDir,
    root: PathBuf,
    journal: PathBuf,
}

impl Lib {
    fn new() -> Self {
        crate::test_environment::isolate_test_data();
        let temp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let root = base.join("games");
        std::fs::create_dir(&root).unwrap();
        Self {
            journal: base.join("journal"),
            _temp: temp,
            root,
        }
    }
    fn dir(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    }
    fn file(&self, name: &str) {
        let path = self.root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }
    fn look(&self, protected: &[PathBuf]) -> Found {
        find(
            std::slice::from_ref(&self.root),
            protected,
            &AtomicBool::new(false),
            &|_| {},
        )
    }
    fn remove(&self, chosen: &[EmptyFolder]) -> Outcome {
        remove(
            &self.journal,
            &new_removal_id(),
            chosen,
            &AtomicBool::new(false),
        )
        .unwrap()
    }
}

fn paths(found: &Found) -> Vec<&Path> {
    found.empty.iter().map(|f| f.path.as_path()).collect()
}

#[test]
fn empty_folders_go_and_undo_makes_them_again() {
    use std::os::unix::fs::PermissionsExt;
    let lib = Lib::new();
    lib.file("snes/game.sfc");
    let inner = lib.dir("nes/old/inner");
    std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o750)).unwrap();
    let found = lib.look(&[]);
    let (old, nes) = (lib.root.join("nes/old"), lib.root.join("nes"));
    assert_eq!(paths(&found), [inner.as_path(), &old, &nes]);
    assert_eq!(
        found.empty.iter().map(|f| f.top_level).collect::<Vec<_>>(),
        [false, false, true]
    );
    assert!(inner.is_dir(), "looking changes nothing");

    let outcome = lib.remove(&found.empty);
    assert_eq!(outcome.done.len(), 3, "{outcome:?}");
    assert!(!nes.exists() && lib.root.join("snes/game.sfc").is_file());

    let id = removals(&lib.journal)[0].id.clone();
    undo(&lib.journal, &id).unwrap();
    assert!(inner.is_dir());
    let mode = std::fs::metadata(&inner).unwrap().permissions().mode();
    assert_eq!(mode & 0o7777, 0o750);
    assert!(undo(&lib.journal, &id).is_err(), "once");
}

/// Each kind of folder the owner named stays, with its own reason.
#[test]
fn protected_folders_stay_and_say_why() {
    let lib = Lib::new();
    let hidden = lib.dir("hidden");
    lib.file("hidden/.keep");
    let saves = lib.dir("psx/saves");
    let emulator = lib.dir("retro/data");
    let link = lib.root.join("linked");
    std::os::unix::fs::symlink(lib._temp.path(), &link).unwrap();
    let found = lib.look(std::slice::from_ref(&emulator));
    assert_eq!(found.empty, []);
    let kept: BTreeMap<_, _> = found.kept.iter().cloned().collect();
    assert_eq!(kept.get(&hidden), Some(&KeptBecause::HiddenFiles));
    assert_eq!(kept.get(&saves), Some(&KeptBecause::SavesOrEmulator));
    assert_eq!(kept.get(&emulator), Some(&KeptBecause::SavesOrEmulator));
    assert_eq!(kept.get(&link), Some(&KeptBecause::Link));
}

#[test]
fn an_empty_library_folder_itself_stays() {
    let lib = Lib::new();
    let found = lib.look(&[]);
    assert_eq!(found.empty, []);
    assert_eq!(found.kept, [(lib.root.clone(), KeptBecause::LibraryRoot)]);
}

/// A place where something is mounted is not entered and never goes.
#[test]
fn a_mount_point_stays() {
    let lib = Lib::new();
    let archive = lib.dir("nes/archive");
    let cancel = AtomicBool::new(false);
    let mut look = Look {
        roots: BTreeSet::from([lib.root.clone()]),
        protected: &[],
        mounts: BTreeSet::from([archive.clone()]),
        planned: BTreeSet::new(),
        cancel: &cancel,
        progress: &|_| {},
        found: Found::default(),
        only_whole: false,
        known: BTreeMap::new(),
    };
    look.folder(&lib.root, 0);
    assert_eq!(look.found.empty, []);
    assert_eq!(
        look.found.kept,
        [(archive.clone(), KeptBecause::OtherDrive)]
    );
    // One mounted after the look is refused at the last moment too.
    let folder = &lib.look(&[]).empty[0];
    assert!(remove_one(folder, &BTreeSet::from([archive.clone()])).is_err());
    assert!(archive.is_dir());
}

#[test]
fn a_folder_that_changed_since_the_look_stays() {
    let lib = Lib::new();
    let (filled, replaced) = (lib.dir("a/filled"), lib.dir("a/replaced"));
    let found = lib.look(&[]);
    lib.file("a/filled/new.nes");
    // Moved aside rather than removed, so its number is not given again.
    std::fs::rename(&replaced, lib.journal.with_file_name("aside")).unwrap();
    lib.dir("a/replaced");
    let outcome = lib.remove(&found.empty);
    assert_eq!(outcome.done, Vec::<PathBuf>::new());
    assert_eq!(outcome.left.len(), 3);
    assert!(filled.join("new.nes").is_file() && replaced.is_dir());
    assert!(removals(&lib.journal)[0].undone, "nothing to undo");
}

/// The folder a drive is connected at is there, the drive is not: folders made
/// now would land on another drive.
#[test]
fn undo_waits_until_the_drive_is_connected_again() {
    let lib = Lib::new();
    let drive = lib.dir("drive");
    let gone = lib.dir("drive/old");
    let found = lib.look(&[]);
    let id = new_removal_id();
    let old = &found.empty[..1];
    assert_eq!(old[0].path, gone);
    remove(&lib.journal, &id, old, &AtomicBool::new(false)).unwrap();

    let mut record = removals(&lib.journal).remove(0);
    assert_eq!(record.id, id, "the name the caller gave");
    let connected = std::mem::replace(&mut record.folders[0].drive, drive.clone());
    save(&lib.journal, &record).unwrap();
    let why = undo(&lib.journal, &id).unwrap_err();
    assert!(why.contains("not connected"), "{why}");
    assert!(drive.is_dir() && !gone.exists());

    // Refused is not used up.
    record.folders[0].drive = connected;
    save(&lib.journal, &record).unwrap();
    undo(&lib.journal, &id).unwrap();
    assert!(gone.is_dir());
}

/// Cut short, the record still names folders that never went: Undo makes the
/// missing ones and leaves the others, with what is in them now, alone.
#[test]
fn undo_after_a_removal_cut_short_makes_only_what_is_missing() {
    let lib = Lib::new();
    let (went, stayed) = (lib.dir("nes/went"), lib.dir("nes/stayed"));
    let found = lib.look(&[]);
    let record = Removal {
        id: new_removal_id(),
        at_unix: 1,
        folders: found.empty.clone(),
        undone: false,
    };
    save(&lib.journal, &record).unwrap();
    std::fs::remove_dir(&went).unwrap();
    lib.file("nes/stayed/new.nes");
    undo(&lib.journal, &record.id).unwrap();
    assert!(went.is_dir() && stayed.join("new.nes").is_file());
}

#[test]
fn a_library_folder_that_is_not_there_is_named() {
    let lib = Lib::new();
    let away = lib.root.join("away");
    let found = find(
        std::slice::from_ref(&away),
        &[],
        &AtomicBool::new(false),
        &|_| {},
    );
    assert_eq!(found.kept, [(away, KeptBecause::NotThere)]);
}

fn look_with_drives(roots: &[PathBuf], planned: &[PathBuf]) -> Found {
    search(
        roots,
        &[],
        mount_points(),
        planned.iter().cloned().collect(),
        &AtomicBool::new(false),
        &|_| {},
    )
}

/// The place of a drive that is not connected looks empty; it is never
/// offered, nor what lies in it, nor the folder that leads to it.
#[test]
fn the_place_of_a_disconnected_drive_is_never_offered() {
    let lib = Lib::new();
    let drive = lib.dir("drives/usb");
    lib.dir("drives/usb/left behind");
    let leads = lib.dir("network");
    let empty = lib.dir("nes/old");
    lib.file("nes/game.nes");
    let planned = [drive.clone(), leads.join("not made yet")];
    let found = look_with_drives(std::slice::from_ref(&lib.root), &planned);
    assert_eq!(paths(&found), [empty.as_path()]);
    let kept: BTreeMap<_, _> = found.kept.iter().cloned().collect();
    assert_eq!(kept.get(&drive), Some(&KeptBecause::MountPoint));
    assert_eq!(kept.get(&leads), Some(&KeptBecause::MountPoint));

    // A library folder on that drive: nothing in it is looked at.
    let on_drive = lib.dir("drives/usb/roms");
    let found = look_with_drives(std::slice::from_ref(&on_drive), &planned);
    assert_eq!(found.empty, []);
    assert_eq!(found.kept, [(on_drive, KeptBecause::MountPoint)]);
}

/// A library folder that is away still keeps the empty folder that leads to it.
#[test]
fn a_folder_that_leads_to_a_library_folder_stays() {
    let lib = Lib::new();
    let leads = lib.dir("drives");
    let found = look_with_drives(&[lib.root.clone(), leads.join("away")], &[]);
    assert_eq!(found.empty, []);
    let kept: BTreeMap<_, _> = found.kept.iter().cloned().collect();
    assert_eq!(kept.get(&leads), Some(&KeptBecause::LibraryRoot));
}

#[test]
fn the_places_of_drives_are_read_from_the_system() {
    let set = |names: &[&str]| -> BTreeSet<PathBuf> { names.iter().map(PathBuf::from).collect() };
    assert_eq!(
        fstab_places(
            "# UUID=0 /mnt/comment ext4\nUUID=1 /mnt/my\\040games ext4 noauto 0 2\n\n/swap none swap sw 0 0\n"
        ),
        set(&["/mnt/my games"])
    );
    assert_eq!(
        unit_places(
            "[Mount]\nWhat=/dev/sdx1\nWhere=/mnt/roms/\nWhere=%h/drive\n",
            Some(Path::new("/home/user"))
        ),
        set(&["/mnt/roms", "/home/user/drive"])
    );
    let read = |path: &Path| {
        assert_eq!(path, Path::new("/etc/auto.direct"));
        "/mnt/direct -fstype=nfs server:/games\n# no\n".to_string()
    };
    assert_eq!(
        autofs_places(
            "#x\n/net -hosts\n/- file:auto.direct\n+auto.master\n",
            &read
        ),
        set(&["/net", "/mnt/direct"])
    );
}

fn within(lib: &Lib, candidates: &[PathBuf], protected: &[PathBuf]) -> Found {
    find_within(
        candidates,
        std::slice::from_ref(&lib.root),
        protected,
        &AtomicBool::new(false),
        &|_| {},
    )
}

/// Only the folders asked for are looked at, each once, and nothing beside
/// them is named.
#[test]
fn only_the_named_folders_are_looked_at() {
    let lib = Lib::new();
    let (inner, old) = (lib.dir("nes/old/inner"), lib.root.join("nes/old"));
    lib.dir("nes/other");
    lib.dir("snes/beside/deep");
    lib.file("nes/game.nes");
    let counted = std::cell::RefCell::new(Vec::new());
    let found = find_within(
        &[old.clone(), inner.clone(), old.clone()],
        std::slice::from_ref(&lib.root),
        &[],
        &AtomicBool::new(false),
        &|done| counted.borrow_mut().push(done),
    );
    assert_eq!(paths(&found), [inner.as_path(), &old]);
    assert!(found.empty.iter().all(|folder| !folder.top_level));
    assert_eq!(found.looked_at, 2, "each once");
    assert_eq!(*counted.borrow(), [1, 2], "candidates, one named twice");
    // The same folders a look through everything names.
    let all = lib.look(&[]);
    assert!(found.empty.iter().all(|folder| all.empty.contains(folder)));
    assert_eq!(lib.remove(&found.empty).done.len(), 2);

    let nes = lib.root.join("nes");
    let found = within(&lib, std::slice::from_ref(&nes), &[]);
    assert_eq!(found.empty, [], "it holds a game");
    assert_eq!(found.looked_at, 1, "nothing in it was entered");
}

/// A folder that stays names none of its parts, except one asked for itself.
#[test]
fn a_named_folder_that_stays_does_not_name_its_parts() {
    let lib = Lib::new();
    let (nes, a, b) = (lib.root.join("nes"), lib.dir("nes/a"), lib.dir("nes/b"));
    lib.dir("nes/c");
    lib.file("nes/d/game.nes");
    assert_eq!(within(&lib, std::slice::from_ref(&nes), &[]).empty, []);
    let found = within(&lib, &[nes, b.clone(), a.clone()], &[]);
    let named: BTreeSet<_> = paths(&found).into_iter().collect();
    assert_eq!(named, BTreeSet::from([a.as_path(), &b]));
}

#[test]
fn a_named_top_folder_is_marked_and_a_library_folder_stays() {
    let lib = Lib::new();
    let nes = lib.dir("nes");
    let found = within(&lib, &[nes.clone(), lib.root.clone()], &[]);
    assert_eq!(paths(&found), [nes.as_path()]);
    assert!(found.empty[0].top_level);
    assert_eq!(found.kept, [(lib.root.clone(), KeptBecause::LibraryRoot)]);
}

/// Asking for a folder directly gets round none of the protections that
/// apply to a folder around it.
#[test]
fn a_named_folder_is_protected_by_what_is_around_it() {
    let lib = Lib::new();
    let hidden = lib.dir(".trash/old");
    let saves = lib.dir("psx/saves/slot");
    let emulator = lib.dir("retro/data/inside");
    let outside = lib._temp.path().join("elsewhere/empty");
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(outside.parent().unwrap(), lib.root.join("link")).unwrap();
    let linked = lib.root.join("link/empty");
    let gone = lib.root.join("nes/gone");
    let found = within(
        &lib,
        &[
            hidden.clone(),
            saves.clone(),
            emulator.clone(),
            linked.clone(),
            gone.clone(),
            outside.clone(),
            lib.root.join("../elsewhere/empty"),
        ],
        &[lib.root.join("retro/data")],
    );
    assert_eq!(found.empty, []);
    let kept: BTreeMap<_, _> = found.kept.iter().cloned().collect();
    assert_eq!(kept.len(), 5, "{kept:?}");
    assert_eq!(kept.get(&hidden), Some(&KeptBecause::HiddenFiles));
    assert_eq!(kept.get(&saves), Some(&KeptBecause::SavesOrEmulator));
    assert_eq!(kept.get(&emulator), Some(&KeptBecause::SavesOrEmulator));
    assert_eq!(kept.get(&linked), Some(&KeptBecause::Link));
    assert_eq!(kept.get(&gone), Some(&KeptBecause::NotThere));
    assert_eq!(
        lib.look(&[])
            .empty
            .iter()
            .filter(|f| f.path == saves)
            .count(),
        0
    );
}

#[test]
fn a_named_folder_on_a_drive_that_is_away_or_mounted_there_stays() {
    let lib = Lib::new();
    let (away, mounted) = (lib.dir("away/nes"), lib.dir("archive/nes"));
    let cancel = AtomicBool::new(false);
    let look = |root: &Path, planned: &Path| {
        search_within(
            &[away.clone(), mounted.clone()],
            &[root.to_path_buf()],
            &[],
            BTreeSet::from([lib.root.join("archive")]),
            BTreeSet::from([planned.to_path_buf()]),
            &cancel,
            &|_| {},
        )
    };
    let found = look(&lib.root, &lib.root.join("away"));
    assert_eq!(found.empty, []);
    let kept: BTreeMap<_, _> = found.kept.iter().cloned().collect();
    assert_eq!(kept.get(&away), Some(&KeptBecause::MountPoint));
    assert_eq!(kept.get(&mounted), Some(&KeptBecause::OtherDrive));
    // The whole library folder is on a drive that is away.
    let found = look(&lib.root, &lib.root);
    assert_eq!(found.empty, []);
    assert_eq!(found.kept, [(lib.root.clone(), KeptBecause::MountPoint)]);
}

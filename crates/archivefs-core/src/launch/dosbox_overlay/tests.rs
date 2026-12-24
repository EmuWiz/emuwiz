use super::*;
use std::fs;

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    store: OverlayStore,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir_all(root.join("library")).unwrap();
    World {
        store: OverlayStore::at(root.join("data/dos-overlays")),
        _dir: dir,
        root,
    }
}

impl World {
    /// A real game folder with a `dosbox.conf`.
    fn game(&self, name: &str) -> RealFolder {
        let folder = self.root.join("store").join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("dosbox.conf"),
            format!("[autoexec]\n{name}.exe\n"),
        )
        .unwrap();
        RealFolder::inspect(&folder).unwrap()
    }

    fn row(&self, name: &str) -> PathBuf {
        self.root.join("library").join(name)
    }

    /// Every layer folder in the store, by name.
    fn layers(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(self.store.root())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

fn save(overlay: &GameOverlay, text: &str) {
    fs::write(overlay.mount.upper.join("SAVE.DAT"), text).unwrap();
}

fn saved(overlay: &GameOverlay) -> Option<String> {
    fs::read_to_string(overlay.mount.upper.join("SAVE.DAT")).ok()
}

fn journal_of(overlay: &GameOverlay) -> String {
    fs::read_to_string(overlay.folder.join(JOURNAL_FILE)).unwrap()
}

#[test]
fn the_mount_step_is_a_constant_script_and_paths_are_only_ever_arguments() {
    // The script is fixed text: nothing is formatted into it.
    assert!(MOUNT_SCRIPT.starts_with("set -eu\n"));
    assert!(!MOUNT_SCRIPT.contains('{') && !MOUNT_SCRIPT.contains('}'));
    assert!(!MOUNT_SCRIPT.contains('`') && !MOUNT_SCRIPT.contains("$("));
    assert!(MOUNT_SCRIPT.ends_with("exec \"$@\"\n"));
    // Every program in it is the fixed absolute mount program; a failing
    // step ends the script before `exec` because of `set -e`.
    let commands: Vec<_> = MOUNT_SCRIPT
        .lines()
        .filter(|line| line.starts_with('/'))
        .collect();
    assert_eq!(commands.len(), 3);
    assert!(
        commands
            .iter()
            .all(|line| line.starts_with(&format!("{MOUNT_PATH} ")))
    );
    // Every parameter and variable is used inside double quotes.
    for line in MOUNT_SCRIPT.lines() {
        for (at, _) in line.match_indices('$') {
            assert_eq!(&line[at - 1..at], "\"", "unquoted in: {line}");
        }
    }

    // A hostile game folder name stays one argument and never reaches the
    // script or the option string.
    let hostile = PathBuf::from("/games/Keen $(touch /tmp/x); rm,upperdir=/etc:\"x");
    let mount = OverlayMount {
        real: hostile.clone(),
        lower: "/data/dos-overlays/k/lower".into(),
        upper: "/data/dos-overlays/k/upper".into(),
        work: "/data/dos-overlays/k/work".into(),
        merged: "/data/dos-overlays/k/merged".into(),
    };
    let sandbox = PreparedProcessCommand {
        executable: "/usr/bin/bwrap".into(),
        arguments: vec!["--bind".into(), "/data/dos-overlays/k/merged".into()],
        working_directory: None,
    };
    let wrapped = wrap_in_overlay(&mount, sandbox).unwrap();
    assert_eq!(wrapped.executable, PathBuf::from(ENV_PATH));
    let arguments: Vec<String> = wrapped
        .arguments
        .iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        arguments,
        [
            "-i",
            UNSHARE_PATH,
            "--user",
            "--map-root-user",
            "--mount",
            "--propagation",
            "private",
            "--",
            SHELL_PATH,
            "-c",
            MOUNT_SCRIPT,
            "emuwiz-dos-overlay",
            hostile.to_str().unwrap(),
            "/data/dos-overlays/k/lower",
            "lowerdir=/data/dos-overlays/k/lower,upperdir=/data/dos-overlays/k/upper,workdir=/data/dos-overlays/k/work,userxattr",
            "/data/dos-overlays/k/merged",
            "/usr/bin/bwrap",
            "--bind",
            "/data/dos-overlays/k/merged",
        ]
    );
}

#[test]
fn a_data_folder_the_overlay_cannot_name_is_refused_by_name() {
    for bad in [
        "/data,x/upper",
        "/data:x/upper",
        "/data\\x/upper",
        "relative/upper",
    ] {
        let mount = OverlayMount {
            real: "/games/Keen".into(),
            lower: "/data/lower".into(),
            upper: bad.into(),
            work: "/data/work".into(),
            merged: "/data/merged".into(),
        };
        let sandbox = PreparedProcessCommand {
            executable: "/usr/bin/bwrap".into(),
            arguments: Vec::new(),
            working_directory: None,
        };
        let refusal = wrap_in_overlay(&mount, sandbox).unwrap_err();
        assert!(refusal.contains(bad), "{refusal}");
    }
}

#[test]
fn the_same_game_gets_the_same_layer_every_time() {
    let world = world();
    let game = world.game("keen");
    let row = world.row("Keen");
    let first = world.store.open(&row, &game, "c1").unwrap();
    assert!(!first.has_changes());
    save(&first, "level 3");
    let second = world.store.open(&row, &game, "c1").unwrap();
    assert_eq!(second, first);
    assert_eq!(saved(&second).as_deref(), Some("level 3"));
    assert_eq!(world.layers().len(), 1);
    assert_eq!(second.mount.real, game.path);
    // The read-only lookup finds it and makes nothing.
    assert_eq!(world.store.existing(&row, &game, "c1"), Some(first));
    let never = OverlayStore::at(world.root.join("data/never"));
    assert_eq!(never.existing(&row, &game, "c1"), None);
    assert!(!never.root().exists());
}

#[test]
fn renaming_the_game_in_the_library_keeps_its_save() {
    let world = world();
    let game = world.game("keen");
    let before = world.store.open(&world.row("Keen"), &game, "c1").unwrap();
    save(&before, "level 3");
    // The library row is renamed; the link still leads to the same folder.
    let after = world
        .store
        .open(&world.row("Commander Keen (1990)"), &game, "c1")
        .unwrap();
    assert_ne!(after.folder, before.folder);
    assert_eq!(saved(&after).as_deref(), Some("level 3"));
    // Brought over, not copied, and no second empty layer beside it.
    assert!(!before.folder.exists());
    assert_eq!(world.layers().len(), 1);
    assert!(journal_of(&after).contains("adopted"));
}

#[test]
fn a_moved_real_folder_is_recognised_by_what_it_is() {
    let world = world();
    let game = world.game("keen");
    let row = world.row("Keen");
    save(&world.store.open(&row, &game, "c1").unwrap(), "level 3");
    // The real folder is renamed on its disk and the library row with it.
    let moved = world.root.join("store/keen-moved");
    fs::rename(&game.path, &moved).unwrap();
    let moved = RealFolder::inspect(&moved).unwrap();
    let after = world
        .store
        .open(&world.row("Keen moved"), &moved, "c1")
        .unwrap();
    assert_eq!(saved(&after).as_deref(), Some("level 3"));
    assert_eq!(after.mount.real, moved.path);
    assert_eq!(world.layers().len(), 1);
}

#[test]
fn a_link_pointed_at_another_copy_of_the_same_game_keeps_its_save() {
    let world = world();
    let first = world.game("keen");
    let copy = world.game("keen-copy");
    let row = world.row("Keen");
    save(&world.store.open(&row, &first, "same").unwrap(), "level 3");
    // Same library path, same dosbox.conf, another folder.
    let after = world.store.open(&row, &copy, "same").unwrap();
    assert_eq!(saved(&after).as_deref(), Some("level 3"));
    assert_eq!(after.mount.real, copy.path);
    assert_eq!(world.layers().len(), 1);
}

#[test]
fn a_different_game_at_the_old_path_does_not_inherit_the_save() {
    let world = world();
    let keen = world.game("keen");
    let doom = world.game("doom");
    let row = world.row("Game");
    save(
        &world.store.open(&row, &keen, "keen-conf").unwrap(),
        "keen level 3",
    );
    // The library path now leads to a different game.
    let other = world.store.open(&row, &doom, "doom-conf").unwrap();
    assert_eq!(saved(&other), None);
    assert!(!other.has_changes());
    // Keen's progress was set aside, not deleted...
    let layers = world.layers();
    assert_eq!(layers.len(), 2, "{layers:?}");
    let aside = layers
        .iter()
        .find(|name| name.contains(".set-aside-"))
        .expect("the other game's layer is kept under a new name");
    assert_eq!(
        fs::read_to_string(world.store.root().join(aside).join("upper/SAVE.DAT")).unwrap(),
        "keen level 3"
    );
    // ...and Keen gets it back wherever it is in the library now.
    let back = world
        .store
        .open(&world.row("Keen"), &keen, "keen-conf")
        .unwrap();
    assert_eq!(saved(&back).as_deref(), Some("keen level 3"));
    assert_eq!(world.layers().len(), 2);
    let again = world.store.open(&row, &doom, "doom-conf").unwrap();
    assert_eq!(saved(&again), None);
}

#[test]
fn reset_moves_the_changes_aside_and_deletes_nothing() {
    let world = world();
    let game = world.game("keen");
    let overlay = world.store.open(&world.row("Keen"), &game, "c1").unwrap();
    assert_eq!(overlay.reset().unwrap(), None);
    save(&overlay, "level 3");
    let kept = overlay.reset().unwrap().expect("changes were moved aside");
    assert_eq!(kept.parent(), Some(overlay.folder.as_path()));
    assert!(
        kept.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("upper.reset-")
    );
    assert_eq!(
        fs::read_to_string(kept.join("SAVE.DAT")).unwrap(),
        "level 3"
    );
    assert!(!overlay.has_changes());
    assert!(journal_of(&overlay).contains("reset: the game's changes were moved to"));
    // The game still opens the same (now empty) layer, and a second reset
    // keeps both sets of changes.
    let again = world.store.open(&world.row("Keen"), &game, "c1").unwrap();
    assert_eq!(again, overlay);
    save(&again, "level 1");
    let second = again.reset().unwrap().unwrap();
    assert_ne!(second, kept);
    assert_eq!(
        fs::read_to_string(kept.join("SAVE.DAT")).unwrap(),
        "level 3"
    );
    assert_eq!(
        fs::read_to_string(second.join("SAVE.DAT")).unwrap(),
        "level 1"
    );
    // The original was never involved.
    assert_eq!(fs::read_dir(&game.path).unwrap().count(), 1);
}

#[test]
fn kept_changes_that_replace_a_reviewed_file_stop_the_start() {
    let world = world();
    let game = world.game("keen");
    let overlay = world.store.open(&world.row("Keen"), &game, "c1").unwrap();
    let config = game.path.join("dosbox.conf");
    let start = game.path.join("BIN/KEEN.EXE");
    let reviewed = [config.as_path(), start.as_path()];
    // Saves and other files are fine.
    save(&overlay, "level 3");
    fs::create_dir(overlay.mount.upper.join("bin")).unwrap();
    fs::write(overlay.mount.upper.join("bin/SCORES.DAT"), "1").unwrap();
    assert_eq!(changes_replace_reviewed_file(&overlay, &reviewed), None);
    // The start program under a name DOS treats as the same.
    fs::write(overlay.mount.upper.join("bin/keen.exe"), "other").unwrap();
    let reason = changes_replace_reviewed_file(&overlay, &reviewed).unwrap();
    assert!(
        reason.contains("KEEN.EXE") && reason.contains("Reset"),
        "{reason}"
    );
    fs::remove_file(overlay.mount.upper.join("bin/keen.exe")).unwrap();
    // The configuration.
    fs::write(overlay.mount.upper.join("DOSBOX.CONF"), "[autoexec]\n").unwrap();
    assert!(changes_replace_reviewed_file(&overlay, &reviewed).is_some());
    fs::remove_file(overlay.mount.upper.join("DOSBOX.CONF")).unwrap();
    assert_eq!(changes_replace_reviewed_file(&overlay, &reviewed), None);
    // A file outside the game folder is never accepted as reviewed.
    assert!(changes_replace_reviewed_file(&overlay, &[Path::new("/elsewhere/x")]).is_some());
}

/// Owner instruction 11 (2026-12-05): Reset keeps recoverable progress.
#[test]
fn reset_changes_can_be_brought_back_exactly_and_neither_action_deletes() {
    let world = world();
    let game = world.game("keen");
    let overlay = world.store.open(&world.row("Keen"), &game, "c1").unwrap();
    save(&overlay, "first");
    let first = overlay.reset().unwrap().unwrap();
    assert_eq!(
        overlay
            .earlier()
            .iter()
            .map(|kept| &kept.path)
            .collect::<Vec<_>>(),
        vec![&first]
    );
    assert_eq!(overlay.earlier()[0].reason, SetAsideReason::Reset);
    overlay.set_kept_by_player(&first, true).unwrap();
    assert!(overlay.earlier()[0].kept_by_player);
    // Straight after a reset the layer is empty: bringing it back moves
    // nothing aside.
    assert_eq!(overlay.use_again(&first).unwrap(), None);
    assert_eq!(saved(&overlay).as_deref(), Some("first"));
    assert!(overlay.earlier().is_empty());
    // With newer changes in place, those are moved aside, not lost.
    let first = overlay.reset().unwrap().unwrap();
    save(&overlay, "second");
    let second = overlay.use_again(&first).unwrap().expect("moved aside");
    assert_eq!(saved(&overlay).as_deref(), Some("first"));
    assert!(overlay.use_again(&second).unwrap().is_some());
    assert_eq!(saved(&overlay).as_deref(), Some("second"));
    assert_eq!(overlay.earlier().len(), 1);
    // Anything that is not one of this game's earlier changes is refused.
    assert!(overlay.use_again(&overlay.mount.real).is_err());
    assert!(overlay.use_again(&overlay.mount.upper).is_err());
    assert_eq!(saved(&overlay).as_deref(), Some("second"));
    assert!(journal_of(&overlay).contains("brought back"));
}

/// A folder that cannot be read counts for nothing: its size is never given
/// as exact, nor as zero.
#[test]
fn what_is_left_is_given_as_the_least_it_can_be() {
    assert_eq!(least_left(0), None);
    assert!(least_left(7).unwrap().starts_with("at least "));
    let error = std::io::Error::other("refused");
    let said = partly_removed(Path::new("/nowhere/.upper.removing"), &error);
    assert!(said.contains("What is left is in"), "{said}");
}

/// The same for the sizes in the lists: "at least" when a part could not be
/// read, and never zero for what could not be read at all.
#[test]
fn a_size_that_could_not_be_counted_whole_says_so() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("made up");
    let closed = folder.join("closed");
    std::fs::create_dir_all(&closed).unwrap();
    std::fs::write(folder.join("A.DAT"), [0u8; 1500]).unwrap();
    std::fs::write(closed.join("B.DAT"), [0u8; 500]).unwrap();
    assert_eq!(count(&folder), Counted::exact(2000));
    assert_eq!(count(&folder).words(), "2.0 KB");

    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
    let counted = count(&folder);
    // An administrator (some test machines) reads it all the same.
    let expected = if std::fs::read_dir(&closed).is_ok() {
        Counted::exact(2000)
    } else {
        Counted {
            bytes: 1500,
            whole: false,
        }
    };
    std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(counted, expected);

    let partly = Counted {
        bytes: 1500,
        whole: false,
    };
    assert_eq!(partly.words(), "at least 1.5 KB");
    let nothing = count(&dir.path().join("not there"));
    assert!(!nothing.is_known());
    assert_eq!(nothing.words(), "size not known");
    assert_eq!(
        count(&dir.path().join("made up/A.DAT")).words(),
        "size not known"
    );
    std::fs::create_dir(dir.path().join("empty")).unwrap();
    assert_eq!(count(&dir.path().join("empty")).words(), "0 bytes");
}

/// Review R1 of #776: when the removal's journal line cannot be written,
/// nothing is deleted and the folder is put back where it was.
#[test]
fn a_removal_that_cannot_be_written_down_deletes_nothing() {
    let world = world();
    let game = world.game("keen");
    let overlay = world.store.open(&world.row("Keen"), &game, "c1").unwrap();
    save(&overlay, "level 3");
    let kept = overlay.reset().unwrap().expect("changes were moved aside");
    let journal = overlay.folder.join(JOURNAL_FILE);
    fs::remove_file(&journal).unwrap();
    fs::create_dir(&journal).unwrap();

    let refused = overlay
        .remove_folder(&kept, "earlier saved disk")
        .unwrap_err();

    assert!(refused.contains("nothing was removed"), "{refused}");
    assert_eq!(
        fs::read_to_string(kept.join("SAVE.DAT")).unwrap(),
        "level 3"
    );
}

#[test]
fn only_a_removal_emuwiz_began_itself_is_listed_and_finished() {
    let world = world();
    let game = world.game("keen");
    let overlay = world.store.open(&world.row("Keen"), &game, "c1").unwrap();
    save(&overlay, "level 3");
    let kept = overlay.reset().unwrap().unwrap();
    let left = overlay.folder.join(format!(
        ".{}.removing",
        kept.file_name().unwrap().to_string_lossy()
    ));
    fs::rename(&kept, &left).unwrap();
    // Not names a removal ever makes, and a link with such a name.
    for name in [
        ".removing",
        ".notes.removing",
        ".upper.removing",
        "x.removing",
    ] {
        fs::create_dir(overlay.folder.join(name)).unwrap();
    }
    let link = overlay.folder.join(".copy.reset-1700000000.removing");
    std::os::unix::fs::symlink(&game.path, &link).unwrap();

    assert_eq!(overlay.unfinished_removals(), vec![left.clone()]);
    for other in [
        overlay.folder.join(".notes.removing"),
        link,
        overlay.mount.upper.clone(),
        game.path.clone(),
    ] {
        assert!(overlay.finish_removal(&other).is_err());
        assert!(other.exists());
    }
    assert_eq!(overlay.finish_removal(&left).unwrap(), 7);
    assert!(!left.exists());
    assert!(overlay.unfinished_removals().is_empty());
    assert!(journal_of(&overlay).contains("removal finished by the player"));
}

#[test]
fn bringing_back_that_was_cut_off_is_told_with_both_places_until_it_is_settled() {
    let world = world();
    let game = world.game("keen");
    let overlay = world.store.open(&world.row("Keen"), &game, "c1").unwrap();
    save(&overlay, "first");
    let first = overlay.reset().unwrap().unwrap();
    save(&overlay, "second");
    assert_eq!(overlay.interrupted_use_again(), None);
    // Exactly the steps of `use_again` before its last rename.
    journal(
        &overlay.folder,
        &format!("{BRINGING_BACK}{}", first.display()),
    )
    .unwrap();
    let second = move_aside_for(
        &overlay.mount.upper,
        "upper",
        SetAsideReason::ReplacedByEarlier,
    )
    .unwrap();

    let told = Some(InterruptedUseAgain {
        chosen: first.clone(),
        moved_aside: vec![second.clone()],
    });
    assert_eq!(overlay.interrupted_use_again(), told);
    // Making the layer ready again (an empty one) does not hide it.
    let again = world.store.open(&world.row("Keen"), &game, "c1").unwrap();
    assert_eq!(again.interrupted_use_again(), told);

    overlay.use_again(&first).unwrap();
    assert_eq!(saved(&overlay).as_deref(), Some("first"));
    assert_eq!(overlay.interrupted_use_again(), None);
    overlay.reset().unwrap();
    assert_eq!(overlay.interrupted_use_again(), None);
    assert_eq!(
        fs::read_to_string(second.join("SAVE.DAT")).unwrap(),
        "second"
    );
}

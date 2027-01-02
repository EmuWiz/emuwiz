//! Nested archive mounts inside a source. The `real_*` tests mount actual
//! ratarmount (FUSE) views of small tar files; they are skipped, with a
//! message, where `ratarmount` or `fusermount3` is unavailable.
use super::super::*;
use super::NestedMountState;
use crate::dat::archive_mounts::ArchiveMounts;
use std::process::{Child, Command, Stdio};

fn temp_dir(name: &str) -> PathBuf {
    let dir = env::temp_dir().join(format!(
        "archivefs-nested-mount-{name}-{}-{}",
        std::process::id(),
        now_unix_seconds()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn config_for(source: &Path, mount_root: &Path) -> Config {
    Config {
        configured_source_roots: Some(vec![source.to_path_buf()]),
        source_folders: vec![source.to_path_buf()],
        mount_root: mount_root.to_path_buf(),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    }
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn on_path(program: &str) -> Option<PathBuf> {
    env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|dir| Path::new(dir).join(program))
        .find(|candidate| candidate.is_file())
}

fn fuse_available() -> bool {
    let ok = on_path("ratarmount").is_some()
        && (on_path("fusermount3").is_some() || on_path("fusermount").is_some())
        && Path::new("/dev/fuse").exists();
    if !ok {
        eprintln!("skipped: ratarmount/fusermount or /dev/fuse unavailable");
    }
    ok
}

/// A tar of `files` with fixed timestamps, so the same list always yields
/// the same archive content.
fn make_tar(dir: &Path, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let staging = dir.join(format!("{name}.staging"));
    let _ = fs::remove_dir_all(&staging);
    for (path, bytes) in files {
        write(&staging.join(path), bytes);
    }
    let tar = dir.join(format!("{name}.tar"));
    let status = Command::new("tar")
        .arg("--mtime=@1700000000")
        .arg("--owner=0")
        .arg("--group=0")
        .arg("-cf")
        .arg(&tar)
        .arg("-C")
        .arg(&staging)
        .arg(".")
        .status()
        .unwrap();
    assert!(status.success());
    tar
}

fn mount_id(path: &Path) -> Option<u64> {
    crate::catalogue_health::directory_mount(path)
        .ok()
        .map(|mount| mount.mount_id)
}

struct Ratar {
    mount_point: PathBuf,
    child: Option<Child>,
}

impl Ratar {
    fn mount(tar: &Path, mount_point: &Path) -> Self {
        fs::create_dir_all(mount_point).unwrap();
        let parent = mount_id(mount_point.parent().unwrap());
        let child = Command::new("ratarmount")
            .arg("-f")
            .arg(tar)
            .arg(mount_point)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut fixture = Self {
            mount_point: mount_point.to_path_buf(),
            child: Some(child),
        };
        for _ in 0..300 {
            if mount_id(mount_point).is_some() && mount_id(mount_point) != parent {
                return fixture;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        fixture.unmount();
        panic!("ratarmount did not mount {}", mount_point.display());
    }

    fn unmount(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let program = if on_path("fusermount3").is_some() {
            "fusermount3"
        } else {
            "fusermount"
        };
        let _ = Command::new(program)
            .arg("-u")
            .arg(&self.mount_point)
            .stderr(Stdio::null())
            .status();
        let _ = child.wait();
    }
}

impl Drop for Ratar {
    fn drop(&mut self) {
        self.unmount();
    }
}

struct Fixture {
    root: PathBuf,
    source: PathBuf,
    mount_point: PathBuf,
    config: Config,
    database: Database,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = temp_dir(name);
        let source = root.join("games");
        write(&source.join("top.zip"), b"top");
        write(&source.join("gone.zip"), b"gone");
        let mount_point = source.join("gba/ratarmount");
        fs::create_dir_all(&mount_point).unwrap();
        let config = config_for(&source, &root.join("virtual"));
        let database = Database::open_or_create(root.join("library.sqlite3")).unwrap();
        Self {
            root,
            source,
            mount_point,
            config,
            database,
        }
    }

    fn tar(&self, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
        make_tar(&self.root, name, files)
    }

    fn scan(&mut self) -> ScanPersistSummary {
        let summary = scan_and_persist(&mut self.database, &self.config, "nested-test").unwrap();
        assert!(
            summary.folder_errors.is_empty(),
            "{:?}",
            summary.folder_errors
        );
        summary
    }

    fn row(&self, relative: &str) -> Option<PersistedArchive> {
        let path = self.source.join(relative);
        self.database
            .load_archives()
            .unwrap()
            .into_iter()
            .find(|archive| archive.absolute_path == path)
    }

    fn missing(&self, relative: &str) -> bool {
        self.row(relative)
            .unwrap_or_else(|| panic!("{relative} has a catalogue row"))
            .last_verified_missing_at
            .is_some()
    }

    fn rows(&self) -> usize {
        self.database.load_archives().unwrap().len()
    }
}

fn mount_state(summary: &ScanPersistSummary) -> NestedMountState {
    assert_eq!(
        summary.nested_mounts.len(),
        1,
        "{:?}",
        summary.nested_mounts
    );
    summary.nested_mounts[0].state
}

const GAMES: &[(&str, &[u8])] = &[("Alpha.gba", b"alpha rom"), ("Beta.gba", b"beta rom")];

#[test]
fn real_archive_mount_is_indexed_reconciled_and_reaccepted_after_a_restart() {
    if !fuse_available() {
        return;
    }
    let mut fx = Fixture::new("restart");
    let tar = fx.tar("collection", GAMES);
    let mut mounted = Ratar::mount(&tar, &fx.mount_point);
    // A symlink to the mount is never followed into it.
    std::os::unix::fs::symlink(&fx.mount_point, fx.source.join("link")).unwrap();

    let first = fx.scan();
    assert_eq!(mount_state(&first), NestedMountState::New);
    assert_eq!(first.nested_mounts[0].archives, 2);
    assert_eq!(fx.rows(), 4, "top, gone and both games inside the mount");
    assert!(fx.row("gba/ratarmount/Alpha.gba").is_some());
    assert!(fx.row("link/Alpha.gba").is_none());

    fs::remove_file(fx.source.join("gone.zip")).unwrap();
    let second = fx.scan();
    assert_eq!(mount_state(&second), NestedMountState::Verified);
    assert!(
        fx.missing("gone.zip"),
        "the rest of the source reconciles again"
    );
    assert!(!fx.missing("top.zip"));
    assert!(!fx.missing("gba/ratarmount/Alpha.gba"));
    assert!(!fx.missing("gba/ratarmount/Beta.gba"));

    // A reboot: the same archive comes back as a new mount instance.
    mounted.unmount();
    let mut remounted = Ratar::mount(&tar, &fx.mount_point);
    let third = fx.scan();
    assert_eq!(mount_state(&third), NestedMountState::Restarted);
    assert!(!fx.missing("gba/ratarmount/Alpha.gba"));
    assert_eq!(fx.rows(), 4, "no duplicate identities after a restart");
    let fourth = fx.scan();
    assert_eq!(mount_state(&fourth), NestedMountState::Verified);
    remounted.unmount();
    let _ = fs::remove_dir_all(&fx.root);
}

#[test]
fn real_changed_archive_is_reread_and_reconciled_only_from_the_next_scan() {
    if !fuse_available() {
        return;
    }
    let mut fx = Fixture::new("changed");
    let old = fx.tar("old", GAMES);
    let new = fx.tar(
        "new",
        &[("Alpha.gba", b"alpha rom"), ("Gamma.gba", b"gamma rom")],
    );
    let mut mounted = Ratar::mount(&old, &fx.mount_point);
    fx.scan();
    assert_eq!(mount_state(&fx.scan()), NestedMountState::Verified);
    mounted.unmount();

    let mut replaced = Ratar::mount(&new, &fx.mount_point);
    let changed = fx.scan();
    assert_eq!(mount_state(&changed), NestedMountState::Changed);
    assert!(
        fx.row("gba/ratarmount/Gamma.gba").is_some(),
        "new game indexed"
    );
    assert!(
        !fx.missing("gba/ratarmount/Beta.gba"),
        "never marked missing on the scan that saw the change"
    );
    assert_eq!(mount_state(&fx.scan()), NestedMountState::Verified);
    assert!(
        fx.missing("gba/ratarmount/Beta.gba"),
        "reconciled once stable"
    );
    assert!(!fx.missing("gba/ratarmount/Alpha.gba"));
    replaced.unmount();
    let _ = fs::remove_dir_all(&fx.root);
}

#[test]
fn real_unmounted_archive_keeps_its_games_while_the_rest_reconciles() {
    if !fuse_available() {
        return;
    }
    let mut fx = Fixture::new("unmounted");
    let tar = fx.tar("collection", GAMES);
    let mut mounted = Ratar::mount(&tar, &fx.mount_point);
    fx.scan();
    fx.scan();
    mounted.unmount();

    fs::remove_file(fx.source.join("gone.zip")).unwrap();
    let summary = fx.scan();
    assert_eq!(mount_state(&summary), NestedMountState::Unavailable);
    assert!(!fx.missing("gba/ratarmount/Alpha.gba"));
    assert!(!fx.missing("gba/ratarmount/Beta.gba"));
    assert!(fx.missing("gone.zip"));
    let _ = fs::remove_dir_all(&fx.root);
}

#[test]
fn real_mount_replaced_or_removed_during_a_scan_saves_nothing_from_it() {
    if !fuse_available() {
        return;
    }
    let mut fx = Fixture::new("mid-scan");
    let tar = fx.tar("collection", GAMES);
    let other = fx.tar("other", &[("Substitute.gba", b"not the same")]);
    let mounted = Ratar::mount(&tar, &fx.mount_point);
    fx.scan();
    fx.scan();

    // Substituted after discovery read the original mount.
    let slot = std::rc::Rc::new(std::cell::RefCell::new(Some(mounted)));
    let replacement = std::rc::Rc::new(std::cell::RefCell::new(None));
    {
        let (slot, replacement) = (slot.clone(), replacement.clone());
        let (other, mount_point) = (other.clone(), fx.mount_point.clone());
        super::test_hook::after_discovery(move || {
            slot.borrow_mut().take().unwrap().unmount();
            *replacement.borrow_mut() = Some(Ratar::mount(&other, &mount_point));
        });
    }
    fs::remove_file(fx.source.join("gone.zip")).unwrap();
    let summary = fx.scan();
    assert_eq!(mount_state(&summary), NestedMountState::Failed);
    assert!(fx.row("gba/ratarmount/Substitute.gba").is_none());
    assert!(!fx.missing("gba/ratarmount/Alpha.gba"));
    assert!(fx.missing("gone.zip"), "the parent source still completed");

    // Removed after discovery: nothing from it saved, nothing called missing.
    replacement.borrow_mut().take().unwrap().unmount();
    let mut again = Ratar::mount(&tar, &fx.mount_point);
    fx.scan();
    super::test_hook::after_discovery({
        let mount_point = fx.mount_point.clone();
        move || {
            let _ = Command::new(if on_path("fusermount3").is_some() {
                "fusermount3"
            } else {
                "fusermount"
            })
            .arg("-u")
            .arg(&mount_point)
            .status();
        }
    });
    let summary = fx.scan();
    assert_eq!(mount_state(&summary), NestedMountState::Failed);
    assert!(!fx.missing("gba/ratarmount/Alpha.gba"));
    assert!(!fx.missing("gba/ratarmount/Beta.gba"));
    again.unmount();
    let _ = fs::remove_dir_all(&fx.root);
}

/// The same archive remounted after its identity was recorded but before
/// games are saved: identical metadata, likely the same device number, a
/// new instance. Nothing from that scan is saved for the source.
#[test]
fn real_identical_remount_before_saving_rolls_the_source_back() {
    if !fuse_available() {
        return;
    }
    let mut fx = Fixture::new("before-persist");
    let tar = fx.tar("collection", GAMES);
    let mounted = Ratar::mount(&tar, &fx.mount_point);
    fx.scan();
    fx.scan();
    let slot = std::rc::Rc::new(std::cell::RefCell::new(Some(mounted)));
    let replacement = std::rc::Rc::new(std::cell::RefCell::new(None));
    {
        let (slot, replacement) = (slot.clone(), replacement.clone());
        let (tar, mount_point) = (tar.clone(), fx.mount_point.clone());
        super::test_hook::before_persist(move || {
            slot.borrow_mut().take().unwrap().unmount();
            *replacement.borrow_mut() = Some(Ratar::mount(&tar, &mount_point));
        });
    }
    fs::remove_file(fx.source.join("gone.zip")).unwrap();
    write(&fx.source.join("new.zip"), b"new");
    let summary = scan_and_persist(&mut fx.database, &fx.config, "nested-test").unwrap();
    assert_eq!(
        summary.folder_errors.len(),
        1,
        "{:?}",
        summary.folder_errors
    );
    assert!(
        fx.row("new.zip").is_none(),
        "the source refresh was rolled back"
    );
    assert!(!fx.missing("gone.zip"));
    assert!(!fx.missing("gba/ratarmount/Alpha.gba"));

    // The next scan sees a normal restart and completes.
    let next = fx.scan();
    assert_eq!(mount_state(&next), NestedMountState::Restarted);
    assert!(fx.row("new.zip").is_some());
    assert!(fx.missing("gone.zip"));
    replacement.borrow_mut().take().unwrap().unmount();
    let _ = fs::remove_dir_all(&fx.root);
}

/// Device and inode cannot tell FUSE instances apart (device numbers are
/// reused, the root inode is constant), so an owner is the exact mount
/// instance: the same device/inode with any other mount ID is refused, both
/// by the settled owner check and by per-game revalidation.
#[test]
fn real_area_owner_is_pinned_to_its_mount_instance() {
    if !fuse_available() {
        return;
    }
    let fx = Fixture::new("owner-instance");
    let tar = fx.tar("collection", GAMES);
    let mut mounted = Ratar::mount(&tar, &fx.mount_point);
    let source = crate::catalogue_health::BoundRoot::open(&fx.source).unwrap();
    let live = crate::catalogue_health::open_area(&source, &fx.mount_point).unwrap();
    let owner = super::AreaOwner {
        root: fx.mount_point.clone(),
        identity: (live.binding().device, live.binding().inode),
        mount_id: live.mount_id,
        archive_mount: live.is_archive_mount(),
    };
    assert!(owner.is_current());
    // The kernel's own words for a real archive mount.
    assert!(owner.archive_mount);
    let other_instance = super::AreaOwner {
        mount_id: live.mount_id + 1,
        ..owner.clone()
    };
    assert!(!other_instance.is_current());

    let config = config_for(&fx.source, &fx.root.join("virtual"));
    let discovery = ArchiveScanner::new(&config)
        .scan_archives_with_cache_excluding(&[], &[])
        .unwrap();
    let game = discovery
        .archives
        .iter()
        .find(|archive| archive.path.starts_with(&fx.mount_point))
        .unwrap();
    let within = |mount_id| {
        crate::revalidate_archive_within(
            game,
            Some((fx.mount_point.as_path(), owner.identity, mount_id, false)),
        )
    };
    within(owner.mount_id).unwrap();
    assert!(within(owner.mount_id + 1).is_err());
    // Open handles inside the mount would make the unmount busy.
    drop(live);
    drop(source);
    mounted.unmount();
    let _ = fs::remove_dir_all(&fx.root);
}

/// A game found in a plain folder that stands in for a nested area (the
/// revalidation does not ask the filesystem type), with the area as the
/// existing test hands it over: its path, device and inode, and mount ID.
fn game_in_a_stand_in_area(name: &str) -> (Fixture, Archive, (u64, u64), u64) {
    let fx = Fixture::new(name);
    write(&fx.mount_point.join("Inner.gba"), b"inner rom");
    let area = crate::catalogue_health::BoundRoot::open(&fx.mount_point).unwrap();
    let (identity, mount_id) = (area.identity, area.mount_id().unwrap());
    let config = config_for(&fx.source, &fx.root.join("virtual"));
    let discovery = ArchiveScanner::new(&config)
        .scan_archives_with_cache_excluding(&[], &[])
        .unwrap();
    let game = discovery
        .archives
        .iter()
        .find(|archive| archive.path.starts_with(&fx.mount_point))
        .unwrap()
        .clone();
    (fx, game, identity, mount_id)
}

fn with_another_file_number(game: &Archive) -> Archive {
    let mut renumbered = game.clone();
    renumbered.identity.filesystem_inode = game.identity.filesystem_inode.map(|inode| inode ^ 1);
    assert_ne!(renumbered.identity.filesystem_inode, None);
    renumbered
}

/// Runs everywhere. An archive mount gives a file a new number once the
/// kernel has forgotten it; inside the pinned mount that alone is no change.
#[test]
fn a_new_file_number_inside_an_archive_mount_is_not_a_changed_file() {
    let (fx, game, identity, mount_id) = game_in_a_stand_in_area("area-file-number");
    let area = Some((fx.mount_point.as_path(), identity, mount_id, true));
    crate::revalidate_archive_within(&game, area).unwrap();
    crate::revalidate_archive_within(&with_another_file_number(&game), area).unwrap();
    let _ = fs::remove_dir_all(&fx.root);
}

/// A nested mount that shows no archive (mergerfs, sshfs, ...) can be written
/// to: a file replaced there by one of the same size and time shows only by
/// its number, so the number is still asked.
#[test]
fn a_new_file_number_inside_a_nested_mount_that_is_no_archive_is_still_a_changed_file() {
    let (fx, game, identity, mount_id) = game_in_a_stand_in_area("writable-file-number");
    let area = Some((fx.mount_point.as_path(), identity, mount_id, false));
    crate::revalidate_archive_within(&game, area).unwrap();
    let error = crate::revalidate_archive_within(&with_another_file_number(&game), area)
        .unwrap_err()
        .to_string();
    assert!(error.contains("archive changed after scan"), "{error}");
    let _ = fs::remove_dir_all(&fx.root);
}

/// Which mounts count as archive mounts, by what the kernel's table says.
#[test]
fn only_the_known_archive_programs_make_an_archive_mount() {
    use crate::dat::archive_mounts::is_archive_mount;
    for source in ["FuseMount", "ratarmount", "archivemount", "fuse-zip"] {
        assert!(is_archive_mount("fuse", source), "{source}");
    }
    for (fs_type, source) in [
        ("fuse.mergerfs", "a:b"),
        ("fuse.sshfs", "host:/games"),
        ("fuse.rclone", "remote:"),
        ("fuseblk", "/dev/sdb1"),
        ("fuse", "bindfs"),
        ("ext4", "FuseMount"),
    ] {
        assert!(!is_archive_mount(fs_type, source), "{fs_type} {source}");
    }
}

#[test]
fn a_new_file_number_outside_a_nested_area_is_still_a_changed_file() {
    let (fx, game, _, _) = game_in_a_stand_in_area("plain-file-number");
    crate::revalidate_archive_within(&game, None).unwrap();
    let error = crate::revalidate_archive_within(&with_another_file_number(&game), None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("archive changed after scan"), "{error}");
    let _ = fs::remove_dir_all(&fx.root);
}

#[test]
fn another_size_or_time_inside_a_nested_area_is_still_a_changed_file() {
    let (fx, game, identity, mount_id) = game_in_a_stand_in_area("area-size-time");
    let area = Some((fx.mount_point.as_path(), identity, mount_id, true));
    let mut resized = with_another_file_number(&game);
    resized.identity.size_bytes = game.identity.size_bytes.map(|size| size + 1);
    let mut retimed = with_another_file_number(&game);
    retimed.identity.modified_time = game
        .identity
        .modified_time
        .map(|time| time + std::time::Duration::from_secs(1));
    for changed in [resized, retimed] {
        let error = crate::revalidate_archive_within(&changed, area)
            .unwrap_err()
            .to_string();
        assert!(error.contains("archive changed after scan"), "{error}");
    }
    let _ = fs::remove_dir_all(&fx.root);
}

/// A folder standing in for a mounted archive of two games, scanned until
/// nothing in it is read again; and the archive behind it.
fn wholly_walked(name: &str) -> (Fixture, PathBuf, ScanPersistSummary) {
    let mut fx = Fixture::new(name);
    let archive = fx.root.join("collection.tar");
    write(&archive, b"the archive");
    for (game, bytes) in GAMES {
        write(&fx.mount_point.join(game), bytes);
    }
    crate::catalogue_health::test_mounts::simulate_archive(&fx.mount_point, &archive, 1);
    assert_eq!(mount_state(&fx.scan()), NestedMountState::New);
    let walked = fx.scan();
    assert_eq!(mount_state(&walked), NestedMountState::Verified);
    assert!(not_read_again(&walked), "one complete look is enough");
    (fx, archive, walked)
}

fn not_read_again(summary: &ScanPersistSummary) -> bool {
    summary.nested_mounts[0]
        .detail
        .as_deref()
        .is_some_and(|detail| detail.contains("not read again"))
}

/// The owner's case: a mounted collection whose archives did not change is
/// not listed file by file at every scan. Proven by changing what the mount
/// shows without changing the archive: a scan that looked would see it.
#[test]
fn an_unchanged_mounted_collection_is_not_walked_again_and_keeps_its_games() {
    let (mut fx, archive, walked) = wholly_walked("unchanged");
    write(&fx.mount_point.join("Later.gba"), b"later rom");
    fs::remove_file(fx.mount_point.join("Alpha.gba")).unwrap();
    fs::remove_file(fx.source.join("gone.zip")).unwrap();
    for pass in ["first", "repeat"] {
        let kept = fx.scan();
        assert_eq!(mount_state(&kept), NestedMountState::Verified, "{pass}");
        assert!(not_read_again(&kept), "{pass}: {:?}", kept.nested_mounts);
        assert_eq!(kept.nested_mounts[0].archives, 2, "{pass}");
        assert!(fx.row("gba/ratarmount/Later.gba").is_none(), "{pass}");
        assert!(!fx.missing("gba/ratarmount/Alpha.gba"), "{pass}");
        assert!(!fx.missing("gba/ratarmount/Beta.gba"), "{pass}");
        assert!(fx.missing("gone.zip"), "the rest still reconciles");
        // The figures and the saved details of the scan stay whole.
        assert_eq!(kept.counts.archives_seen, 3, "{pass}");
        assert_eq!(
            kept.ingestion_stats.game_folders, walked.ingestion_stats.game_folders,
            "{pass}"
        );
        let details = fx
            .database
            .query_discovery_details(kept.scan_run_id, 0, 100, DiscoveryDetailFilter::All)
            .unwrap();
        // The mount is a folder of game files: one detail, by its own path.
        let of_the_mount: Vec<_> = details
            .rows
            .iter()
            .filter(|row| row.path.starts_with(&fx.mount_point))
            .map(|row| row.path.clone())
            .collect();
        assert_eq!(of_the_mount, [fx.mount_point.clone()], "{pass}");
    }
    // The archive changed: read again, and reconciled from the scan after.
    write(&archive, b"another archive");
    let changed = fx.scan();
    assert!(!not_read_again(&changed));
    assert!(fx.row("gba/ratarmount/Later.gba").is_some());
    assert!(
        !fx.missing("gba/ratarmount/Alpha.gba"),
        "from the next scan"
    );
    assert_eq!(mount_state(&fx.scan()), NestedMountState::Verified);
    assert!(fx.missing("gba/ratarmount/Alpha.gba"));
    assert!(not_read_again(&fx.scan()));
    let _ = fs::remove_dir_all(&fx.root);
}

/// A restart alone is no change. An archive replaced while the old mount still
/// ran may show its new contents only after one: then it is looked at again.
#[test]
fn a_restarted_mounted_collection_is_read_again_only_where_an_archive_may_differ() {
    use crate::catalogue_health::test_mounts::{simulate_archive, simulate_archive_since};
    let (mut fx, archive, _) = wholly_walked("unchanged-restart");
    write(&fx.mount_point.join("Later.gba"), b"later rom");
    simulate_archive_since(&fx.mount_point, &archive, 2, 1);
    let restarted = fx.scan();
    assert_eq!(mount_state(&restarted), NestedMountState::Restarted);
    assert!(not_read_again(&restarted));
    assert!(fx.row("gba/ratarmount/Later.gba").is_none());
    assert!(not_read_again(&fx.scan()));
    // That mount was older than its archive.
    simulate_archive(&fx.mount_point, &archive, 3);
    assert!(!not_read_again(&fx.scan()));
    assert!(fx.row("gba/ratarmount/Later.gba").is_some());
    assert!(not_read_again(&fx.scan()));
    let _ = fs::remove_dir_all(&fx.root);
}

/// A folder of archives, each shown as a folder of its name.
fn several_archives(name: &str) -> (Fixture, PathBuf) {
    let fx = Fixture::new(name);
    let archives = fx.root.join("archives");
    for (archive, game) in [
        ("A.zip", "Ant.gba"),
        ("B.zip", "Bee.gba"),
        ("C.zip", "Cat.gba"),
    ] {
        write(&archives.join(archive), b"an archive");
        write(&fx.mount_point.join(archive).join(game), game.as_bytes());
    }
    crate::catalogue_health::test_mounts::simulate_archive(&fx.mount_point, &archives, 1);
    (fx, archives)
}

/// The owner: "When an archive changes, revisit only that archive and its
/// affected entries, not the entire collection." Proven by games put into the
/// other archives' folders without changing those archives.
#[test]
fn only_the_archive_that_changed_is_looked_at_again() {
    let (mut fx, archives) = several_archives("one-changed");
    let first = fx.scan();
    assert_eq!(mount_state(&first), NestedMountState::New);
    assert!(not_read_again(&fx.scan()), "from the second scan on");

    let shown = fx.mount_point.clone();
    write(&shown.join("A.zip/Unseen.gba"), b"never looked for");
    write(&archives.join("B.zip"), b"a newer archive");
    fs::remove_file(shown.join("B.zip/Bee.gba")).unwrap();
    write(&shown.join("B.zip/Bumblebee.gba"), b"bumblebee");
    fs::remove_file(archives.join("C.zip")).unwrap();
    fs::remove_dir_all(shown.join("C.zip")).unwrap();
    write(&archives.join("D.zip"), b"a new archive");
    write(&shown.join("D.zip/Dog.gba"), b"dog");

    let changed = fx.scan();
    assert_eq!(mount_state(&changed), NestedMountState::Verified);
    let said = changed.nested_mounts[0].detail.clone().unwrap();
    assert!(
        said.starts_with("2 of its 3 archives were looked at"),
        "{said}"
    );
    assert!(fx.row("gba/ratarmount/B.zip/Bumblebee.gba").is_some());
    assert!(fx.row("gba/ratarmount/D.zip/Dog.gba").is_some());
    assert!(fx.row("gba/ratarmount/A.zip/Unseen.gba").is_none());
    for kept in ["A.zip/Ant.gba", "B.zip/Bee.gba", "C.zip/Cat.gba"] {
        assert!(!fx.missing(&format!("gba/ratarmount/{kept}")), "{kept}");
    }
    // A, B and D in the mount, and the two files outside it.
    assert_eq!(changed.counts.archives_seen, 5);
    assert_eq!(changed.ingestion_stats.game_folders, 3);
    let details = fx
        .database
        .query_discovery_details(changed.scan_run_id, 0, 100, DiscoveryDetailFilter::All)
        .unwrap();
    assert_eq!(
        details
            .rows
            .iter()
            .filter(|row| row.path.starts_with(&shown))
            .count(),
        3
    );
    // What is gone is settled by the next scan, and then all is quiet.
    let settled = fx.scan();
    assert!(!not_read_again(&settled));
    assert!(fx.missing("gba/ratarmount/B.zip/Bee.gba"));
    assert!(fx.missing("gba/ratarmount/C.zip/Cat.gba"));
    assert!(!fx.missing("gba/ratarmount/A.zip/Ant.gba"));
    assert!(not_read_again(&fx.scan()));
    assert!(fx.row("gba/ratarmount/A.zip/Unseen.gba").is_none());
    let _ = fs::remove_dir_all(&fx.root);
}

/// A link to a game in an archive that is not entered is still that game.
#[test]
fn a_link_into_an_unchanged_archive_is_no_second_game() {
    let (mut fx, archives) = several_archives("link-into-unchanged");
    fx.scan();
    assert!(not_read_again(&fx.scan()));
    let shown = fx.mount_point.clone();
    let link = |name: &str| {
        let beside = shown.parent().unwrap().join(name);
        std::os::unix::fs::symlink(shown.join("A.zip/Ant.gba"), beside).unwrap();
    };
    link("Nothing entered.gba");
    fx.scan();
    assert!(fx.row("gba/Nothing entered.gba").is_none());
    write(&archives.join("B.zip"), b"a newer archive");
    link("One entered.gba");
    fx.scan();
    assert!(fx.row("gba/One entered.gba").is_none());
    assert!(!fx.missing("gba/ratarmount/A.zip/Ant.gba"));
    let _ = fs::remove_dir_all(&fx.root);
}

/// An archive in several files is not told apart from the others: any change
/// has the whole mount looked at.
#[test]
fn a_changed_volume_has_its_archive_looked_at_again() {
    let (mut fx, archives) = several_archives("volumes");
    write(&archives.join("A.z01"), b"one volume");
    fx.scan();
    assert!(not_read_again(&fx.scan()));
    write(&archives.join("A.z01"), b"another volume");
    write(&fx.mount_point.join("A.zip/Aphid.gba"), b"aphid");
    fx.scan();
    assert!(fx.row("gba/ratarmount/A.zip/Aphid.gba").is_some());
    let _ = fs::remove_dir_all(&fx.root);
}

/// The forced look: one archive, and then the whole collection.
#[test]
fn what_a_person_asks_to_have_read_again_is_read_although_nothing_changed() {
    let (mut fx, _) = several_archives("read-again");
    fx.scan();
    assert!(not_read_again(&fx.scan()));
    let shown = fx.mount_point.clone();
    write(&shown.join("A.zip/Ape.gba"), b"ape");
    write(&shown.join("B.zip/Bat.gba"), b"bat");
    let again = |fx: &mut Fixture, asked: &Path| {
        let folders = fx
            .database
            .register_source_folders(&fx.config.source_folders)
            .unwrap();
        let mount_root = fx.config.mount_root.clone();
        crate::ScanControl::run_unwatched(|control| {
            control.read_again = vec![asked.to_path_buf()];
            scan_and_persist_folders_controlled(
                &mut fx.database,
                &folders,
                "read-again",
                &[],
                &mount_root,
                control,
            )
        })
        .unwrap()
    };
    // One game, by its own path: only its archive is entered.
    again(&mut fx, &shown.join("A.zip/Ant.gba"));
    assert!(fx.row("gba/ratarmount/A.zip/Ape.gba").is_some());
    assert!(fx.row("gba/ratarmount/B.zip/Bat.gba").is_none());
    assert!(not_read_again(&fx.scan()));
    let source = fx.source.clone();
    again(&mut fx, &source);
    assert!(fx.row("gba/ratarmount/B.zip/Bat.gba").is_some());
    assert!(!fx.missing("gba/ratarmount/C.zip/Cat.gba"));
    assert!(not_read_again(&fx.scan()));
    let _ = fs::remove_dir_all(&fx.root);
}

/// A game ScummVM recognises after its archive was looked at: the row of the
/// folder is new to the library, so the archive is looked at once more.
#[test]
fn a_row_added_later_inside_an_unchanged_archive_has_it_looked_at_again() {
    let (mut fx, _) = several_archives("row-added");
    fx.scan();
    assert!(not_read_again(&fx.scan()));
    fx.database
        .connection
        .execute(
            "UPDATE archives SET archive_kind = 'scummvm_directory' \
             WHERE relative_path = CAST('gba/ratarmount/B.zip/Bee.gba' AS BLOB)",
            [],
        )
        .unwrap();
    write(&fx.mount_point.join("A.zip/Ape.gba"), b"ape");
    write(&fx.mount_point.join("B.zip/Bat.gba"), b"bat");
    assert!(!not_read_again(&fx.scan()));
    assert!(fx.row("gba/ratarmount/B.zip/Bat.gba").is_some());
    assert!(fx.row("gba/ratarmount/A.zip/Ape.gba").is_none());
    let _ = fs::remove_dir_all(&fx.root);
}

/// An older library put back beside a newer store (the store is in no backup),
/// or one that lost a row in any other way: that archive is read again.
#[test]
fn games_that_an_older_library_does_not_have_are_found_again() {
    let (mut fx, _) = several_archives("older-library");
    fx.scan();
    assert!(not_read_again(&fx.scan()));
    fx.database
        .connection
        .execute_batch(
            "PRAGMA foreign_keys = OFF; \
             DELETE FROM archives \
             WHERE relative_path = CAST('gba/ratarmount/B.zip/Bee.gba' AS BLOB); \
             PRAGMA foreign_keys = ON;",
        )
        .unwrap();
    assert!(fx.row("gba/ratarmount/B.zip/Bee.gba").is_none());
    assert!(!not_read_again(&fx.scan()));
    assert!(fx.row("gba/ratarmount/B.zip/Bee.gba").is_some());
    assert!(not_read_again(&fx.scan()));
    let _ = fs::remove_dir_all(&fx.root);
}

/// A mount that does not answer, or is not there, keeps its games; what was
/// known about its archives still counts when it is back.
#[test]
fn a_mount_that_was_away_is_not_read_again_for_it() {
    use crate::catalogue_health::test_mounts::{forget_archives, simulate_archive};
    let (mut fx, archives) = several_archives("was-away");
    fx.scan();
    assert!(not_read_again(&fx.scan()));
    let shown = fx.mount_point.clone();
    let aside = fx.root.join("aside");
    forget_archives();
    fs::rename(&shown, &aside).unwrap();
    fs::create_dir_all(&shown).unwrap();
    let away = fx.scan();
    assert_eq!(mount_state(&away), NestedMountState::Unavailable);
    for game in ["A.zip/Ant.gba", "B.zip/Bee.gba", "C.zip/Cat.gba"] {
        assert!(!fx.missing(&format!("gba/ratarmount/{game}")), "{game}");
    }
    fs::remove_dir(&shown).unwrap();
    fs::rename(&aside, &shown).unwrap();
    simulate_archive(&shown, &archives, 2);
    assert!(not_read_again(&fx.scan()));
    let _ = fs::remove_dir_all(&fx.root);
}

/// What is known about mounted collections is kept beside the library, not in
/// it; without that file, or with a damaged one, they are listed again.
#[test]
fn what_is_known_about_a_mount_is_outside_the_library_and_may_be_lost() {
    let (mut fx, _) = several_archives("store");
    fx.scan();
    assert!(not_read_again(&fx.scan()));
    let store = mount_looks::store_path(fx.database.path());
    for damaged in [None, Some("{\"half"), Some("[]")] {
        match damaged {
            None => fs::remove_file(&store).unwrap(),
            Some(text) => fs::write(&store, text).unwrap(),
        }
        let listed = fx.scan();
        assert!(!not_read_again(&listed), "{damaged:?}");
        assert_eq!(mount_state(&listed), NestedMountState::Verified);
        assert!(not_read_again(&fx.scan()), "{damaged:?}");
    }
    let in_library: i64 = fx
        .database
        .connection
        .query_row(
            "SELECT count(*) FROM source_nested_boundaries \
             WHERE instr(binding_json, 'parts') > 0 OR instr(binding_json, 'looked') > 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(in_library, 0);
    let _ = fs::remove_dir_all(&fx.root);
}

/// Anything else the last look rested on is no "unchanged" either: a row that
/// is gone from the library, and the system chosen for the game folder.
#[test]
fn a_mounted_collection_is_walked_again_when_the_library_or_the_settings_changed() {
    let (mut fx, _, _) = wholly_walked("unchanged-library");
    assert!(not_read_again(&fx.scan()));
    fx.database
        .connection
        .execute(
            "UPDATE archives SET last_verified_missing_at = '2027-01-01T00:00:00Z' \
             WHERE relative_path = CAST('gba/ratarmount/Beta.gba' AS BLOB)",
            [],
        )
        .unwrap();
    assert!(!not_read_again(&fx.scan()));
    assert!(!fx.missing("gba/ratarmount/Beta.gba"), "found again");
    assert!(not_read_again(&fx.scan()));

    fx.database
        .add_platform_alias("gba", "Game Boy Advance")
        .unwrap();
    assert!(!not_read_again(&fx.scan()));
    assert!(not_read_again(&fx.scan()));
    let _ = fs::remove_dir_all(&fx.root);
}

/// Where it cannot be told what is behind a mount, nothing is called
/// unchanged.
#[test]
fn what_is_behind_a_mount_is_said_only_when_it_answers_and_can_be_told() {
    use crate::catalogue_health::test_mounts::{simulate_archive, table};
    let (fx, archive, _) = wholly_walked("unchanged-behind");
    let (mounts, processes) = table().unwrap();
    let point = fx.mount_point.as_path();
    let behind = |processes: &[Vec<String>], answers: bool| {
        let mut found = ArchiveMounts::parse_with(&mounts, processes);
        if answers {
            found.probe(std::time::Duration::from_secs(5));
        }
        found.behind(point)
    };
    let now = behind(&processes, true).unwrap();
    assert_eq!(behind(&processes, true), Some(now.clone()));
    assert_eq!(behind(&processes, false), None, "it did not answer");
    assert_eq!(behind(&[], true), None, "its program is not seen");
    let mut writable = processes.clone();
    writable[0].splice(1..1, ["--write-overlay".to_string(), "/tmp/x".to_string()]);
    assert_eq!(behind(&writable, true), None, "it can be written to");
    let mut other = processes.clone();
    other[0].insert(1, "--recursive".into());
    assert_ne!(behind(&other, true).unwrap().sign, now.sign);
    // However its Python is started, and wherever it keeps its indexes.
    let args = &processes[0];
    let at = args.iter().position(|arg| arg == "ratarmount").unwrap();
    for start in [
        "/opt/x/env/bin/python -I -m ratarmount",
        "/opt/x/env/bin/python -I /opt/x/env/bin/ratarmount",
        "/usr/bin/ratarmount --index-folders /var/x --log-file=/var/y",
    ] {
        let words = start.split(' ').map(str::to_string);
        let line: Vec<String> = words.chain(args[at + 1..].iter().cloned()).collect();
        let found = behind(&[line], true).expect(start);
        assert_eq!(found.sign, now.sign, "{start}");
    }
    simulate_archive(point, &archive, 2);
    let restarted = behind(&processes, true).unwrap();
    assert_eq!(restarted.sign, now.sign);
    assert!(restarted.parts.is_empty(), "one archive is the whole mount");
    assert_ne!(restarted.instance, now.instance);
    fs::remove_file(&archive).unwrap();
    assert_eq!(behind(&processes, true), None, "its archive is gone");
    let _ = fs::remove_dir_all(&fx.root);
}

/// Runs everywhere: a nested filesystem of a type that is not scanned is
/// left alone, its existing entries are kept, and the rest of the source
/// still reconciles (the mount ID is simulated; the type is the real one).
#[test]
fn unsupported_nested_filesystem_is_left_alone_and_the_rest_still_reconciles() {
    let mut fx = Fixture::new("unsupported");
    write(&fx.mount_point.join("Inner.gba"), b"inner rom");
    fx.scan();
    assert_eq!(fx.rows(), 3);

    crate::catalogue_health::test_mounts::simulate(&fx.mount_point);
    fs::remove_file(fx.source.join("gone.zip")).unwrap();
    write(&fx.source.join("new.zip"), b"new");
    let summary = fx.scan();
    assert_eq!(mount_state(&summary), NestedMountState::Unsupported);
    assert_eq!(summary.counts.archives_added, 1);
    assert!(fx.missing("gone.zip"));
    assert!(!fx.missing("top.zip"));
    assert!(
        !fx.missing("gba/ratarmount/Inner.gba"),
        "kept, not called missing"
    );
    let status = fx.database.list_source_folders().unwrap()[0].clone();
    assert_eq!(status.last_scan_status, Some(SourceScanStatus::Success));
    let _ = fs::remove_dir_all(&fx.root);
}

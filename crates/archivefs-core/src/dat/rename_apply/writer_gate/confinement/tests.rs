use super::*;
use crate::dat::rename_apply::writer_gate::tests::{add_process, fake_table};
use std::os::unix::fs::symlink;

const PEER: u32 = 4_810_002;
const HOST_ROOT: &str = "22 1 252:0 / / rw,relatime - ext4 /dev/mapper/vg-lv rw\n\
                         25 22 0:23 / /proc rw,nosuid,nodev,noexec,relatime - proc proc rw\n";
/// The mount id of this process's /proc in [`HOST_ROOT`].
const OUR_PROC: u64 = 25;

/// A process table with this process (unjailed) and one jailed EmuWiz, as
/// measured from a real `bwrap --ro-bind / / --bind S S --bind S/tmp /tmp
/// --unshare-pid` test instance (2026-12-05).
struct Fixture {
    table: tempfile::TempDir,
    ours: tempfile::TempDir,
    scratch: PathBuf,
    /// The user namespaces shown to lie strictly below ours.
    below: std::cell::RefCell<Vec<u64>>,
}

impl Fixture {
    fn new() -> Self {
        let f = Self {
            table: fake_table("emuwiz", PEER, "82"),
            ours: tempfile::tempdir().unwrap(),
            scratch: PathBuf::from("/scratch/accept/run1"),
            below: std::cell::RefCell::new(vec![4_026_539_000, 4_026_539_001]),
        };
        for tail in [".config/emuwiz", ".local/share/emuwiz/rename-transactions"] {
            std::fs::create_dir_all(f.ours.path().join(tail)).unwrap();
        }
        let own = std::process::id();
        add_process(f.table.path(), "emuwiz-cli", own, "83");
        for (pid, namespace, processes) in [
            (own, "mnt:[4026531841]", "pid:[4026531836]"),
            (PEER, "mnt:[4026539999]", "pid:[4026535057]"),
        ] {
            let process = f.table.path().join(pid.to_string());
            std::fs::create_dir(process.join("ns")).unwrap();
            symlink(namespace, process.join("ns/mnt")).unwrap();
            symlink(processes, process.join("ns/pid")).unwrap();
            symlink("/", process.join("root")).unwrap();
        }
        std::fs::write(f.own().join("mountinfo"), HOST_ROOT).unwrap();
        std::fs::create_dir(f.peer().join("fd")).unwrap();
        std::fs::create_dir(f.peer().join("fdinfo")).unwrap();
        symlink(&f.scratch, f.peer().join("cwd")).unwrap();
        for (number, target) in [
            ("0", "/dev/null".to_string()),
            ("3", "pipe:[81234]".to_string()),
            ("4", "/memfd:wayland-cursor (deleted)".to_string()),
            (
                "5",
                format!("{}/emuwiz-data/undo-seals.sqlite3", f.scratch.display()),
            ),
        ] {
            // /dev/null handed down from the terminal is on the host's
            // /dev (measured: a mount id not in the jail's table).
            f.fd(number, target, if number == "0" { 26 } else { 903 });
        }
        f.status("0000000000000000", "1");
        f.mounts(&f.jail(""));
        f
    }

    /// An open descriptor of the jail: where it leads and its mount.
    fn fd(&self, number: &str, target: impl AsRef<Path>, mount: u64) {
        let _ = std::fs::remove_file(self.peer().join("fd").join(number));
        symlink(target, self.peer().join("fd").join(number)).unwrap();
        std::fs::write(
            self.peer().join("fdinfo").join(number),
            format!("pos:\t0\nflags:\t0100002\nmnt_id:\t{mount}\n"),
        )
        .unwrap();
    }

    fn close(&self, number: &str) {
        std::fs::remove_file(self.peer().join("fd").join(number)).unwrap();
        std::fs::remove_file(self.peer().join("fdinfo").join(number)).unwrap();
    }

    fn own(&self) -> PathBuf {
        self.table.path().join(std::process::id().to_string())
    }

    fn peer(&self) -> PathBuf {
        self.table.path().join(PEER.to_string())
    }

    fn status(&self, capabilities: &str, no_new_privileges: &str) {
        std::fs::write(
            self.peer().join("status"),
            format!(
                "Name:\temuwiz\nCapInh:\t0000000000000000\nCapPrm:\t{capabilities}\n\
                 CapEff:\t{capabilities}\nCapBnd:\t000001ffffffffff\n\
                 CapAmb:\t0000000000000000\nNoNewPrivs:\t{no_new_privileges}\n"
            ),
        )
        .unwrap();
    }

    fn mounts(&self, table: &str) {
        std::fs::write(self.peer().join("mountinfo"), table).unwrap();
    }

    /// The jail's mount table, with `extra` lines added.
    fn jail(&self, extra: &str) -> String {
        let s = self.scratch.display();
        format!(
            "900 899 252:0 / / ro,nosuid,nodev,relatime - ext4 /dev/mapper/vg-lv rw\n\
             901 900 0:49 / /run/user/1000 ro,nosuid,nodev,relatime - tmpfs tmpfs rw,uid=1000\n\
             902 900 8:49 / /mnt/usbdrive ro,nosuid,nodev,relatime - ext4 /dev/sdd1 rw\n\
             903 900 252:0 {s} {s} rw,nosuid,nodev,relatime - ext4 /dev/mapper/vg-lv rw\n\
             904 900 252:0 {s}/tmp /tmp rw,nosuid,nodev,relatime - ext4 /dev/mapper/vg-lv rw\n\
             905 900 0:396 / /dev rw,nosuid,nodev - tmpfs tmpfs rw,mode=755\n\
             906 900 252:0 /mnt/remote /mnt/remote rw,relatime - ext4 /dev/mapper/vg-lv rw\n\
             907 900 8:33 /decypharr-mnt /mnt/decypharr rw,relatime - ext4 /dev/sdc1 rw\n\
             908 900 0:77 / /var/lib/docker/overlay2/abc/merged rw,relatime - overlay overlay \
             rw,lowerdir=/var/lib/docker/overlay2/l/A:/var/lib/docker/overlay2/l/B,\
             upperdir=/var/lib/docker/overlay2/abc/diff,workdir=/var/lib/docker/overlay2/abc/work\n\
             909 900 0:331 / /proc rw,nosuid,nodev,noexec,relatime - proc proc rw\n\
             {extra}"
        )
    }

    fn data(&self) -> PathBuf {
        self.ours
            .path()
            .canonicalize()
            .unwrap()
            .join(".local/share/emuwiz")
    }

    fn confined_with(&self, working: &[PathBuf], between: impl FnOnce()) -> bool {
        let environment: Environment = vec![("HOME".into(), self.ours.path().into())];
        Inspector {
            table: self.table.path(),
            own_pid: std::process::id(),
            environment: &environment,
            working,
            // The fake host table has one mount.
            mount_of: &|_| Some(22),
            peer_below: &|handle| {
                let link = std::fs::read_link(handle).ok();
                let number = link.as_deref().and_then(|l| l.to_str()).and_then(|l| {
                    l.trim_end_matches(']')
                        .rsplit('[')
                        .next()?
                        .parse::<u64>()
                        .ok()
                });
                number.is_some_and(|n| self.below.borrow().contains(&n))
            },
            user_identity: &|handle| {
                let link = std::fs::read_link(handle).ok()?;
                let number = link.to_str()?.trim_end_matches(']').rsplit(':').next()?;
                Some((0, number.trim_start_matches('[').parse().ok()?))
            },
        }
        .confined(PEER, between)
        .is_some()
    }

    fn confined(&self) -> bool {
        self.confined_with(&[], || {})
    }

    fn rw_bind(&self, of: &Path) -> String {
        format!(
            "950 900 252:0 {0} {0} rw,relatime - ext4 /dev/mapper/vg-lv rw\n",
            of.display()
        )
    }
}

#[test]
fn a_jail_that_cannot_write_here_does_not_close_the_gate() {
    // Read-only real filesystem, its own writable scratch and /tmp, writable
    // mounts of other filesystems and of unrelated folders of this one, a
    // memfd and a pipe among its descriptors.
    let f = Fixture::new();
    assert!(f.confined());
    // Whatever the inspector is (here a CLI), and with a journal folder and a
    // game folder of the work in hand outside the profile.
    let games = f.ours.path().canonicalize().unwrap().join("games");
    let journals = f.ours.path().canonicalize().unwrap().join("journals");
    std::fs::create_dir_all(&games).unwrap();
    assert!(f.confined_with(&[games, journals], || {}));
}

#[test]
fn a_writable_mount_of_anything_of_ours_closes_the_gate() {
    let f = Fixture::new();
    let data = f.data();
    let home = f.ours.path().canonicalize().unwrap();
    for (what, of) in [
        ("the data folder", data.clone()),
        ("a folder inside it", data.join("rename-transactions")),
        ("a parent of it", home.clone()),
        ("the settings folder", home.join(".config/emuwiz")),
        ("the whole filesystem", PathBuf::from("/")),
    ] {
        f.mounts(&f.jail(&f.rw_bind(&of)));
        assert!(!f.confined(), "{what}");
    }
    // The same folder shown somewhere else in the jail is still that folder.
    f.mounts(&f.jail(&format!(
        "950 900 252:0 {} /elsewhere rw,relatime - ext4 /dev/mapper/vg-lv rw\n",
        data.display()
    )));
    assert!(!f.confined());
    // The real filesystem writable at its root (no jail at all).
    f.mounts(HOST_ROOT);
    assert!(!f.confined());
    // A layered filesystem that writes into our data folder.
    f.mounts(&f.jail(&format!(
        "951 900 0:78 / /merged rw,relatime - overlay overlay rw,lowerdir=/usr,upperdir={0}/up,workdir={0}/work\n",
        data.display()
    )));
    assert!(!f.confined());
    // Read-only, the same mounts are harmless.
    f.mounts(&f.jail(&format!(
        "950 900 252:0 {0} {0} ro,relatime - ext4 /dev/mapper/vg-lv rw\n",
        data.display()
    )));
    assert!(f.confined());
}

#[test]
fn a_writable_mount_of_the_journal_or_game_folder_in_hand_closes_the_gate() {
    let f = Fixture::new();
    let home = f.ours.path().canonicalize().unwrap();
    let (games, journals) = (home.join("games"), home.join("journals"));
    std::fs::create_dir_all(&games).unwrap();
    for exposed in [&games, &journals] {
        f.mounts(&f.jail(&f.rw_bind(exposed)));
        // Not a place of the profile: only the work in hand makes it ours.
        assert!(f.confined());
        assert!(!f.confined_with(&[games.clone(), journals.clone()], || {}));
    }
    // A game inside the jail's own scratch folder is writable by the jail.
    let inside = f.scratch.join("games");
    assert!(!f.confined_with(&[inside], || {}));
}

#[test]
fn an_open_file_or_working_folder_of_ours_closes_the_gate() {
    let f = Fixture::new();
    let journal = f.data().join("rename-transactions/1-0.json");
    f.fd("9", &journal, 22);
    assert!(!f.confined());
    f.fd("9", format!("{} (deleted)", journal.display()), 22);
    assert!(!f.confined(), "a deleted file of ours still held open");
    f.close("9");
    assert!(f.confined());
    std::fs::remove_file(f.peer().join("cwd")).unwrap();
    symlink(f.data(), f.peer().join("cwd")).unwrap();
    assert!(!f.confined());
}

#[test]
fn the_same_namespace_another_root_or_any_power_to_remount_closes_the_gate() {
    let f = Fixture::new();
    // Rules another process cannot see (Landlock): same mount namespace.
    std::fs::remove_file(f.peer().join("ns/mnt")).unwrap();
    symlink("mnt:[4026531841]", f.peer().join("ns/mnt")).unwrap();
    assert!(!f.confined());
    std::fs::remove_file(f.peer().join("ns/mnt")).unwrap();
    symlink("mnt:[4026539999]", f.peer().join("ns/mnt")).unwrap();
    assert!(f.confined());
    // Another root: paths would not mean the same files.
    std::fs::remove_file(f.peer().join("root")).unwrap();
    symlink(f.ours.path(), f.peer().join("root")).unwrap();
    assert!(!f.confined());
    std::fs::remove_file(f.peer().join("root")).unwrap();
    symlink("/", f.peer().join("root")).unwrap();
    // It could make a read-only mount writable again.
    f.status("0000000000200000", "1");
    assert!(!f.confined());
    f.status("0000000000000000", "0");
    assert!(!f.confined());
    f.status("0000000000000000", "1");
    assert!(f.confined());
}

#[test]
fn unreadable_or_unparsable_evidence_closes_the_gate() {
    let f = Fixture::new();
    let good = f.jail("");
    for bad in [
        String::new(),
        "not a mount table\n".to_string(),
        format!("{good}960 900 252:0 / /x relatime - ext4 /dev/x rw\n"),
        format!("{good}961 900 252:0 relative /x rw - ext4 /dev/x rw\n"),
        format!("{good}962 900 252:0 / /x rw\n"),
    ] {
        f.mounts(&bad);
        assert!(!f.confined(), "{bad:?}");
    }
    f.mounts(&good);
    for missing in [
        "mountinfo",
        "status",
        "cwd",
        "ns/mnt",
        "ns/pid",
        "root",
        "fdinfo/3",
    ] {
        let path = f.peer().join(missing);
        let kept = f.table.path().join("kept");
        std::fs::rename(&path, &kept).unwrap();
        assert!(!f.confined(), "{missing}");
        std::fs::rename(&kept, &path).unwrap();
    }
    assert!(f.confined());
    std::fs::rename(f.peer().join("fd"), f.table.path().join("kept")).unwrap();
    assert!(!f.confined(), "descriptors");
    std::fs::rename(f.table.path().join("kept"), f.peer().join("fd")).unwrap();
    // This process's own table unreadable.
    std::fs::remove_file(f.own().join("mountinfo")).unwrap();
    assert!(!f.confined());
}

#[test]
fn evidence_that_changes_while_it_is_read_closes_the_gate() {
    let f = Fixture::new();
    let data = f.data();
    assert!(!f.confined_with(&[], || f.mounts(&f.jail(&f.rw_bind(&data)))));
    f.mounts(&f.jail(""));
    // Another process took the PID.
    assert!(!f.confined_with(&[], || {
        // The same PID with another start time is another process.
        let stat = f.peer().join("stat");
        let text = std::fs::read_to_string(&stat).unwrap();
        assert!(text.contains(" 82 "));
        std::fs::write(&stat, text.replace(" 82 ", " 999 ")).unwrap();
    }));
}

#[test]
fn namespace_handles_in_the_mount_tables_do_not_close_the_gate() {
    // A host running Docker keeps each container's network namespace open
    // by a bind mount whose root is `net:[…]`, not a path (measured on
    // Saltbox 2026-12-06: 37 such lines). Before, one such line made this
    // process's own table unknown and the gate closed for every jail.
    let f = Fixture::new();
    let handles = "81 30 0:4 net:[4026533422] /run/docker/netns/6c90999b8ef4 rw - nsfs nsfs rw\n\
                   82 30 0:4 net:[4026533747] /run/docker/netns/760a589f09c9 rw - nsfs nsfs rw\n";
    std::fs::write(f.own().join("mountinfo"), format!("{HOST_ROOT}{handles}")).unwrap();
    f.mounts(&f.jail(handles));
    assert!(f.confined());

    // Any other root that is not a path still makes the table unknown.
    for odd in [
        "83 30 0:4 net:[4026533422] /run/x rw - proc proc rw\n",
        "83 30 0:4 net:[12a] /run/x rw - nsfs nsfs rw\n",
        "83 30 0:4 relative/root /run/x rw - nsfs nsfs rw\n",
    ] {
        f.mounts(&f.jail(odd));
        assert!(!f.confined(), "{odd}");
    }
}

#[test]
fn the_same_process_namespace_or_a_view_of_our_proc_closes_the_gate() {
    // Review R2(a): from inside the jail /proc/<pid>/root of any process of
    // ours reaches every file here, whatever the jail's own mounts say.
    let f = Fixture::new();
    std::fs::remove_file(f.peer().join("ns/pid")).unwrap();
    symlink("pid:[4026531836]", f.peer().join("ns/pid")).unwrap();
    assert!(!f.confined(), "the same process namespace");
    std::fs::remove_file(f.peer().join("ns/pid")).unwrap();
    symlink("pid:[4026535057]", f.peer().join("ns/pid")).unwrap();
    assert!(f.confined(), "its own /proc (another device) is harmless");
    for flags in ["rw", "ro"] {
        f.mounts(&f.jail(&format!(
            "960 900 0:23 / /host-proc {flags},nosuid,nodev,noexec - proc proc rw\n"
        )));
        assert!(!f.confined(), "our /proc mounted {flags}");
    }
    f.mounts(&f.jail(""));
    // A descriptor on our /proc handed down from outside the jail; it
    // looks like any /proc path, only its mount tells.
    f.fd("12", "/proc", OUR_PROC);
    assert!(!f.confined(), "our /proc held open");
    f.fd("12", "/proc", 909);
    assert!(f.confined(), "its own /proc held open");
    f.close("12");
    std::fs::remove_file(f.peer().join("cwd")).unwrap();
    symlink("/proc/1", f.peer().join("cwd")).unwrap();
    assert!(!f.confined(), "working folder on /proc");
}

#[test]
fn an_open_folder_containing_a_place_of_ours_closes_the_gate() {
    // Review R2(b): a folder opened outside the jail and handed down, such
    // as the home folder, reaches the profile through the host's mount.
    let f = Fixture::new();
    let home = f.ours.path().canonicalize().unwrap();
    for (what, folder) in [
        ("the home folder", home.clone()),
        ("its parent", home.parent().unwrap().to_path_buf()),
        ("the root folder", PathBuf::from("/")),
    ] {
        f.fd("13", &folder, 22);
        assert!(!f.confined(), "{what}");
    }
    f.close("13");
    assert!(f.confined());
    // A folder beside ours is not above it.
    f.fd("13", "/usr/share/fonts", 900);
    assert!(f.confined());
    // Its working folder at its own root: entering the namespace put it on
    // the jail's (read-only) root mount.
    std::fs::remove_file(f.peer().join("cwd")).unwrap();
    symlink("/", f.peer().join("cwd")).unwrap();
    assert!(f.confined());
}

#[test]
fn a_place_of_ours_on_a_fuse_or_union_filesystem_closes_the_gate() {
    // Review R2(c): mergerfs shows files stored on other disks; a writable
    // mount of such a disk has another device, so it is unknown.
    let f = Fixture::new();
    let games = f.ours.path().canonicalize().unwrap().join("games");
    std::fs::create_dir_all(&games).unwrap();
    let environment: Environment = vec![("HOME".into(), f.ours.path().into())];
    for kind in ["fuse.mergerfs", "fuse", "fuseblk", "overlay"] {
        std::fs::write(
            f.own().join("mountinfo"),
            format!(
                "{HOST_ROOT}40 22 0:88 / {} rw,relatime - {kind} pool rw\n",
                games.display()
            ),
        )
        .unwrap();
        let games_mount = |path: &Path| Some(if path.starts_with(&games) { 40 } else { 22 });
        let confined = Inspector {
            table: f.table.path(),
            own_pid: std::process::id(),
            environment: &environment,
            working: std::slice::from_ref(&games),
            mount_of: &games_mount,
            peer_below: &|_| true,
            user_identity: &|_| Some((0, 1)),
        }
        .confined(PEER, || {})
        .is_some();
        assert!(!confined, "{kind}");
    }
    std::fs::write(f.own().join("mountinfo"), HOST_ROOT).unwrap();
    assert!(f.confined_with(&[games], || {}));
}

#[test]
fn our_proc_fully_covered_by_the_jails_own_proc_does_not_close_the_gate() {
    // As measured in a real `bwrap --ro-bind / / --proc /proc
    // --unshare-pid` jail: our /proc comes in with the read-only root and
    // the jail's own /proc is mounted on exactly that spot.
    let f = Fixture::new();
    let ours = "960 900 0:23 / /proc ro,nosuid,nodev,noexec,relatime - proc proc rw\n";
    let cover = |id: u64, parent: u64, point: &str, kind: &str, device: &str| {
        format!(
            "{id} {parent} {device} / {point} rw,nosuid,nodev,noexec,relatime - {kind} {kind} rw\n"
        )
    };
    let table = |extra: String| {
        format!(
            "{}{ours}{extra}",
            f.jail("").replace(
                "909 900 0:331 / /proc rw,nosuid,nodev,noexec,relatime - proc proc rw\n",
                "",
            )
        )
    };
    f.mounts(&table(cover(961, 960, "/proc", "proc", "0:331")));
    assert!(f.confined(), "covered");
    // Every copy of ours must be covered, not only the first.
    f.mounts(&format!(
        "{}962 900 0:23 / /proc2 ro,nosuid - proc proc rw\n",
        table(cover(961, 960, "/proc", "proc", "0:331"))
    ));
    assert!(!f.confined(), "a second, uncovered copy");
    for (what, line) in [
        ("uncovered", String::new()),
        (
            "covered by a tmpfs",
            cover(961, 960, "/proc", "tmpfs", "0:331"),
        ),
        (
            "cover at another point",
            cover(961, 960, "/proc/sys", "proc", "0:331"),
        ),
        (
            "cover under another parent",
            cover(961, 900, "/proc", "proc", "0:331"),
        ),
        (
            "covered by itself again",
            cover(961, 960, "/proc", "proc", "0:23"),
        ),
    ] {
        f.mounts(&table(line));
        assert!(!f.confined(), "{what}");
    }
    // Covered, but a descriptor opened on the jail's copy of our /proc
    // before the cover went on (its mount id is the copy's, 960, not ours).
    f.mounts(&table(cover(961, 960, "/proc", "proc", "0:331")));
    f.fd("14", "/proc", 960);
    assert!(!f.confined(), "a descriptor on the covered copy");
    f.fd("14", "/proc", 961);
    assert!(f.confined(), "a descriptor on the jail's own /proc");
    f.close("14");
    // Covered, but the same process namespace: refused all the same.
    f.mounts(&table(cover(961, 960, "/proc", "proc", "0:331")));
    std::fs::remove_file(f.peer().join("ns/pid")).unwrap();
    symlink("pid:[4026531836]", f.peer().join("ns/pid")).unwrap();
    assert!(!f.confined());
}

/// A `--fuse` jail: its program is root of a user namespace of its own, with
/// every capability inside it (measured 2026-12-25: CapEff 000001ffffffffff,
/// NoNewPrivs 1).
fn fuse_jail(f: &Fixture, peer_user_namespace: &str) {
    for (process, namespace, network) in [
        (f.own(), "user:[4026531837]", "net:[4026531840]"),
        (f.peer(), peer_user_namespace, "net:[4026539111]"),
    ] {
        let _ = std::fs::remove_file(process.join("ns/user"));
        symlink(namespace, process.join("ns/user")).unwrap();
        let _ = std::fs::remove_file(process.join("ns/net"));
        symlink(network, process.join("ns/net")).unwrap();
    }
    f.status("000001ffffffffff", "1");
}

#[test]
fn a_fuse_jail_with_capabilities_in_its_own_user_namespace_and_read_only_mounts_does_not_close_the_gate()
 {
    let f = Fixture::new();
    fuse_jail(&f, "user:[4026539000]");
    assert!(f.confined());
    // It may still keep its own writable scratch, and use the games' own
    // folders when they are not ours.
    let games = f.ours.path().canonicalize().unwrap().join("games");
    std::fs::create_dir_all(&games).unwrap();
    assert!(f.confined_with(&[games], || {}));
}

#[test]
fn capabilities_in_our_own_user_namespace_or_unreadable_namespaces_close_the_gate() {
    let f = Fixture::new();
    // The same user namespace: the same capabilities could remount anything.
    fuse_jail(&f, "user:[4026531837]");
    assert!(!f.confined());
    // A namespace that cannot be read is never taken for a different one.
    fuse_jail(&f, "user:[4026539000]");
    std::fs::remove_file(f.peer().join("ns/user")).unwrap();
    assert!(!f.confined());
    // The same network namespace: another EmuWiz's abstract sockets are
    // reachable.
    fuse_jail(&f, "user:[4026539000]");
    std::fs::remove_file(f.peer().join("ns/net")).unwrap();
    symlink("net:[4026531840]", f.peer().join("ns/net")).unwrap();
    assert!(!f.confined());
    fuse_jail(&f, "user:[4026539000]");
    assert!(f.confined());
    // Without `NoNewPrivs` it could gain more.
    fuse_jail(&f, "user:[4026539000]");
    f.status("000001ffffffffff", "0");
    assert!(!f.confined());
    // A capability set that cannot be read is not an empty one.
    f.status("000001ffffffffff", "1");
    let text = std::fs::read_to_string(f.peer().join("status")).unwrap();
    std::fs::write(
        f.peer().join("status"),
        text.replace("CapBnd:\t000001ffffffffff\n", ""),
    )
    .unwrap();
    assert!(!f.confined());
}

#[test]
fn a_capable_jail_with_a_writable_mount_of_anything_of_ours_closes_the_gate() {
    let f = Fixture::new();
    fuse_jail(&f, "user:[4026539000]");
    let data = f.data();
    f.mounts(&f.jail(&f.rw_bind(&data)));
    assert!(!f.confined());
    // Nor may it hold one of our folders open.
    f.mounts(&f.jail(""));
    f.fd("12", data.join("library.sqlite3"), 903);
    assert!(!f.confined());
    f.close("12");
    assert!(f.confined());
}

#[test]
fn a_capable_jail_whose_mounts_change_while_they_are_read_closes_the_gate() {
    let f = Fixture::new();
    fuse_jail(&f, "user:[4026539000]");
    let data = f.data();
    // It mounts a writable view of our data folder between the two reads.
    assert!(!f.confined_with(&[], || f.mounts(&f.jail(&f.rw_bind(&data)))));
    f.mounts(&f.jail(""));
    // It gives itself up or drops a capability between the reads: also
    // changed evidence.
    assert!(!f.confined_with(&[], || f.status("0000000000000000", "1")));
    fuse_jail(&f, "user:[4026539000]");
    assert!(f.confined());
}

#[test]
fn a_capable_peer_passes_only_when_shown_to_be_in_a_user_namespace_below_ours() {
    let f = Fixture::new();
    // A child and a grandchild namespace: the jail case.
    fuse_jail(&f, "user:[4026539000]");
    assert!(f.confined());
    fuse_jail(&f, "user:[4026539001]");
    assert!(f.confined());
    // An ancestor of ours (we may run in a container), a sibling and our own
    // are never shown below us.
    for other in [
        "user:[4026531000]",
        "user:[4026539555]",
        "user:[4026531837]",
    ] {
        fuse_jail(&f, other);
        assert!(!f.confined(), "{other}");
    }
    // Nothing shown (the walk failed, or is refused from inside a
    // container): conflicting.
    fuse_jail(&f, "user:[4026539000]");
    f.below.borrow_mut().clear();
    assert!(!f.confined());
    // Without capabilities no such proof is needed.
    f.status("0000000000000000", "1");
    assert!(f.confined());
}

#[test]
fn a_capable_peer_that_changes_its_network_namespace_between_the_reads_closes_the_gate() {
    let f = Fixture::new();
    fuse_jail(&f, "user:[4026539000]");
    assert!(!f.confined_with(&[], || {
        std::fs::remove_file(f.peer().join("ns/net")).unwrap();
        symlink("net:[4026539222]", f.peer().join("ns/net")).unwrap();
    }));
}

/// The real kernel walk: a child process that moved into a user namespace of
/// its own is below ours; ours and an unrelated handle are not.
#[test]
fn the_real_walk_shows_a_new_user_namespace_below_ours_and_not_our_own() {
    use std::os::unix::process::CommandExt;
    let mut command = std::process::Command::new("sleep");
    command.arg("30");
    // SAFETY: only an async-signal-safe call between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::unshare(libc::CLONE_NEWUSER) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            eprintln!("SKIPPED (not a pass): user namespaces are refused here: {error}");
            return;
        }
    };
    let handle = PathBuf::from(format!("/proc/{}/ns/user", child.id()));
    let below = peer_is_below_us(&handle);
    let own = peer_is_below_us(Path::new("/proc/self/ns/user"));
    let _ = child.kill();
    let _ = child.wait();
    assert!(below, "a child's new user namespace is below ours");
    assert!(!own, "our own namespace is never below us");
}

/// Two bulk renames of an installed dev.10.7 were cut off while a sandboxed
/// copy was busy (2026-12-26): its list of open files was not the same in both
/// readings, and that alone closed the gate.
#[test]
fn a_busy_jail_that_opens_and_closes_its_own_files_does_not_close_the_gate() {
    let f = Fixture::new();
    let scratch = f.scratch.clone();
    f.fd("11", scratch.join("library.sqlite3-journal"), 903);
    assert!(f.confined_with(&[], || {
        f.close("11");
        f.fd("12", scratch.join("another game.nes"), 903);
        f.fd("13", "socket:[4242]", 14);
        // Its working folder may move too.
        std::fs::remove_file(f.peer().join("cwd")).unwrap();
        symlink(&scratch, f.peer().join("cwd")).unwrap();
    }));
}

/// The second reading is judged as strictly as the first.
#[test]
fn a_file_of_ours_opened_between_the_readings_still_closes_the_gate() {
    let f = Fixture::new();
    let journal = f.data().join("journal.json");
    assert!(!f.confined_with(&[], || f.fd("11", &journal, 903)));
    assert!(!f.confined(), "and stays open");
    f.close("11");
    assert!(!f.confined_with(&[], || f.fd("11", "/", 22)));
    f.close("11");
    assert!(!f.confined_with(&[], || {
        std::fs::remove_file(f.peer().join("cwd")).unwrap();
        symlink(f.data(), f.peer().join("cwd")).unwrap();
    }));
}

/// A sandboxed copy sees the whole computer through its read-only root. It
/// may look at any folder there, one above ours included, without being taken
/// for a writer; the same folder handed down from outside still counts, and
/// so does a writable mount that reaches ours.
#[test]
fn looking_through_its_own_read_only_mounts_does_not_close_the_gate() {
    let f = Fixture::new();
    let home = f.ours.path().canonicalize().unwrap();
    let journal = f.data().join("journal.json");
    for seen in [Path::new("/"), home.as_path(), journal.as_path()] {
        f.fd("15", seen, 900);
        assert!(f.confined(), "{}", seen.display());
        f.fd("15", seen, 22);
        assert!(!f.confined(), "handed down: {}", seen.display());
    }
    // On a writable mount of its own it is never passed over.
    f.fd("15", &journal, 903);
    assert!(!f.confined(), "open on a writable mount");
    f.close("15");
    assert!(f.confined());
    f.mounts(&f.jail(&f.rw_bind(&f.data())));
    assert!(!f.confined(), "through a writable mount");
}

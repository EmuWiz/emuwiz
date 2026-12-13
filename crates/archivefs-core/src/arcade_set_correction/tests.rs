use super::*;
use std::io::Write;

/// A stand-in for MAME with MAME's own rules: loose files are found by name
/// in `<rompath>/<set>` or the owner's folder, ZIP members by CRC32 in
/// `<set>.zip`, and what was found is judged by content.
const FAKE: &str = r#"#!/usr/bin/python3 -I
import os, re, sys, zipfile, zlib
here = os.path.dirname(os.path.abspath(sys.argv[0]))
xml = open(os.path.join(here, "machines.xml")).read()
args = sys.argv[1:]
name = args[-1]
machines = dict((m.group(1), m.group(0)) for m in re.finditer(r'<machine name="(\w+)".*?</machine>', xml, re.S))
if "-listclones" in args:
    print("Name:            Clone of:")
    for m, text in machines.items():
        if 'cloneof="%s"' % name in text.split(">")[0]: print(m, name)
    sys.exit()
if name not in machines:
    print("No matching systems found for '%s'" % name); sys.exit(1)
top = machines[name].split(">")[0]
devices = re.findall(r'<device_ref name="(\w+)"', machines[name])
if "-listxml" in args:
    print('<?xml version="1.0"?>\n<mame build="0.264 (mame0264)">')
    for m in [name] + devices: print(machines[m])
    print("</mame>"); sys.exit()
paths = args[args.index("-rompath") + 1].split(";")
up = re.findall(r'(?:cloneof|romof)="(\w+)"', top)
for u in list(up): up += re.findall(r'romof="(\w+)"', machines[u].split(">")[0])
lines, own = [], False
def find(sets, rom, crc):
    for s in sets:
        for p in paths:
            f = os.path.join(p, s, rom)
            if os.path.isfile(f): return open(f, "rb").read()
            z = os.path.join(p, s + ".zip")
            if os.path.isfile(z):
                with zipfile.ZipFile(z) as a:
                    for i in a.infolist():
                        if i.CRC == int(crc or "0", 16): return a.read(i)
                    if rom in a.namelist(): return a.read(rom)
for m in [name] + devices:
    for rom in re.findall(r'<rom [^>]*/>', machines[m]):
        a = dict(re.findall(r'(\w+)="([^"]*)"', rom))
        data = find([m, name] + up, a["name"], a.get("crc"))
        said = "%-12s: %s (%s bytes) - " % (name, a["name"], a["size"])
        if a.get("status") == "nodump": lines.append(said + "NOT FOUND - NO GOOD DUMP KNOWN")
        elif data is None:
            dep = " (%s)" % (m if m != name else up[0]) if m != name or "merge" in a else ""
            lines.append(said + "NOT FOUND" + dep)
        elif len(data) != int(a["size"]): lines.append(said + "INCORRECT LENGTH: %d bytes" % len(data))
        elif zlib.crc32(data) != int(a["crc"], 16): lines.append(said + "INCORRECT CHECKSUM:"); own = True
        elif m == name and "merge" not in a: own = True
        elif m == name: pass
    for d in re.findall(r'<disk [^>]*/>', machines[m]):
        a = dict(re.findall(r'(\w+)="([^"]*)"', d))
        if not any(os.path.isfile(os.path.join(p, name, a["name"] + ".chd")) for p in paths):
            lines.append("%-12s: %s - NOT FOUND" % (name, a["name"]))
if not own: print('romset "%s" not found!' % name); sys.exit(2)
print("\n".join(lines))
bad = [l for l in lines if "NO GOOD DUMP" not in l]
print("romset %s is %s" % (name, "bad" if bad else "best available" if lines else "good"))
"#;

struct Bench {
    root: tempfile::TempDir,
}

fn crc(bytes: &[u8]) -> String {
    crate::identity_source::hashing::Crc32::of(bytes)
}

fn rom(name: &str, bytes: &[u8], more: &str) -> String {
    use sha1::{Digest, Sha1};
    let sha1: String = Sha1::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!(
        "<rom name=\"{name}\" size=\"{}\" crc=\"{}\" sha1=\"{sha1}\" {more}/>",
        bytes.len(),
        crc(bytes)
    )
}

const GOOD: &str = "<driver status=\"good\" emulation=\"good\" savestate=\"supported\"/>";

impl Bench {
    fn new(machines: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let bench = Self { root };
        // Written by another process: see the probe tests (ETXTBSY).
        let mut writer = std::process::Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(bench.path("mame"))
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        writer
            .stdin
            .take()
            .unwrap()
            .write_all(FAKE.as_bytes())
            .unwrap();
        assert!(writer.wait().unwrap().success());
        bench.put("machines.xml", machines.as_bytes());
        std::fs::create_dir_all(bench.path("play")).unwrap();
        prepared::TEST_FOLDER.with(|folder| *folder.borrow_mut() = Some(bench.path("play")));
        bench
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().canonicalize().unwrap().join(name)
    }

    fn put(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn zip(&self, name: &str, members: &[(&str, &[u8])]) -> PathBuf {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (name, bytes) in members {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    /// Every path, size and time under `folder`.
    fn listing(&self, folder: &str) -> Vec<String> {
        use std::os::unix::fs::MetadataExt;
        let mut seen = Vec::new();
        let mut folders = vec![self.path(folder)];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap().flatten() {
                let meta = entry.metadata().unwrap();
                seen.push(format!(
                    "{} {} {}.{} {}.{}",
                    entry.path().display(),
                    meta.len(),
                    meta.mtime(),
                    meta.mtime_nsec(),
                    meta.ctime(),
                    meta.ctime_nsec()
                ));
                if meta.is_dir() {
                    folders.push(entry.path());
                }
            }
        }
        seen.sort();
        seen
    }

    fn judge(&self, set: &str, set_path: &Path, extras: &[PathBuf]) -> Corrected {
        let never = AtomicBool::new(false);
        let executable = self.path("mame");
        let folder = self.path("play");
        let timeout = Duration::from_secs(20);
        let first = probe_arcade_set(&executable, set, set_path, extras, timeout, &never);
        correct_arcade_set(
            &CorrectionRequest {
                executable: &executable,
                set,
                set_path,
                extra_rompaths: extras,
                library: None,
                folder: Some(&folder),
                timeout,
                cancel: &never,
                slot: &NoSlot,
            },
            first,
        )
    }
}

fn machine(attributes: &str, inner: &str) -> String {
    format!("<machine {attributes}><description>x</description>{inner}</machine>\n")
}

#[test]
fn loose_files_with_older_names_are_linked_and_the_collection_is_untouched() {
    let bench = Bench::new(&machine(
        "name=\"gam\"",
        &format!(
            "{}{}<rom name=\"pal.bin\" size=\"9\" status=\"nodump\"/>{GOOD}",
            rom("new-1.u1", b"first rom", ""),
            rom("new-2.u2", b"other rom", "")
        ),
    ));
    bench.put("arcade/gam/old1.bin", b"first rom");
    bench.put("arcade/gam/old2.bin", b"other rom");
    let before = bench.listing("arcade");
    let set = bench.path("arcade/gam");
    let judged = bench.judge("gam", &set, &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::Corrected);
    assert_ne!(judged.probe.verdict.readiness, ArcadeReadiness::Blocked);
    assert_eq!(judged.rompaths.len(), 1);
    assert_eq!(judged.relied_on.len(), 2);
    let link = judged.rompaths[0].join("gam/new-1.u1");
    assert_eq!(std::fs::read_link(&link).unwrap(), set.join("old1.bin"));
    assert_eq!(before, bench.listing("arcade"));

    // Nothing changed: the same folder is used again.
    let first = std::fs::symlink_metadata(&link)
        .unwrap()
        .modified()
        .unwrap();
    let again = bench.judge("gam", &set, &[]);
    assert_eq!(again.rompaths, judged.rompaths);
    assert_eq!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .modified()
            .unwrap(),
        first
    );
}

#[test]
fn the_prepared_folder_is_searched_before_a_wrong_file_of_the_same_name() {
    let bench = Bench::new(&machine(
        "name=\"gam\"",
        &format!(
            "{}{}{GOOD}",
            rom("prog.bin", b"right one", ""),
            rom("gfx.bin", b"graphics", "")
        ),
    ));
    // `prog.bin` is another revision; the right one is there as `prog-a.bin`.
    bench.put("arcade/gam/prog.bin", b"wrong one");
    bench.put("arcade/gam/prog-a.bin", b"right one");
    bench.put("arcade/gam/gfx.bin", b"graphics");
    let judged = bench.judge("gam", &bench.path("arcade/gam"), &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::Corrected);
    let argument = crate::arcade_mame_routing::rompath_argument(
        &bench.path("arcade"),
        &[bench.path("bios"), judged.rompaths[0].clone()],
    );
    let argument = argument.to_str().unwrap().to_owned();
    assert!(argument.starts_with(judged.rompaths[0].to_str().unwrap()));
    assert!(argument.ends_with(&format!(
        ";{};{}",
        bench.path("arcade").display(),
        bench.path("bios").display()
    )));
}

#[test]
fn a_wrong_revision_is_never_passed_off_as_the_right_one() {
    let bench = Bench::new(&machine(
        "name=\"gam\"",
        &format!(
            "{}{}{GOOD}",
            rom("prog.bin", b"revision 2", ""),
            rom("gfx.bin", b"graphics", "")
        ),
    ));
    bench.put("arcade/gam/gfx.bin", b"graphics");
    for name in ["prog.bin", "old-prog.bin"] {
        let wrong = bench.put(&format!("arcade/gam/{name}"), b"revision 1");
        let judged = bench.judge("gam", &bench.path("arcade/gam"), &[]);
        assert_eq!(
            judged.condition,
            ArcadeSetCondition::WrongRevision,
            "{name}"
        );
        assert_eq!(judged.probe.verdict.readiness, ArcadeReadiness::Blocked);
        assert!(judged.rompaths.is_empty());
        assert!(
            judged.probe.verdict.blockers[0].contains("different version of: prog.bin"),
            "{:?}",
            judged.probe.verdict.blockers
        );
        std::fs::remove_file(wrong).unwrap();
    }
}

#[test]
fn a_genuinely_incomplete_set_names_what_is_missing_even_after_a_partial_correction() {
    let bench = Bench::new(&machine(
        "name=\"gam\"",
        &format!(
            "{}{}{}{GOOD}",
            rom("a.bin", b"aaaa", ""),
            rom("b.bin", b"bbbbbb", ""),
            rom("pic.u64", b"pic", "")
        ),
    ));
    bench.put("arcade/gam/a.bin", b"aaaa");
    bench.put("arcade/gam/older-b.bin", b"bbbbbb");
    let judged = bench.judge("gam", &bench.path("arcade/gam"), &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::Incomplete);
    let said = &judged.probe.verdict.blockers[0];
    assert!(
        said.contains("pic.u64") && !said.contains("b.bin"),
        "{said}"
    );
    assert!(
        judged.look_further,
        "the rest of the collection was not looked at"
    );
    // No half-made folder is left behind.
    assert!(
        std::fs::read_dir(bench.path("play"))
            .unwrap()
            .flatten()
            .all(|entry| !entry
                .file_name()
                .to_string_lossy()
                .starts_with("emuwiz-arcade"))
    );
}

#[test]
fn a_missing_shared_bios_is_named_and_found_in_an_extra_folder_under_any_archive_name() {
    let machines = machine(
        "name=\"sysbios\" isbios=\"yes\"",
        &format!("{}{GOOD}", rom("sys.rom", b"system", "")),
    ) + &machine(
        "name=\"gam\" romof=\"sysbios\"",
        &format!(
            "{}{}<driver status=\"preliminary\" emulation=\"preliminary\" savestate=\"unsupported\"/>",
            rom("sys.rom", b"system", "merge=\"sys.rom\""),
            rom("g.bin", b"game", "")
        ),
    );
    let bench = Bench::new(&machines);
    bench.put("arcade/gam/g.bin", b"game");
    let extras = [bench.path("bios")];
    std::fs::create_dir(&extras[0]).unwrap();
    let judged = bench.judge("gam", &bench.path("arcade/gam"), &extras);
    assert_eq!(judged.condition, ArcadeSetCondition::SharedBiosMissing);
    let said = &judged.probe.verdict.blockers[0];
    assert!(
        said.starts_with("The shared BIOS sysbios is missing from your arcade folders: sys.rom"),
        "{said}"
    );
    assert!(
        said.contains("MAME (0.264) also marks this game as not fully working"),
        "{said}"
    );

    let working = machines.replace("preliminary", "good");
    bench.put("machines.xml", working.as_bytes());
    let zip = bench.zip(
        "bios/Some System BIOS.zip",
        &[("folder/OLD.ROM", b"system")],
    );
    let judged = bench.judge("gam", &bench.path("arcade/gam"), &extras);
    assert_eq!(judged.condition, ArcadeSetCondition::Corrected);
    // The set's own good file comes before the other archive.
    let [files, archive] = judged.rompaths.as_slice() else {
        panic!("{:?}", judged.rompaths)
    };
    assert!(files.join("gam/g.bin").is_symlink());
    let link = archive.join("gam.zip");
    assert_eq!(std::fs::read_link(link).unwrap(), zip);
}

#[test]
fn a_clone_uses_its_renamed_parent_and_device_files_wherever_the_layout_put_them() {
    let machines = machine(
        "name=\"dev\" isdevice=\"yes\" runnable=\"no\"",
        &rom("dev.bin", b"device", ""),
    ) + &machine(
        "name=\"par\"",
        &format!("{}{GOOD}", rom("shared.bin", b"shared data", "")),
    ) + &machine(
        "name=\"gam\" cloneof=\"par\" romof=\"par\"",
        &format!(
            "{}{}<device_ref name=\"dev\"/>{GOOD}",
            rom("shared.bin", b"shared data", "merge=\"shared.bin\""),
            rom("own.bin", b"own data", "")
        ),
    );
    // Split: the parent's file is in the parent, under its older name.
    let bench = Bench::new(&machines);
    bench.put("arcade/gam/own.bin", b"own data");
    bench.put("arcade/par/shared-old.bin", b"shared data");
    let judged = bench.judge("gam", &bench.path("arcade/gam"), &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::ParentOrDeviceMissing);
    let said = &judged.probe.verdict.blockers[0];
    assert!(
        said.contains("set dev") && !said.contains("shared.bin"),
        "{said}"
    );
    bench.put("arcade/dev/device-old.bin", b"device");
    let judged = bench.judge("gam", &bench.path("arcade/gam"), &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::Corrected);

    // Non-merged: everything in the clone's own folder.
    let bench = Bench::new(&machines);
    for (name, bytes) in [
        ("own", &b"own data"[..]),
        ("shared-old", b"shared data"),
        ("device-old", b"device"),
    ] {
        bench.put(&format!("arcade/gam/{name}.bin"), bytes);
    }
    let judged = bench.judge("gam", &bench.path("arcade/gam"), &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::Corrected);

    // Merged: the clone's file is inside the parent's ZIP.
    let bench = Bench::new(&machines);
    bench.zip(
        "arcade/par.zip",
        &[
            ("shared.bin", b"shared data"),
            ("gam/own.bin", b"own data"),
            ("d.bin", b"device"),
        ],
    );
    std::fs::create_dir_all(bench.path("arcade/gam")).unwrap();
    bench.put("arcade/gam/readme.txt", b"hello");
    let judged = bench.judge("gam", &bench.path("arcade/gam"), &[]);
    assert!(judged.condition.playable(), "{:?}", judged.condition);
}

#[test]
fn a_missing_disk_image_a_game_mame_does_not_know_and_unfinished_emulation() {
    let bench = Bench::new(
        &(machine(
            "name=\"gam\"",
            &format!(
                "{}<disk name=\"gamdisk\" sha1=\"{}\"/>{GOOD}",
                rom("a.bin", b"aaaa", ""),
                "1".repeat(40)
            ),
        ) + &machine(
            "name=\"early\"",
            &format!(
                "{}<driver status=\"preliminary\" emulation=\"preliminary\" savestate=\"unsupported\"/>",
                rom("e.bin", b"eeee", "")
            ),
        )),
    );
    bench.put("arcade/gam/a.bin", b"aaaa");
    bench.put("arcade/early/e.bin", b"eeee");
    bench.put("arcade/future/f.bin", b"ffff");
    let judged = bench.judge("gam", &bench.path("arcade/gam"), &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::ChdMissing);
    assert!(judged.probe.verdict.blockers[0].contains("gamdisk"));
    let judged = bench.judge("early", &bench.path("arcade/early"), &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::Ready);
    let verdict = &judged.probe.verdict;
    assert_eq!(verdict.readiness, ArcadeReadiness::ReadyWithWarning);
    assert!(verdict.warnings[0].contains("not fully working"));
    let judged = bench.judge("future", &bench.path("arcade/future"), &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::NeedsOtherMame);
    assert!(judged.probe.verdict.blockers[0].starts_with("Your MAME has no game called future"));
}

#[test]
fn the_index_finds_files_elsewhere_lists_only_changes_and_keeps_an_absent_folder() {
    let bench = Bench::new(&machine(
        "name=\"gam\"",
        &format!(
            "{}{}{}{GOOD}",
            rom("a.bin", b"aaaa", ""),
            rom("b.bin", b"bbbbbb", ""),
            rom("c.bin", b"cc", "")
        ),
    ));
    bench.put("arcade/gam/a.bin", b"aaaa");
    bench.put("arcade/unrelated/x.bin", b"bbbbbb");
    bench.zip("arcade/another.zip", &[("y.bin", b"cc")]);
    let set = bench.path("arcade/gam");
    let judged = bench.judge("gam", &set, &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::Incomplete);
    assert!(judged.look_further);

    let roots = [bench.path("arcade")];
    let never = AtomicBool::new(false);
    assert!(rom_index::refresh(&bench.path("play"), &roots, &never));
    let judged = bench.judge("gam", &set, &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::Corrected);
    assert_eq!(judged.rompaths.len(), 2, "one for files, one for the ZIP");

    let index = rom_index::file(&bench.path("play"));
    let found = || rom_index::candidates(&index, "b.bin", 6, Some(&crc(b"bbbbbb")));
    assert_eq!(found(), [bench.path("arcade/unrelated/x.bin")]);
    let moved = bench.path("away");
    std::fs::rename(&roots[0], &moved).unwrap();
    rom_index::forget_fresh(&index);
    assert!(rom_index::refresh(&bench.path("play"), &roots, &never));
    assert_eq!(found().len(), 1, "a drive that is away loses nothing");
    std::fs::rename(&moved, &roots[0]).unwrap();
    std::fs::remove_dir_all(bench.path("arcade/unrelated")).unwrap();
    rom_index::forget_fresh(&index);
    assert!(rom_index::refresh(&bench.path("play"), &roots, &never));
    assert!(found().is_empty());
}

#[test]
fn a_file_on_another_drive_is_used_once_that_drive_is_listed() {
    let bench = Bench::new(&machine(
        "name=\"gam\"",
        &format!(
            "{}{}{GOOD}",
            rom("a.bin", b"aaaa", ""),
            rom("b.bin", b"bbbbbb", "")
        ),
    ));
    bench.put("arcade/gam/a.bin", b"aaaa");
    bench.put("drive2/sets/other/x.bin", b"bbbbbb");
    let roots = [bench.path("arcade"), bench.path("drive2/sets")];
    let never = AtomicBool::new(false);
    assert!(rom_index::refresh(&bench.path("play"), &roots, &never));
    let judged = bench.judge("gam", &bench.path("arcade/gam"), &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::Corrected);
}

#[test]
fn a_mount_that_can_hang_is_used_only_by_the_sets_on_it() {
    use crate::repair::duplicate_storage::StorageMap;
    let table = "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n\
                 2 1 0:50 / /mnt/cloud rw - fuse.rclone remote rw\n\
                 3 1 0:51 / /mnt/nas rw - nfs4 nas:/ rw\n\
                 4 1 8:2 / /mnt/ntfs rw - fuseblk /dev/sdb1 rw\n";
    let from = |own: &str| search::Reachable::from(StorageMap::from_mountinfo(table), own.as_ref());
    let local = from("/games/arcade/mk2");
    assert!(local.allows("/bios/arcade".as_ref()));
    assert!(local.allows("/mnt/ntfs/arcade".as_ref()));
    assert!(!local.allows("/mnt/cloud/arcade".as_ref()));
    assert!(!local.allows("/mnt/nas/bios".as_ref()));
    let cloud = from("/mnt/cloud/arcade/mk2");
    assert!(cloud.allows("/mnt/cloud/arcade/mk2r30".as_ref()));
    assert!(!cloud.allows("/mnt/nas/bios".as_ref()));
}

#[test]
fn only_the_newest_prepared_sets_are_kept() {
    let folder = tempfile::tempdir().unwrap();
    let set = |name: &str, age: u64| {
        let path = folder.path().join(name);
        std::fs::create_dir(&path).unwrap();
        let time = std::time::SystemTime::now() - Duration::from_secs(age);
        std::fs::File::open(&path)
            .unwrap()
            .set_modified(time)
            .unwrap();
        path
    };
    let oldest = set("emuwiz-arcade-set-a-1", 300);
    let middle = set("emuwiz-arcade-set-b-1", 200);
    let newest = set("emuwiz-arcade-set-c-1", 100);
    let other = set("not-a-set", 900);
    prepared::keep_newest(folder.path(), 2);
    assert!(!oldest.exists() && middle.exists() && newest.exists() && other.exists());
}

#[test]
fn a_cancelled_check_makes_nothing() {
    let bench = Bench::new(&machine(
        "name=\"gam\"",
        &format!(
            "{}{}{GOOD}",
            rom("a.bin", b"aaaa", ""),
            rom("b.bin", b"bb", "")
        ),
    ));
    bench.put("arcade/gam/a.bin", b"aaaa");
    bench.put("arcade/gam/old.bin", b"bb");
    let never = AtomicBool::new(false);
    let (executable, set) = (bench.path("mame"), bench.path("arcade/gam"));
    let timeout = Duration::from_secs(20);
    let first = probe_arcade_set(&executable, "gam", &set, &[], timeout, &never);
    let cancelled = AtomicBool::new(true);
    let folder = bench.path("play");
    let judged = correct_arcade_set(
        &CorrectionRequest {
            executable: &executable,
            set: "gam",
            set_path: &set,
            extra_rompaths: &[],
            library: None,
            folder: Some(&folder),
            timeout,
            cancel: &cancelled,
            slot: &NoSlot,
        },
        first,
    );
    assert!(judged.rompaths.is_empty());
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
}

#[test]
fn names_that_could_leave_the_folder_are_never_linked() {
    for bad in ["../x", "a/b", "", ".hidden", "a;b", "a\\b"] {
        assert!(!plain_name(bad), "{bad}");
    }
    assert!(plain_name("l1_mortal_kombat_3_u2_music_spch.u2"));
}

/// The owner's Mortal Kombat II takes files from the folder of revision 3.0.
#[test]
fn a_file_is_found_in_a_sibling_clone_under_its_older_name() {
    let bench = Bench::new(
        &(machine(
            "name=\"par\"",
            &format!("{}{GOOD}", rom("par.bin", b"parent", "")),
        ) + &machine(
            "name=\"gam\" cloneof=\"par\" romof=\"par\"",
            &format!(
                "{}{}{GOOD}",
                rom("own.bin", b"own data", ""),
                rom("video.ug14", b"video data", "")
            ),
        ) + &machine(
            "name=\"sib\" cloneof=\"par\" romof=\"par\"",
            &format!("{}{GOOD}", rom("video.ug14", b"video data", "")),
        )),
    );
    bench.put("arcade/gam/own.bin", b"own data");
    bench.put("arcade/sib/ug14-vid", b"video data");
    let before = bench.listing("arcade");
    let judged = bench.judge("gam", &bench.path("arcade/gam"), &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::Corrected);
    let link = judged.rompaths[0].join("gam/video.ug14");
    assert_eq!(
        std::fs::read_link(link).unwrap(),
        bench.path("arcade/sib/ug14-vid")
    );
    assert_eq!(before, bench.listing("arcade"));
}

#[test]
fn only_a_folder_really_inside_our_own_counts_as_prepared() {
    let bench = Bench::new("");
    let real = bench.path("play/emuwiz-arcade-set-gam-1/files");
    std::fs::create_dir_all(&real).unwrap();
    assert!(prepared::is_prepared(&real));
    // The right name in the wrong place, and links into and out of ours.
    let outside = bench.path("arcade/emuwiz-arcade-set-gam-1/files");
    std::fs::create_dir_all(&outside).unwrap();
    assert!(!prepared::is_prepared(&outside));
    let link = bench.path("play/emuwiz-arcade-set-gam-2");
    std::os::unix::fs::symlink(outside.parent().unwrap(), &link).unwrap();
    assert!(!prepared::is_prepared(&link.join("files")));
    assert!(!prepared::is_prepared(&bench.path("play/gone/files")));

    let own = bench.path("arcade");
    let paths = [outside.clone(), real.clone()];
    let argument = crate::arcade_mame_routing::rompath_argument(&own, &paths);
    let expected = [&real, &own, &outside].map(|path| path.to_str().unwrap());
    assert_eq!(argument.to_str().unwrap(), expected.join(";"));
}

/// MAME takes a ZIP member of the right name even when its content is wrong.
#[test]
fn another_sets_zip_never_hides_the_sets_own_good_file() {
    let bench = Bench::new(&machine(
        "name=\"gam\"",
        &format!(
            "{}{}{GOOD}",
            rom("1.bin", b"own data", ""),
            rom("2.bin", b"borrowed", "")
        ),
    ));
    bench.put("arcade/gam/1.bin", b"own data");
    let zip = bench.zip(
        "bios/other.zip",
        &[("1.bin", b"not this one"), ("x", b"borrowed")],
    );
    let extras = [bench.path("bios")];
    let judged = bench.judge("gam", &bench.path("arcade/gam"), &extras);
    assert_eq!(judged.condition, ArcadeSetCondition::Corrected);
    assert!(judged.rompaths[0].ends_with("files"), "searched first");
    assert_eq!(
        std::fs::read_link(judged.rompaths[0].join("gam/1.bin")).unwrap(),
        bench.path("arcade/gam/1.bin")
    );
    let link = judged.rompaths[1].join("gam.zip");
    assert_eq!(std::fs::read_link(link).unwrap(), zip);
}

#[test]
fn mames_place_in_the_queue_is_free_while_files_are_searched() {
    struct Counted(std::cell::RefCell<Vec<&'static str>>, bool);
    impl MameSlot for Counted {
        fn release(&self) {
            self.0.borrow_mut().push("released");
        }
        fn take(&self) -> bool {
            self.0.borrow_mut().push("taken");
            self.1
        }
    }
    let bench = Bench::new(&machine(
        "name=\"gam\"",
        &format!("{}{GOOD}", rom("new.bin", b"aaaa", "")),
    ));
    bench.put("arcade/gam/old.bin", b"aaaa");
    let (exe, set, folder) = (
        bench.path("mame"),
        bench.path("arcade/gam"),
        bench.path("play"),
    );
    let never = AtomicBool::new(false);
    let timeout = Duration::from_secs(20);
    for again in [true, false] {
        let slot = Counted(Default::default(), again);
        let judged = correct_arcade_set(
            &CorrectionRequest {
                executable: &exe,
                set: "gam",
                set_path: &set,
                extra_rompaths: &[],
                library: None,
                folder: Some(&folder),
                timeout,
                cancel: &never,
                slot: &slot,
            },
            probe_arcade_set(&exe, "gam", &set, &[], timeout, &never),
        );
        assert_eq!(*slot.0.borrow(), ["released", "taken"]);
        // Stopped while it waited: no answer to remember.
        assert_eq!(
            (judged.condition.playable(), judged.unfinished),
            (again, !again)
        );
    }
}

#[test]
fn a_mount_or_link_inside_an_arcade_folder_is_not_touched_by_the_listing() {
    use crate::repair::duplicate_storage::StorageMap;
    let bench = Bench::new("");
    bench.put("arcade/cloud/old.bin", b"old1");
    bench.put("arcade/near/n.bin", b"near--1");
    let (play, roots) = (bench.path("play"), [bench.path("arcade")]);
    let never = AtomicBool::new(false);
    let index = rom_index::file(&play);
    let found = |name: &str, size| rom_index::candidates(&index, name, size, None);
    let root = "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n";
    let table = format!(
        "{root}2 1 0:50 / {} rw - fuse.rclone remote rw\n3 1 0:51 / /emuwiz-no-such-nas rw - nfs4 nas:/ rw\n",
        bench.path("arcade/cloud").display()
    );
    let local = StorageMap::from_mountinfo(root);
    assert!(rom_index::refresh_on(
        &local,
        &play,
        &roots,
        &never,
        rom_index::Look::Once,
        &mut |_, _| ()
    ));
    assert_eq!(found("old.bin", 4).len(), 1);
    assert!(rom_index::not_searched(&index).is_empty());

    // Now "cloud" is a mount that may not answer, and one link leads to
    // another. That one does not exist here: had it been looked at, it would
    // have been dropped as a dead link instead of being noted.
    bench.put("arcade/cloud/new.bin", b"new-22");
    bench.put("arcade/near/second.bin", b"second-333");
    for link in ["arcade/linked", "arcade/near/away.bin"] {
        std::os::unix::fs::symlink("/emuwiz-no-such-nas/sets", bench.path(link)).unwrap();
    }
    std::os::unix::fs::symlink(bench.path("nothing"), bench.path("arcade/dead")).unwrap();
    rom_index::forget_fresh(&index);
    let mounted = StorageMap::from_mountinfo(&table);
    assert!(rom_index::refresh_on(
        &mounted,
        &play,
        &roots,
        &never,
        rom_index::Look::Once,
        &mut |_, _| ()
    ));
    assert_eq!(found("old.bin", 4).len(), 1, "what was known is kept");
    assert!(found("new.bin", 6).is_empty(), "not read");
    assert_eq!(found("second.bin", 10).len(), 1, "neighbours are listed");
    assert_eq!(
        rom_index::not_searched(&index),
        [bench.path("arcade/cloud"), bench.path("arcade/linked")]
    );

    // A link is followed as long as it stays on this computer's disks.
    bench.put("elsewhere/e.bin", b"elsewhere-4444");
    std::os::unix::fs::symlink("../elsewhere", bench.path("arcade/here")).unwrap();
    rom_index::forget_fresh(&index);
    assert!(rom_index::refresh_on(
        &mounted,
        &play,
        &roots,
        &never,
        rom_index::Look::Once,
        &mut |_, _| ()
    ));
    assert_eq!(found("e.bin", 14), [bench.path("arcade/here/e.bin")]);

    // The whole folder on such storage: noted, and nothing is forgotten.
    let table = format!(
        "{root}2 1 0:50 / {} rw - nfs4 nas:/ rw\n",
        bench.path("arcade").display()
    );
    rom_index::forget_fresh(&index);
    let mounted = StorageMap::from_mountinfo(&table);
    assert!(rom_index::refresh_on(
        &mounted,
        &play,
        &roots,
        &never,
        rom_index::Look::Once,
        &mut |_, _| ()
    ));
    assert_eq!(rom_index::not_searched(&index), roots);
    assert_eq!(found("second.bin", 10).len(), 1);
}

#[test]
fn a_disk_image_in_an_unrelated_set_is_found_by_its_header_and_never_by_its_name() {
    let chd = |sha1: u8| {
        let mut bytes = vec![0u8; 124];
        bytes[..8].copy_from_slice(b"MComprHD");
        bytes[8..12].copy_from_slice(&124u32.to_be_bytes());
        bytes[12..16].copy_from_slice(&5u32.to_be_bytes());
        bytes[32..40].copy_from_slice(&0x2_0000u64.to_be_bytes());
        bytes[56..60].copy_from_slice(&0x2_0000u32.to_be_bytes());
        bytes[60..64].copy_from_slice(&0x800u32.to_be_bytes());
        bytes[64..84].fill(0x77);
        bytes[84..104].fill(sha1);
        bytes
    };
    let bench = Bench::new(&machine(
        "name=\"gam\"",
        &format!(
            "{}<disk name=\"gamdisk\" sha1=\"{}\"/>{GOOD}",
            rom("a.bin", b"aaaa", ""),
            "11".repeat(20)
        ),
    ));
    bench.put("arcade/gam/a.bin", b"aaaa");
    bench.put("arcade/unrelated/gamdisk.chd", &chd(0x22));
    let set = bench.path("arcade/gam");
    let (play, roots) = (bench.path("play"), [bench.path("arcade")]);
    let never = AtomicBool::new(false);
    assert!(rom_index::refresh(&play, &roots, &never));
    let judged = bench.judge("gam", &set, &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::ChdMissing);
    assert!(judged.rompaths.is_empty(), "another disk of that name");

    let right = bench.put("arcade/third/older name.chd", &chd(0x11));
    rom_index::forget_fresh(&rom_index::file(&play));
    assert!(rom_index::refresh(&play, &roots, &never));
    let judged = bench.judge("gam", &set, &[]);
    assert_eq!(judged.condition, ArcadeSetCondition::Corrected);
    let link = judged.rompaths[0].join("gam/gamdisk.chd");
    assert_eq!(std::fs::read_link(link).unwrap(), right);
}

#[test]
fn a_windows_drive_mounted_through_fuse_is_a_local_drive() {
    use crate::repair::duplicate_storage::StorageMap;
    let bench = Bench::new("");
    bench.put("usb/arcade/gam/a.bin", b"aaaa");
    let table = format!(
        "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n2 1 8:17 / {} rw - fuseblk /dev/sdb1 rw\n",
        bench.path("usb").display()
    );
    let (play, roots) = (bench.path("play"), [bench.path("usb/arcade")]);
    let storage = StorageMap::from_mountinfo(&table);
    let never = AtomicBool::new(false);
    assert!(rom_index::refresh_on(
        &storage,
        &play,
        &roots,
        &never,
        rom_index::Look::Once,
        &mut |_, _| ()
    ));
    let index = rom_index::file(&play);
    assert!(rom_index::not_searched(&index).is_empty());
    assert_eq!(rom_index::candidates(&index, "a.bin", 4, None).len(), 1);
}

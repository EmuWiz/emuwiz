use super::*;

fn put(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, bytes).unwrap();
    path
}

struct Lab {
    _root: tempfile::TempDir,
    bios: PathBuf,
    system: PathBuf,
    journal: PathBuf,
}

fn lab() -> Lab {
    let root = tempfile::tempdir().unwrap();
    let bios = root.path().join("bios");
    let system = root.path().join("retroarch-system");
    fs::create_dir_all(&bios).unwrap();
    fs::create_dir_all(&system).unwrap();
    let journal = root.path().join("journal.json");
    Lab {
        _root: root,
        bios,
        system,
        journal,
    }
}

#[test]
fn x68000_files_are_copied_into_the_core_folder_and_the_originals_stay() {
    let lab = lab();
    let ipl = put(&lab.bios, "keropi/iplrom.dat", b"ipl");
    put(&lab.bios, "keropi/cgrom.dat", b"cg");
    let plan = preview(&lab.bios, &lab.system, "Sharp X68000").unwrap();
    let copies: Vec<_> = plan.iter().filter(|i| i.step == Step::Copy).collect();
    assert_eq!(copies.len(), 2);
    assert!(
        plan.iter()
            .any(|i| i.name == "iplrom30.dat" && i.step == Step::NotInFolder)
    );
    assert!(
        copies
            .iter()
            .all(|i| i.evidence == Some(Evidence::Probably))
    );
    // Nothing happens at the preview.
    assert!(!lab.system.join("keropi").exists());

    let done = apply(&plan, &lab.system, &lab.journal).unwrap();
    assert_eq!(done.copied.len(), 2);
    assert_eq!(
        fs::read(lab.system.join("keropi/iplrom.dat")).unwrap(),
        b"ipl"
    );
    assert_eq!(fs::read(&ipl).unwrap(), b"ipl", "the original is untouched");
}

#[test]
fn a_different_file_already_there_is_a_conflict_and_is_never_overwritten() {
    let lab = lab();
    put(&lab.bios, "iplrom.dat", b"mine");
    put(&lab.system, "keropi/iplrom.dat", b"theirs");
    let plan = preview(&lab.bios, &lab.system, "Sharp X68000").unwrap();
    let item = plan.iter().find(|i| i.name == "iplrom.dat").unwrap();
    assert_eq!(item.step, Step::Conflict);
    apply(&plan, &lab.system, &lab.journal).unwrap();
    assert_eq!(
        fs::read(lab.system.join("keropi/iplrom.dat")).unwrap(),
        b"theirs"
    );
}

#[test]
fn the_same_file_already_there_is_left_alone() {
    let lab = lab();
    put(&lab.bios, "iplrom.dat", b"same");
    put(&lab.system, "keropi/iplrom.dat", b"same");
    let plan = preview(&lab.bios, &lab.system, "Sharp X68000").unwrap();
    let item = plan.iter().find(|i| i.name == "iplrom.dat").unwrap();
    assert_eq!(item.step, Step::AlreadyThere);
}

#[test]
fn a_known_checksum_is_verified_and_a_wrong_one_is_not_copied() {
    let lab = lab();
    // MD5 of the empty file is not on any list, so a "lynxboot.img" with
    // other bytes is "different".
    put(&lab.bios, "lynx/lynxboot.img", b"not the boot rom");
    let plan = preview(&lab.bios, &lab.system, "Atari Lynx").unwrap();
    assert_eq!(plan[0].step, Step::NotCopied);
    assert_eq!(plan[0].evidence, Some(Evidence::Different));
    let done = apply(&plan, &lab.system, &lab.journal).unwrap();
    assert!(done.copied.is_empty());
    assert!(!lab.system.join("lynxboot.img").exists());
}

#[test]
fn a_collection_name_is_found_in_any_letter_case_and_under_another_name() {
    let lab = lab();
    put(&lab.bios, "Deep/Down/IPLROM.DAT", b"x");
    let plan = preview(&lab.bios, &lab.system, "Sharp X68000").unwrap();
    assert_eq!(plan[0].step, Step::Copy);
    // The other name for the ColecoVision file is looked for too.
    let coleco = preview(&lab.bios, &lab.system, "ColecoVision").unwrap();
    assert_eq!(coleco[0].step, Step::NotInFolder);
    put(&lab.bios, "bioscv.rom", b"y");
    let coleco = preview(&lab.bios, &lab.system, "ColecoVision").unwrap();
    assert_eq!(coleco[0].destination, lab.system.join("colecovision.rom"));
}

#[cfg(unix)]
#[test]
fn a_link_in_the_collection_is_not_followed_and_a_link_at_the_destination_is_a_conflict() {
    let lab = lab();
    let outside = put(&lab.bios, "real/iplrom.dat", b"x");
    fs::remove_file(&outside).unwrap();
    std::os::unix::fs::symlink("/etc/hostname", lab.bios.join("iplrom.dat")).unwrap();
    let plan = preview(&lab.bios, &lab.system, "Sharp X68000").unwrap();
    assert_eq!(
        plan[0].step,
        Step::NotInFolder,
        "a link is never read as a BIOS file"
    );

    put(&lab.bios, "cgrom.dat", b"cg");
    fs::create_dir_all(lab.system.join("keropi")).unwrap();
    std::os::unix::fs::symlink("/etc/hostname", lab.system.join("keropi/cgrom.dat")).unwrap();
    let plan = preview(&lab.bios, &lab.system, "Sharp X68000").unwrap();
    let item = plan.iter().find(|i| i.name == "cgrom.dat").unwrap();
    assert_eq!(item.step, Step::Conflict);
}

#[test]
fn undo_removes_only_what_was_copied_and_keeps_a_file_changed_since() {
    let lab = lab();
    put(&lab.bios, "iplrom.dat", b"a");
    put(&lab.bios, "cgrom.dat", b"b");
    let plan = preview(&lab.bios, &lab.system, "Sharp X68000").unwrap();
    apply(&plan, &lab.system, &lab.journal).unwrap();
    // The player edits one copy afterwards.
    fs::write(lab.system.join("keropi/cgrom.dat"), b"edited").unwrap();
    // A file that was there before is not in the journal.
    put(&lab.system, "keropi/other.dat", b"mine");
    let (removed, kept) = undo(&lab.journal).unwrap();
    assert_eq!((removed, kept), (1, 1));
    assert!(!lab.system.join("keropi/iplrom.dat").exists());
    assert_eq!(
        fs::read(lab.system.join("keropi/cgrom.dat")).unwrap(),
        b"edited"
    );
    assert!(lab.system.join("keropi/other.dat").exists());
    assert!(
        lab.journal.exists(),
        "the journal stays while something is kept"
    );
}

#[test]
fn undo_of_a_clean_setup_leaves_the_system_folder_as_it_was() {
    let lab = lab();
    put(&lab.bios, "iplrom.dat", b"a");
    let plan = preview(&lab.bios, &lab.system, "Sharp X68000").unwrap();
    apply(&plan, &lab.system, &lab.journal).unwrap();
    assert!(lab.system.join("keropi/iplrom.dat").exists());
    assert_eq!(undo(&lab.journal).unwrap(), (1, 0));
    assert!(
        !lab.system.join("keropi").exists(),
        "the folder it made is gone"
    );
    assert!(!lab.journal.exists());
}

#[test]
fn a_missing_system_folder_is_not_invented() {
    let lab = lab();
    put(&lab.bios, "iplrom.dat", b"a");
    let gone = lab.system.join("nowhere");
    let plan = preview(&lab.bios, &gone, "Sharp X68000").unwrap();
    assert!(apply(&plan, &gone, &lab.journal).is_err());
    assert!(!gone.exists());
}

#[test]
fn every_table_row_names_files_and_a_known_system_has_a_row() {
    assert_eq!(CORE_BIOS.len(), 8);
    assert!(
        CORE_BIOS
            .iter()
            .all(|s| !s.files.is_empty() && !s.core.is_empty())
    );
    assert!(system_for("sharp x68000").is_some());
    assert!(system_for("Dreamcast").is_none());
}

#[test]
fn a_collection_is_proposed_from_the_mame_rompath_with_a_count_of_known_files() {
    let lab = lab();
    put(&lab.bios, "keropi/iplrom.dat", b"a");
    put(&lab.bios, "quasi88/n88_0.rom", b"b");
    put(&lab.bios, "readme.txt", b"c");
    let empty = lab.system.clone();
    let text = format!(
        "# comment\nrompath                   {};{}\nrompath_other x\n",
        empty.display(),
        lab.bios.display()
    );
    let folders = folders_from_mame_ini(&text);
    assert_eq!(folders, vec![empty, lab.bios.clone()]);
    let proposal = propose_collection(&folders).unwrap();
    assert_eq!(proposal.folder, lab.bios);
    assert_eq!(proposal.recognised, 2);
}

#[test]
fn no_proposal_when_no_folder_holds_a_known_file_and_relative_paths_are_ignored() {
    let lab = lab();
    put(&lab.bios, "notes.txt", b"x");
    assert_eq!(propose_collection(std::slice::from_ref(&lab.bios)), None);
    assert!(folders_from_mame_ini("rompath roms;/abs/path").len() == 1);
    assert!(folders_from_mame_ini("rompath_x roms").is_empty());
}

/// The destination names must be the ones the core declares in its own `.info` file,
/// because EmuWiz's readiness check (and RetroArch's first try) is exact-case. Skipped
/// where no libretro info files are installed.
#[test]
fn destination_names_match_what_the_core_declares_exactly() {
    let info_dir = std::path::Path::new("/usr/share/libretro/info");
    for entry in CORE_BIOS {
        let Ok(text) = fs::read_to_string(info_dir.join(format!("{}_libretro.info", entry.core)))
        else {
            continue;
        };
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            if !(key.starts_with("firmware") && key.ends_with("_path")) {
                continue;
            }
            let declared = value.trim().trim_matches('"');
            let declared = declared
                .strip_prefix(&format!("{}/", entry.subdir))
                .unwrap_or(declared);
            let ours: Vec<&str> = entry.files.iter().map(|f| f.name).collect();
            let same_but_case = ours
                .iter()
                .any(|n| n.eq_ignore_ascii_case(declared) && *n != declared);
            assert!(
                !same_but_case,
                "{}: the core declares {declared} but the table spells it differently ({ours:?})",
                entry.core
            );
        }
    }
}

#[test]
fn undo_keeps_firmware_that_was_already_there_before_the_copy() {
    let lab = lab();
    put(&lab.bios, "iplrom.dat", b"rom-a");
    put(&lab.bios, "cgrom.dat", b"rom-b");
    // The person already had one of the two in the core's folder.
    let existing = put(&lab.system, "keropi/iplrom.dat", b"rom-a");
    let plan = preview(&lab.bios, &lab.system, "Sharp X68000").unwrap();
    let done = apply(&plan, &lab.system, &lab.journal).unwrap();
    assert_eq!(done.copied.len(), 1, "only the missing file is copied");
    let (removed, _) = undo(&lab.journal).unwrap();
    assert_eq!(removed, 1);
    assert!(
        existing.exists(),
        "firmware that was there first is never removed"
    );
    assert!(!lab.system.join("keropi/cgrom.dat").exists());
}

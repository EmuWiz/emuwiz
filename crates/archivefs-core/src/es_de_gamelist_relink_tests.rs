//! ES-DE gamelist relink tests. Scratch folders only.

use super::*;

const GAMELIST: &str = "<?xml version=\"1.0\"?>\n<gameList>\n\t<game>\n\t\t<path>./Old &amp; Name.sfc</path>\n\t\t<name>Old</name>\n\t\t<favorite>true</favorite>\n\t</game>\n\t<game>\n\t\t<path>./Other.sfc</path>\n\t\t<name>Other</name>\n\t</game>\n</gameList>\n";

struct Scratch {
    _temp: tempfile::TempDir,
    es_de: PathBuf,
    roms: PathBuf,
    gamelist: PathBuf,
}

fn scratch(xml: &str) -> Scratch {
    let temp = tempfile::tempdir().unwrap();
    let es_de = temp.path().join("ES-DE");
    let roms = temp.path().join("ROMs");
    std::fs::create_dir_all(roms.join("snes")).unwrap();
    let gamelist = es_de.join("gamelists/snes/gamelist.xml");
    std::fs::create_dir_all(gamelist.parent().unwrap()).unwrap();
    std::fs::write(&gamelist, xml).unwrap();
    Scratch {
        _temp: temp,
        es_de,
        roms,
        gamelist,
    }
}

fn one(from: &Path, to: &Path) -> BTreeMap<PathBuf, PathBuf> {
    BTreeMap::from([(from.to_path_buf(), to.to_path_buf())])
}

fn backups(gamelist: &Path) -> usize {
    std::fs::read_dir(gamelist.parent().unwrap())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".emuwiz-before-"))
        .count()
}

/// Only the moved game's `<path>` text changes; every other byte (other
/// entries, metadata, whitespace, the XML declaration) is kept, a backup is
/// kept beside it, and the Undo direction points it back.
#[test]
fn a_rename_and_its_undo_change_only_that_path() {
    let s = scratch(GAMELIST);
    let old = s.roms.join("snes/Old & Name.sfc");
    let new = s.roms.join("snes/New <Name>.sfc");
    let roots = vec![s.roms.clone()];

    let report = relink_gamelists_with(&s.es_de, &roots, &one(&old, &new), false);
    assert_eq!(report.items, 1, "{report:?}");
    assert_eq!(report.rewritten.len(), 1);
    let after = std::fs::read_to_string(&s.gamelist).unwrap();
    assert_eq!(
        after,
        GAMELIST.replace("./Old &amp; Name.sfc", "./New &lt;Name&gt;.sfc")
    );
    assert_eq!(
        std::fs::read_to_string(&report.rewritten[0].1).unwrap(),
        GAMELIST,
        "the backup is the file as it was"
    );

    let back = relink_gamelists_with(&s.es_de, &roots, &one(&new, &old), false);
    assert_eq!(back.items, 1);
    assert_eq!(std::fs::read_to_string(&s.gamelist).unwrap(), GAMELIST);
    assert_eq!(backups(&s.gamelist), 2, "every backup is kept");
}

/// A game moved out of its system's ROM folder, or to a name the gamelist
/// already lists, is reported and its entry left as it was.
#[test]
fn entries_that_cannot_follow_are_left_and_reported() {
    let s = scratch(GAMELIST);
    let roots = vec![s.roms.clone()];
    let old = s.roms.join("snes/Old & Name.sfc");

    let away = relink_gamelists_with(
        &s.es_de,
        &roots,
        &one(&old, &s.roms.join("Misc/Old & Name.sfc")),
        false,
    );
    assert_eq!(away.items, 0);
    assert!(
        away.skipped[0].1.contains("ES-DE does not read games from"),
        "{away:?}"
    );
    assert_eq!(std::fs::read_to_string(&s.gamelist).unwrap(), GAMELIST);

    let taken = relink_gamelists_with(
        &s.es_de,
        &roots,
        &one(&old, &s.roms.join("snes/Other.sfc")),
        false,
    );
    assert_eq!(taken.items, 0);
    assert!(
        taken.skipped[0]
            .1
            .contains("already listed under its new name")
    );
    assert_eq!(std::fs::read_to_string(&s.gamelist).unwrap(), GAMELIST);
    assert_eq!(backups(&s.gamelist), 0, "nothing changed, nothing kept");
}

/// While ES-DE may be open nothing is written.
#[test]
fn nothing_is_written_while_es_de_may_be_open() {
    let s = scratch(GAMELIST);
    let old = s.roms.join("snes/Old & Name.sfc");
    let report = relink_gamelists_with(
        &s.es_de,
        std::slice::from_ref(&s.roms),
        &one(&old, &s.roms.join("snes/New.sfc")),
        true,
    );
    assert!(report.retroarch_running);
    assert_eq!(std::fs::read_to_string(&s.gamelist).unwrap(), GAMELIST);
    assert!(summary_line(&report).unwrap().contains("ES-DE may be open"));
}

/// ES-DE's AppImage shows as `AppRun`: its program path or command line
/// decides, and when neither can be read it counts as possibly ES-DE.
#[test]
fn the_running_check_sees_the_appimage_and_fails_closed() {
    assert_eq!(classify("es-de", None, None), Seen::EsDe);
    assert_eq!(
        classify("AppRun", Some("/tmp/.mount_ES-DE_x/AppRun"), None),
        Seen::EsDe
    );
    assert_eq!(
        classify(
            "AppRun",
            None,
            Some("/home/u/Applications/ES-DE_x64.AppImage")
        ),
        Seen::EsDe
    );
    assert_eq!(classify("AppRun", None, None), Seen::Unsure);
    assert_eq!(
        classify("AppRun", Some("/tmp/.mount_Other/AppRun"), Some("other")),
        Seen::NotEsDe
    );
    assert_eq!(
        classify("bash", Some("/usr/bin/bash"), Some("bash")),
        Seen::NotEsDe
    );
}

/// The ROM folder may be reached through a link: an entry matched under the
/// resolved folder is rewritten relative to it all the same.
#[test]
fn a_linked_rom_folder_matches_under_either_form() {
    let s = scratch(GAMELIST);
    let link = s.roms.parent().unwrap().join("ROMs-link");
    std::os::unix::fs::symlink(&s.roms, &link).unwrap();
    let roots = vec![link.clone(), s.roms.clone()];
    let report = relink_gamelists_with(
        &s.es_de,
        &roots,
        &one(
            &s.roms.join("snes/Old & Name.sfc"),
            &s.roms.join("snes/sub/New.sfc"),
        ),
        false,
    );
    assert_eq!(report.items, 1);
    assert!(
        std::fs::read_to_string(&s.gamelist)
            .unwrap()
            .contains("<path>./sub/New.sfc</path>")
    );
}

/// A gamelist with no moved game is never touched or backed up.
#[test]
fn unrelated_gamelists_are_untouched() {
    let s = scratch(GAMELIST);
    let report = relink_gamelists_with(
        &s.es_de,
        std::slice::from_ref(&s.roms),
        &one(&s.roms.join("snes/Absent.sfc"), &s.roms.join("snes/B.sfc")),
        false,
    );
    assert_eq!(report, RelinkReport::default());
    assert_eq!(backups(&s.gamelist), 0);
}

/// A backup is staged and renamed in without replacing an earlier one.
#[test]
fn a_backup_never_replaces_an_earlier_one() {
    let s = scratch(GAMELIST);
    let first = keep_backup(&s.gamelist, b"one", 7).unwrap();
    let second = keep_backup(&s.gamelist, b"two", 7).unwrap();
    assert_ne!(first, second);
    assert_eq!(std::fs::read(&first).unwrap(), b"one");
    assert_eq!(std::fs::read(&second).unwrap(), b"two");
    let staging_left = std::fs::read_dir(s.gamelist.parent().unwrap())
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains("emuwiz-staging"));
    assert!(!staging_left);
}

/// Codex P2 on #688: a `<path>` inside a comment (or CDATA) is not an
/// entry and is never changed, so a new name containing `--` can never end
/// up inside a comment and break the file. The real entry still follows.
#[test]
fn a_commented_entry_is_untouched_and_a_double_dash_name_keeps_valid_xml() {
    let xml = "<?xml version=\"1.0\"?>\n<gameList>\n\t<!-- <game><path>./Old.zip</path></game> -->\n\t<game>\n\t\t<path>./Old.zip</path>\n\t\t<desc><![CDATA[<path>./Old.zip</path>]]></desc>\n\t</game>\n</gameList>\n";
    let s = scratch(xml);
    let old = s.roms.join("snes/Old.zip");
    let new = s.roms.join("snes/New--Name.zip");
    let (out, count, left) =
        relink_text(xml, "snes", std::slice::from_ref(&s.roms), &one(&old, &new))
            .unwrap()
            .unwrap();
    assert_eq!(count, 1);
    assert!(left.is_empty());
    assert_eq!(
        out,
        xml.replacen(
            "\t\t<path>./Old.zip</path>",
            "\t\t<path>./New--Name.zip</path>",
            1
        )
    );
    assert!(out.contains("<!-- <game><path>./Old.zip</path></game> -->"));
    assert!(out.contains("<![CDATA[<path>./Old.zip</path>]]>"));
    assert!(well_formed(&out));

    let report = relink_gamelists_with(
        &s.es_de,
        std::slice::from_ref(&s.roms),
        &one(&old, &new),
        false,
    );
    assert_eq!(report.items, 1);
    assert_eq!(std::fs::read_to_string(&s.gamelist).unwrap(), out);
}

/// A gamelist that is not well-formed is reported and never changed.
#[test]
fn a_malformed_gamelist_is_left_and_reported() {
    let xml = "<gameList><game><path>./Old.zip</path></game>";
    let s = scratch(xml);
    let old = s.roms.join("snes/Old.zip");
    let report = relink_gamelists_with(
        &s.es_de,
        std::slice::from_ref(&s.roms),
        &one(&old, &s.roms.join("snes/New.zip")),
        false,
    );
    assert_eq!(report.items, 0);
    assert!(
        report.skipped[0].1.contains("not well-formed XML"),
        "{report:?}"
    );
    assert_eq!(std::fs::read_to_string(&s.gamelist).unwrap(), xml);
    assert_eq!(backups(&s.gamelist), 0);
}

/// Owner 2026-12-03: a game moved to another system takes its whole entry
/// (name, favourite, every other field) to that system's gamelist, created
/// if ES-DE has the system but no gamelist yet; the Undo takes it back. The
/// other entries stay where they were.
#[test]
fn a_game_moved_to_another_system_takes_its_entry_and_back_on_undo() {
    // ES-DE has no nes gamelist folder yet: nes is a system ES-DE knows
    // (EmuWiz's reviewed table), so its folder and gamelist are created.
    let s = scratch(GAMELIST);
    let old = s.roms.join("snes/Old & Name.sfc");
    let new = s.roms.join("nes/Old & Name.nes");
    let roots = vec![s.roms.clone()];

    let report = relink_gamelists_with(&s.es_de, &roots, &one(&old, &new), false);
    assert_eq!(report.items, 1, "{report:?}");
    let nes = s.es_de.join("gamelists/nes/gamelist.xml");
    let moved = std::fs::read_to_string(&nes).unwrap();
    assert!(
        moved.contains("<path>./Old &amp; Name.nes</path>"),
        "{moved}"
    );
    assert!(moved.contains("<favorite>true</favorite>") && moved.contains("<name>Old</name>"));
    let left = std::fs::read_to_string(&s.gamelist).unwrap();
    assert!(!left.contains("Old &amp; Name") && left.contains("./Other.sfc"));
    assert!(well_formed(&moved) && well_formed(&left));
    assert!(
        report
            .rewritten
            .iter()
            .any(|(file, backup)| file == &nes && backup.as_os_str().is_empty()),
        "a created gamelist has no backup"
    );

    let back = relink_gamelists_with(&s.es_de, &roots, &one(&new, &old), false);
    assert_eq!(back.items, 1, "{back:?}");
    let home = std::fs::read_to_string(&s.gamelist).unwrap();
    assert!(home.contains("<path>./Old &amp; Name.sfc</path>"), "{home}");
    assert!(home.contains("<favorite>true</favorite>"));
    assert!(well_formed(&home));
    assert!(
        !std::fs::read_to_string(&nes)
            .unwrap()
            .contains("Old &amp; Name")
    );
}

/// The new system already lists the game: its entry and metadata are kept
/// and the old entry stays where it was; nothing is written.
#[test]
fn an_entry_the_new_system_already_has_is_kept() {
    let s = scratch(GAMELIST);
    let nes = s.es_de.join("gamelists/nes/gamelist.xml");
    std::fs::create_dir_all(nes.parent().unwrap()).unwrap();
    let theirs = "<gameList>\n\t<game>\n\t\t<path>./Old.nes</path>\n\t\t<name>Mine</name>\n\t</game>\n</gameList>\n";
    std::fs::write(&nes, theirs).unwrap();
    let report = relink_gamelists_with(
        &s.es_de,
        std::slice::from_ref(&s.roms),
        &one(
            &s.roms.join("snes/Old & Name.sfc"),
            &s.roms.join("nes/Old.nes"),
        ),
        false,
    );
    assert_eq!(report.items, 0);
    assert!(report.skipped[0].1.contains("already lists"), "{report:?}");
    assert_eq!(std::fs::read_to_string(&nes).unwrap(), theirs);
    assert_eq!(std::fs::read_to_string(&s.gamelist).unwrap(), GAMELIST);
    assert_eq!(backups(&s.gamelist), 0);
}

/// ORACLE on #701: an Undo moves a cross-system entry back only if it is
/// still exactly as EmuWiz wrote it; one edited since is left, with why.
#[test]
fn an_entry_edited_since_it_was_moved_stays_on_undo() {
    let s = scratch(GAMELIST);
    std::fs::create_dir_all(s.es_de.join("gamelists/nes")).unwrap();
    let old = s.roms.join("snes/Old & Name.sfc");
    let new = s.roms.join("nes/Old & Name.nes");
    let roots = vec![s.roms.clone()];
    let forward = relink_gamelists_with(&s.es_de, &roots, &one(&old, &new), false);
    assert_eq!(forward.moved_entries.len(), 1);
    let expected: BTreeMap<PathBuf, String> = forward.moved_entries.iter().cloned().collect();

    let nes = s.es_de.join("gamelists/nes/gamelist.xml");
    let edited = std::fs::read_to_string(&nes)
        .unwrap()
        .replace("<name>Old</name>", "<name>Renamed by me</name>");
    std::fs::write(&nes, &edited).unwrap();
    let back = relink_gamelists_checked(&s.es_de, &roots, &one(&new, &old), false, Some(&expected));
    assert_eq!(back.items, 0);
    assert!(
        back.skipped[0].1.contains("changed since EmuWiz moved it"),
        "{back:?}"
    );
    assert_eq!(std::fs::read_to_string(&nes).unwrap(), edited);

    // Unedited, it goes back.
    std::fs::write(&nes, edited.replace("Renamed by me", "Old")).unwrap();
    let back = relink_gamelists_checked(&s.es_de, &roots, &one(&new, &old), false, Some(&expected));
    assert_eq!(back.items, 1, "{back:?}");
}

const NES_IN_ITS_FULL_NAME: &str = "<systemList>\n<system><name>nes</name><fullname>Nintendo Entertainment System</fullname><path>%ROMPATH%/Nintendo Entertainment System</path><extension>.nes</extension><command>x</command><platform>nes</platform><theme>nes</theme></system>\n</systemList>\n";

/// Owner 2026-12-03, using Organise's own folder name: a platform with no
/// folder yet gets its full name (`Nintendo Entertainment System`). With
/// ES-DE's default configuration ES-DE does not read that folder, so the
/// entry stays and the reason names where ES-DE reads NES games. When
/// ES-DE's custom systems file says nes is read from that folder, the
/// entry moves to the nes gamelist, created for it.
#[test]
fn organise_folder_names_resolve_through_es_de_configuration() {
    let s = scratch(GAMELIST);
    let folder = crate::dat::rom_organisation::plan::layout_folder_in(&s.roms, "NES").unwrap();
    assert_eq!(folder, "Nintendo Entertainment System");
    let old = s.roms.join("snes/Old & Name.sfc");
    let new = s.roms.join(&folder).join("Old & Name.nes");
    let roots = vec![s.roms.clone()];

    let unread = relink_gamelists_with(&s.es_de, &roots, &one(&old, &new), false);
    assert_eq!(unread.items, 0);
    let why = &unread.skipped[0].1;
    assert!(why.contains("ES-DE does not read games from"), "{why}");
    assert!(
        why.contains(&*s.roms.join("nes").to_string_lossy()),
        "{why}"
    );
    assert!(!s.es_de.join("gamelists/nes").exists());
    assert_eq!(std::fs::read_to_string(&s.gamelist).unwrap(), GAMELIST);

    std::fs::create_dir_all(s.es_de.join("custom_systems")).unwrap();
    std::fs::write(
        s.es_de.join("custom_systems/es_systems.xml"),
        NES_IN_ITS_FULL_NAME,
    )
    .unwrap();
    let moved = relink_gamelists_with(&s.es_de, &roots, &one(&old, &new), false);
    assert_eq!(moved.items, 1, "{moved:?}");
    let nes = std::fs::read_to_string(s.es_de.join("gamelists/nes/gamelist.xml")).unwrap();
    assert!(nes.contains("<path>./Old &amp; Name.nes</path>"), "{nes}");
    let back = relink_gamelists_with(&s.es_de, &roots, &one(&new, &old), false);
    assert_eq!(back.items, 1, "{back:?}");
    assert!(
        std::fs::read_to_string(&s.gamelist)
            .unwrap()
            .contains("./Old &amp; Name.sfc")
    );
}

/// Two systems read from one folder: the move is never guessed.
#[test]
fn a_folder_two_systems_read_is_left() {
    let s = scratch(GAMELIST);
    std::fs::create_dir_all(s.es_de.join("custom_systems")).unwrap();
    std::fs::write(
        s.es_de.join("custom_systems/es_systems.xml"),
        "<systemList><system><name>nes</name><path>%ROMPATH%/consoles</path></system><system><name>famicom</name><path>%ROMPATH%/consoles</path></system></systemList>",
    )
    .unwrap();
    let report = relink_gamelists_with(
        &s.es_de,
        std::slice::from_ref(&s.roms),
        &one(
            &s.roms.join("snes/Old & Name.sfc"),
            &s.roms.join("consoles/Old.nes"),
        ),
        false,
    );
    assert_eq!(report.items, 0);
    assert!(
        report.skipped[0].1.contains("more than one system"),
        "{report:?}"
    );
    assert_eq!(std::fs::read_to_string(&s.gamelist).unwrap(), GAMELIST);
}

#[test]
fn a_rom_folder_on_a_silent_drive_is_not_known_rather_than_waited_on() {
    use crate::repair::duplicate_storage::StorageMap;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let settings = home.join("ES-DE/settings");
    std::fs::create_dir_all(&settings).unwrap();
    let mounted = "/es-de-rom-roots-silent-test";
    let rom_folder = Path::new(mounted).join("ROMs");
    std::fs::write(
        settings.join("es_settings.xml"),
        format!(
            "<?xml version=\"1.0\"?>\n<string name=\"ROMDirectory\" value=\"{}\" />\n",
            rom_folder.display()
        ),
    )
    .unwrap();
    let gate = std::sync::Arc::new(crate::bounded_paths::PathGate::with(
        StorageMap::from_mountinfo(&format!(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {mounted} rw - nfs4 server:/x rw\n"
        )),
        std::time::Duration::from_millis(150),
        std::time::Duration::from_secs(30),
    ));
    let (release, held) = std::sync::mpsc::channel::<()>();
    assert_eq!(gate.ask(&rom_folder, move || held.recv().is_ok()), None);

    let started = std::time::Instant::now();
    let roots = crate::bounded_paths::with_gate(&gate, || rom_roots_answering(&home));
    assert_eq!(roots, None, "a silent ROM folder is not known");
    assert!(started.elapsed() < std::time::Duration::from_secs(3));

    // The home drive answering and the ROM folder on it: known as before.
    let local = home.join("ROMs");
    std::fs::write(
        settings.join("es_settings.xml"),
        format!(
            "<?xml version=\"1.0\"?>\n<string name=\"ROMDirectory\" value=\"{}\" />\n",
            local.display()
        ),
    )
    .unwrap();
    let roots = crate::bounded_paths::with_gate(&gate, || rom_roots_answering(&home));
    assert_eq!(roots, Some(rom_roots(&home)));
    release.send(()).unwrap();
}

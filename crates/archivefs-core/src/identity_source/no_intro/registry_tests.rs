use std::path::Path;

use tempfile::tempdir;

use crate::dat::sources::{DatSourceEntry, DatSourceKind, DatSourceRegistry};

use super::registry::{
    NoIntroSourceSelection, no_intro_selection_fingerprint, select_no_intro_source,
};

const GB_NO_INTRO_XML: &str = r#"<?xml version="1.0"?>
<datafile>
    <header>
        <name>Nintendo - Game Boy</name>
        <version>20250101-120000</version>
        <author>No-Intro</author>
    </header>
    <game name="Alleyway (World)">
        <rom name="Alleyway (World).gb" size="32768" crc="9F73FA30" sha1="ed8070e011713527bdc03e2b9cec9f9c4a7e3aaa"/>
    </game>
</datafile>"#;

const GB_NO_INTRO_XML_OTHER: &str = r#"<?xml version="1.0"?>
<datafile>
    <header>
        <name>Nintendo - Game Boy (Rebuild)</name>
        <version>20250601-000000</version>
        <author>No-Intro</author>
    </header>
    <game name="Tetris (World)">
        <rom name="Tetris (World).gb" size="32768" crc="AAAAAAAA" sha1="bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"/>
    </game>
</datafile>"#;

const TOSEC_XML: &str = r#"<?xml version="1.0"?>
<datafile>
    <header>
        <name>Some TOSEC set</name>
        <version>2025-01-01</version>
        <author>TOSEC</author>
    </header>
    <game name="Not No-Intro">
        <rom name="Not No-Intro.gb" size="1" crc="00000000"/>
    </game>
</datafile>"#;

fn write_dat(dir: &Path, name: &str, contents: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, contents).unwrap();
    path
}

fn file_entry(id: &str, path: std::path::PathBuf, platform: Option<&str>) -> DatSourceEntry {
    let mut entry = DatSourceEntry::new(id.to_string(), id.to_string(), path, DatSourceKind::File);
    entry.platform = platform.map(str::to_string);
    entry
}

#[test]
fn no_configured_source_is_not_imported() {
    let registry = DatSourceRegistry::new();
    let selection = select_no_intro_source(&registry, Some("Game Boy"));
    assert!(matches!(selection, NoIntroSourceSelection::NotImported));
}

#[test]
fn non_no_intro_source_stays_not_imported() {
    let dir = tempdir().unwrap();
    let path = write_dat(dir.path(), "tosec.dat", TOSEC_XML);
    let mut registry = DatSourceRegistry::new();
    registry
        .add(file_entry("tosec", path, Some("Game Boy")))
        .unwrap();

    let selection = select_no_intro_source(&registry, Some("Game Boy"));
    assert!(matches!(selection, NoIntroSourceSelection::NotImported));
}

#[test]
fn configured_no_intro_source_reaches_the_real_lookup_path() {
    let dir = tempdir().unwrap();
    let path = write_dat(dir.path(), "gb.dat", GB_NO_INTRO_XML);
    let mut registry = DatSourceRegistry::new();
    registry
        .add(file_entry("gb-no-intro", path, Some("Game Boy")))
        .unwrap();

    let selection = select_no_intro_source(&registry, Some("Game Boy"));
    match selection {
        NoIntroSourceSelection::Selected(imported) => {
            assert_eq!(imported.system_name, "Nintendo - Game Boy");
            assert_eq!(imported.entry_count, 1);
        }
        other => panic!("expected a single selected No-Intro source, got {other:?}"),
    }
}

#[test]
fn disabled_no_intro_source_is_not_a_candidate() {
    let dir = tempdir().unwrap();
    let path = write_dat(dir.path(), "gb.dat", GB_NO_INTRO_XML);
    let mut registry = DatSourceRegistry::new();
    let mut entry = file_entry("gb-no-intro", path, Some("Game Boy"));
    entry.enabled = false;
    registry.add(entry).unwrap();

    let selection = select_no_intro_source(&registry, Some("Game Boy"));
    assert!(matches!(selection, NoIntroSourceSelection::NotImported));
}

#[test]
fn source_assigned_to_a_different_platform_is_not_a_candidate() {
    let dir = tempdir().unwrap();
    let path = write_dat(dir.path(), "gb.dat", GB_NO_INTRO_XML);
    let mut registry = DatSourceRegistry::new();
    registry
        .add(file_entry("gb-no-intro", path, Some("NES")))
        .unwrap();

    let selection = select_no_intro_source(&registry, Some("Game Boy"));
    assert!(matches!(selection, NoIntroSourceSelection::NotImported));
}

#[test]
fn multiple_matching_no_intro_sources_are_reported_as_ambiguous_not_picked() {
    let dir = tempdir().unwrap();
    let path_a = write_dat(dir.path(), "gb-a.dat", GB_NO_INTRO_XML);
    let path_b = write_dat(dir.path(), "gb-b.dat", GB_NO_INTRO_XML_OTHER);
    let mut registry = DatSourceRegistry::new();
    registry
        .add(file_entry("gb-a", path_a.clone(), Some("Game Boy")))
        .unwrap();
    registry
        .add(file_entry("gb-b", path_b.clone(), Some("Game Boy")))
        .unwrap();

    let selection = select_no_intro_source(&registry, Some("Game Boy"));
    match &selection {
        NoIntroSourceSelection::Ambiguous(labels) => {
            assert_eq!(labels.len(), 2);
            let ids: Vec<&str> = labels
                .iter()
                .map(|label| label.source_id.as_str())
                .collect();
            assert_eq!(ids, ["gb-a", "gb-b"]);
        }
        other => panic!("expected Ambiguous, got {other:?}"),
    }

    // Deterministic: asking again returns the same ambiguous set in the same
    // order, never an arbitrary first pick.
    let selection_again = select_no_intro_source(&registry, Some("Game Boy"));
    match (selection, selection_again) {
        (NoIntroSourceSelection::Ambiguous(a), NoIntroSourceSelection::Ambiguous(b)) => {
            assert_eq!(a, b);
        }
        _ => panic!("expected Ambiguous both times"),
    }
}

#[test]
fn fingerprint_changes_when_a_relevant_source_file_changes_on_disk() {
    let dir = tempdir().unwrap();
    let path = write_dat(dir.path(), "gb.dat", GB_NO_INTRO_XML);
    let mut registry = DatSourceRegistry::new();
    registry
        .add(file_entry("gb-no-intro", path.clone(), Some("Game Boy")))
        .unwrap();

    let before = no_intro_selection_fingerprint(&registry, Some("Game Boy"));
    let before_selection = select_no_intro_source(&registry, Some("Game Boy"));
    assert!(matches!(
        before_selection,
        NoIntroSourceSelection::Selected(_)
    ));

    // Simulate the DAT file being replaced with a newer one on disk, without
    // the registry entry itself changing - a "stale evidence" case.
    std::thread::sleep(std::time::Duration::from_millis(10));
    std::fs::write(&path, GB_NO_INTRO_XML_OTHER).unwrap();

    let after = no_intro_selection_fingerprint(&registry, Some("Game Boy"));
    assert_ne!(
        before, after,
        "fingerprint must change when the source file changes"
    );

    let after_selection = select_no_intro_source(&registry, Some("Game Boy"));
    match after_selection {
        NoIntroSourceSelection::Selected(imported) => {
            assert_eq!(imported.system_name, "Nintendo - Game Boy (Rebuild)");
        }
        other => panic!("expected a re-resolved single source, got {other:?}"),
    }
}

#[test]
fn fingerprint_changes_when_a_source_is_disabled() {
    let dir = tempdir().unwrap();
    let path = write_dat(dir.path(), "gb.dat", GB_NO_INTRO_XML);
    let mut registry = DatSourceRegistry::new();
    registry
        .add(file_entry("gb-no-intro", path, Some("Game Boy")))
        .unwrap();

    let before = no_intro_selection_fingerprint(&registry, Some("Game Boy"));
    registry.get_mut("gb-no-intro").unwrap().enabled = false;
    let after = no_intro_selection_fingerprint(&registry, Some("Game Boy"));

    assert_ne!(before, after);
}

#[test]
fn unchanged_registry_yields_a_stable_fingerprint() {
    let dir = tempdir().unwrap();
    let path = write_dat(dir.path(), "gb.dat", GB_NO_INTRO_XML);
    let mut registry = DatSourceRegistry::new();
    registry
        .add(file_entry("gb-no-intro", path, Some("Game Boy")))
        .unwrap();

    let first = no_intro_selection_fingerprint(&registry, Some("Game Boy"));
    let second = no_intro_selection_fingerprint(&registry, Some("Game Boy"));
    assert_eq!(first, second);
}

/// 2026-11-09: a 450-DAT pack import left unassigned made every new system
/// re-parse every DAT (~25 s per system in Blue). A pack catalogue whose
/// unchanged import name names another system is skipped; a changed file,
/// or one named for this system, is still read.
#[test]
fn unassigned_pack_catalogues_for_other_systems_are_not_reparsed() {
    let dir = tempdir().unwrap();
    let pack = |id: &str, name: &str, system: &str, xml: &str| {
        let path = write_dat(dir.path(), name, xml);
        let mut entry = DatSourceEntry::new(
            id.to_string(),
            format!("No-Intro: {system}"),
            path.clone(),
            DatSourceKind::File,
        );
        entry.origin = Some("browser-assisted No-Intro pack import".to_string());
        let metadata = std::fs::metadata(&path).unwrap();
        entry.health.observed_size_bytes = Some(metadata.len());
        entry.health.observed_modified_unix_seconds = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64);
        entry
    };
    // A real Game Boy DAT mislabelled as SNES at import stands in for "a DAT
    // that would match if it were read": skipping it is observable.
    let snes_named = pack(
        "snes",
        "snes.dat",
        "Nintendo - Super Nintendo Entertainment System",
        GB_NO_INTRO_XML,
    );
    let gb_named = pack("gb", "gb.dat", "Nintendo - Game Boy", GB_NO_INTRO_XML_OTHER);
    let registry = {
        let mut r = DatSourceRegistry::new();
        for e in [snes_named.clone(), gb_named] {
            r.add(e).unwrap();
        }
        r
    };
    let loaded = super::registry::load_no_intro_sources(&registry, Some("Game Boy"));
    let ids: Vec<_> = loaded
        .iter()
        .map(|(label, _)| label.source_id.as_str())
        .collect();
    assert_eq!(
        ids,
        ["gb"],
        "the SNES-named pack DAT is not parsed for Game Boy"
    );

    // Changed since import: never skipped on its old name.
    let mut changed = snes_named;
    changed.health.observed_size_bytes = Some(1);
    let registry = {
        let mut r = DatSourceRegistry::new();
        r.add(changed).unwrap();
        r
    };
    let loaded = super::registry::load_no_intro_sources(&registry, Some("Game Boy"));
    assert_eq!(loaded.len(), 1);
    // No platform asked: everything is read as before.
    let registry = {
        let mut r = DatSourceRegistry::new();
        r.add(pack(
            "x",
            "x.dat",
            "Nintendo - Super Nintendo Entertainment System",
            GB_NO_INTRO_XML,
        ))
        .unwrap();
        r
    };
    assert_eq!(
        super::registry::load_no_intro_sources(&registry, None).len(),
        1
    );
}

/// A catalogue that is not No-Intro is not re-parsed for the next system,
/// but a changed file is read again.
#[test]
fn a_non_no_intro_catalogue_is_parsed_once_per_unchanged_file() {
    let dir = tempdir().unwrap();
    let path = write_dat(dir.path(), "tosec.dat", TOSEC_XML);
    let mut registry = DatSourceRegistry::new();
    registry
        .add(file_entry("tosec", path.clone(), None))
        .unwrap();
    assert!(super::registry::load_no_intro_sources(&registry, Some("Game Boy")).is_empty());
    // Same bytes again: still not No-Intro (now from the memo).
    assert!(super::registry::load_no_intro_sources(&registry, Some("NES")).is_empty());
    // Replaced by a real No-Intro catalogue: read again and found.
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&path, GB_NO_INTRO_XML).unwrap();
    assert_eq!(
        super::registry::load_no_intro_sources(&registry, Some("Game Boy")).len(),
        1
    );
}

fn pack_entry(id: &str, name: &str) -> DatSourceEntry {
    DatSourceEntry::new(
        id.to_string(),
        name.to_string(),
        std::path::PathBuf::from(format!("/pack/{id}.dat")),
        DatSourceKind::File,
    )
}

#[test]
fn a_new_pack_keeps_what_the_person_decided_about_each_catalogue() {
    use super::carry_over_pack_choices;
    use crate::dat::sources::PlatformProvenance;
    let mut chosen = pack_entry("7", "No-Intro: Nintendo - Game Boy Advance (Video)");
    chosen.set_platform_by_person(Some("Game Boy Advance".into()));
    let mut cleared = pack_entry("8", "No-Intro: Nintendo - Game Boy Color");
    cleared.set_platform_by_person(Some("Game Boy Color".into()));
    cleared.set_platform_by_person(None);
    let mut off = pack_entry("9", "No-Intro: Sega - Game Gear");
    off.enabled = false;
    let mut left_off = pack_entry("10", "No-Intro: Sega - 32X");
    left_off.enabled = false;
    let mut recognised = pack_entry("11", "No-Intro: Atari - Lynx");
    recognised.platform = Some("Lynx".into());
    recognised.platform_recognised_from = Some("Atari - Lynx".into());
    let replaced = [chosen, cleared, off, left_off, recognised];
    let automatic = ["10".to_string()].into();
    // The new pack holds them at other places, one with a release label now.
    let carried = |name: &str| {
        let mut entry = pack_entry("300", name);
        carry_over_pack_choices(&mut entry, &replaced, &automatic);
        entry
    };
    let video =
        carried("No-Intro: Nintendo - Game Boy Advance (Video) \u{b7} release 20261201-000000");
    assert_eq!(video.platform.as_deref(), Some("Game Boy Advance"));
    assert_eq!(
        video.platform_provenance(),
        PlatformProvenance::ChosenByPerson
    );
    let gbc = carried("No-Intro: Nintendo - Game Boy Color");
    assert!(gbc.platform.is_none() && gbc.automatic_system_declined);
    assert!(!carried("No-Intro: Sega - Game Gear").enabled);
    assert!(
        carried("No-Intro: Sega - 32X").enabled,
        "EmuWiz's own choice"
    );
    assert_eq!(carried("No-Intro: Atari - Lynx").platform, None);
    let other = carried("No-Intro: Nintendo - Game Boy Advance");
    assert!(other.platform.is_none() && other.enabled && !other.automatic_system_declined);
}

#[test]
fn two_old_catalogues_that_were_set_differently_decide_nothing() {
    use super::carry_over_pack_choices;
    let name = "No-Intro: Nintendo - Game Boy Advance";
    let mut chosen = pack_entry("1", name);
    chosen.set_platform_by_person(Some("Game Boy Advance".into()));
    let mut off = pack_entry("2", name);
    off.enabled = false;
    let mut entry = pack_entry("300", name);
    carry_over_pack_choices(&mut entry, &[chosen, off], &Default::default());
    assert!(entry.platform.is_none() && entry.enabled);
}

//! Disposable fixtures only: every catalogue and settings file lives in a
//! temporary directory.

use std::path::{Path, PathBuf};

use super::*;
use crate::dat::limits::DatLimits;
use crate::dat::sources::config::{
    load_dat_sources_config_from, load_dat_sources_config_with_revision, save_dat_sources_config_to,
};
use crate::dat::sources::validation::validate_dat_source;
use crate::dat::sources::{DatSourceEntry, DatSourceKind, DatSourceRegistry, PlatformProvenance};

fn dat(header: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<datafile>
    <header>
        <name>{header}</name>
        <version>20260101-000000</version>
        <author>No-Intro</author>
    </header>
    <game name="Game (World)">
        <rom name="game.bin" size="4" crc="0c7e7fd8" md5="098f6bcd4621d373cade4e832627b4f6" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/>
    </game>
</datafile>"#
    )
}

struct Setup {
    dir: tempfile::TempDir,
    config: PathBuf,
}

impl Setup {
    /// Registers one file catalogue per `(id, file name, header)` and
    /// validates each, exactly as the DAT page does, then saves.
    fn new(catalogues: &[(&str, &str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut registry = DatSourceRegistry::new();
        for (id, file, header) in catalogues {
            let path = dir.path().join(file);
            std::fs::write(&path, dat(header)).unwrap();
            let mut entry =
                DatSourceEntry::new(id.to_string(), file.to_string(), path, DatSourceKind::File);
            validate_into(&mut entry);
            registry.add(entry).unwrap();
        }
        let config = dir.path().join("dat_sources.toml");
        save_dat_sources_config_to(&config, &registry.to_config()).unwrap();
        Self { dir, config }
    }

    fn registry(&self) -> DatSourceRegistry {
        DatSourceRegistry::from_config(&load_dat_sources_config_from(&self.config).unwrap()).0
    }

    fn revision(&self) -> DatSourcesRevision {
        load_dat_sources_config_with_revision(&self.config)
            .unwrap()
            .1
    }

    fn edit(&self, change: impl FnOnce(&mut DatSourceRegistry)) {
        let mut registry = self.registry();
        change(&mut registry);
        save_dat_sources_config_to(&self.config, &registry.to_config()).unwrap();
    }

    fn path(&self, file: &str) -> PathBuf {
        self.dir.path().join(file)
    }
}

fn validate_into(entry: &mut DatSourceEntry) {
    let (report, _) = validate_dat_source(entry, DatLimits::default());
    entry.health = report.to_health(&entry.path, entry.kind);
}

fn platforms(registry: &DatSourceRegistry) -> Vec<(String, Option<String>)> {
    registry
        .entries()
        .iter()
        .map(|entry| (entry.id.clone(), entry.platform.clone()))
        .collect()
}

fn group_of(registry: &DatSourceRegistry, id: &str) -> RecognitionGroup {
    recognition_rows(registry)
        .into_iter()
        .find(|row| row.source_id == id)
        .unwrap()
        .group
}

fn touch(path: &Path) {
    let text = std::fs::read_to_string(path).unwrap();
    std::fs::write(path, text.replace("Game (World)", "Other Game (World)")).unwrap();
}

#[test]
fn validation_records_the_header_and_saving_keeps_it() {
    let setup = Setup::new(&[("gbc", "renamed.dat", "Nintendo - Game Boy Color")]);
    let registry = setup.registry();
    let header = registry.entries()[0].health.current_header().unwrap();
    assert_eq!(header.name.as_deref(), Some("Nintendo - Game Boy Color"));
    assert_eq!(
        recognition_state(&registry.entries()[0]),
        RecognitionState::Recognised(CatalogueRecognition::Games {
            platform: "Game Boy Color"
        })
    );
}

#[test]
fn validation_alone_never_assigns_a_system() {
    let setup = Setup::new(&[
        ("gbc", "gbc.dat", "Nintendo - Game Boy Color"),
        ("gba", "gba.dat", "Nintendo - Game Boy Advance"),
    ]);
    assert!(
        platforms(&setup.registry())
            .iter()
            .all(|(_, platform)| platform.is_none())
    );
}

#[test]
fn the_file_name_is_never_used() {
    // The file is named like a Game Boy Color list but its header is not.
    let setup = Setup::new(&[(
        "x",
        "Nintendo - Game Boy Color (20260101).dat",
        "Source Code - Nintendo - Game Boy Color",
    )]);
    let registry = setup.registry();
    assert!(safe_matches(&registry).is_empty());
    assert_eq!(group_of(&registry, "x"), RecognitionGroup::CannotUse);
}

#[test]
fn the_summary_groups_every_kind_of_catalogue() {
    let setup = Setup::new(&[
        ("safe", "a.dat", "Nintendo - Game Boy Color"),
        ("extra", "b.dat", "Nintendo - Game Boy Advance (e-Reader)"),
        ("ambiguous", "c.dat", "IBM - PC and Compatibles"),
        ("source", "d.dat", "Source Code - Nintendo - Game Boy Color"),
        ("unsupported", "e.dat", "Epoch - Super Cassette Vision"),
        ("chosen", "f.dat", "Nintendo - Game Boy"),
        ("conflict", "g.dat", "Sega - Game Gear"),
        ("off", "h.dat", "Nintendo - Virtual Boy"),
    ]);
    setup.edit(|registry| {
        registry.get_mut("chosen").unwrap().platform = Some("Game Boy".into());
        registry.get_mut("conflict").unwrap().platform = Some("MasterSystem".into());
        registry.get_mut("off").unwrap().enabled = false;
    });
    let registry = setup.registry();
    for (id, group) in [
        ("safe", RecognitionGroup::SafeMatch),
        ("extra", RecognitionGroup::Extras),
        ("ambiguous", RecognitionGroup::Ambiguous),
        ("source", RecognitionGroup::CannotUse),
        ("unsupported", RecognitionGroup::CannotUse),
        ("chosen", RecognitionGroup::AlreadySet),
        ("conflict", RecognitionGroup::Conflict),
        ("off", RecognitionGroup::TurnedOff),
    ] {
        assert_eq!(group_of(&registry, id), group, "{id}");
    }
    let matches = safe_matches(&registry);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].source_id, "safe");
    assert_eq!(matches[0].platform, "Game Boy Color");
}

#[test]
fn a_page_that_looks_at_the_files_elsewhere_shows_the_same_recognition() {
    let setup = Setup::new(&[
        ("safe", "a.dat", "Nintendo - Game Boy Color"),
        ("twin", "b.dat", "Nintendo - Game Boy Color"),
        ("extra", "c.dat", "Nintendo - Game Boy Advance (e-Reader)"),
        ("changed", "d.dat", "Sega - Game Gear"),
        ("gone", "e.dat", "Nintendo - Virtual Boy"),
    ]);
    let registry = setup.registry();
    let before = (recognition_rows(&registry), safe_matches(&registry));
    touch(&setup.path("d.dat"));
    std::fs::remove_file(setup.path("e.dat")).unwrap();

    let mut recogniser = Recogniser::default();
    // Twice: the second time every header name is known already.
    for _ in 0..2 {
        let seen = recogniser.recognise(&registry, |entry| {
            let (size, seconds, nanos) = super::super::validation::observe_file(&entry.path);
            size.map_or(FileNow::Gone, |size| {
                FileNow::Seen(size, seconds.zip(nanos))
            })
        });
        assert_eq!(seen.rows, recognition_rows(&registry));
        assert_eq!(seen.safe, safe_matches(&registry));
        assert_eq!(seen.safe.len(), 2, "not the changed one or the missing one");
    }
    let unseen = recogniser.recognise(&registry, |_| FileNow::NotLookedAt);
    assert_eq!((unseen.rows, unseen.safe), before);
}

#[test]
fn apply_sets_only_the_previewed_safe_matches() {
    let setup = Setup::new(&[
        ("gbc", "gbc.dat", "Nintendo - Game Boy Color"),
        ("gba", "gba.dat", "Nintendo - Game Boy Advance"),
        ("extra", "e.dat", "Nintendo - Game Boy Advance (e-Reader)"),
        ("conflict", "c.dat", "Sega - Game Gear"),
    ]);
    setup.edit(|registry| {
        registry.get_mut("conflict").unwrap().platform = Some("MasterSystem".into());
    });
    let before = setup.registry();
    let preview = safe_matches(&before);
    assert_eq!(preview.len(), 2);
    let applied = apply_safe_matches(
        &setup.config,
        &setup.revision(),
        &setup.registry(),
        &preview,
    )
    .unwrap();
    assert_eq!(applied.applied, preview);
    let after = setup.registry();
    assert_eq!(
        platforms(&after),
        vec![
            ("conflict".into(), Some("MasterSystem".into())),
            ("extra".into(), None),
            ("gba".into(), Some("Game Boy Advance".into())),
            ("gbc".into(), Some("Game Boy Color".into())),
        ]
    );
    assert_eq!(applied.revision, setup.revision());
    // Nothing else about any catalogue changed: no catalogue was enabled or
    // disabled and the validation records are untouched.
    assert_eq!(before.entries().len(), after.entries().len());
    for (old, new) in before.entries().iter().zip(after.entries()) {
        assert_eq!(old.id, new.id);
        assert_eq!(old.enabled, new.enabled);
        assert_eq!(old.health, new.health);
        assert_eq!(old.path, new.path);
    }
    let row = recognition_rows(&after)
        .into_iter()
        .find(|row| row.source_id == "gbc")
        .unwrap();
    assert!(row.assigned_by_recognition);
    assert_eq!(row.group, RecognitionGroup::AlreadySet);
}

#[test]
fn apply_refuses_when_the_settings_changed_after_the_preview() {
    let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
    let revision = setup.revision();
    let preview = safe_matches(&setup.registry());
    // Another window renames a catalogue in the meantime.
    setup.edit(|registry| registry.get_mut("gbc").unwrap().display_name = "Renamed".into());
    let saved = std::fs::read(&setup.config).unwrap();
    let refusal =
        apply_safe_matches(&setup.config, &revision, &setup.registry(), &preview).unwrap_err();
    assert!(matches!(
        refusal,
        ApplyRefusal::Settings(DatSourcesSaveError::ChangedElsewhere)
    ));
    assert_eq!(std::fs::read(&setup.config).unwrap(), saved);
}

#[test]
fn apply_refuses_when_a_catalogue_file_changed_after_its_check() {
    let setup = Setup::new(&[
        ("gbc", "gbc.dat", "Nintendo - Game Boy Color"),
        ("gba", "gba.dat", "Nintendo - Game Boy Advance"),
    ]);
    let preview = safe_matches(&setup.registry());
    std::thread::sleep(std::time::Duration::from_millis(20));
    touch(&setup.path("gba.dat"));
    let saved = std::fs::read(&setup.config).unwrap();
    let refusal = apply_safe_matches(
        &setup.config,
        &setup.revision(),
        &setup.registry(),
        &preview,
    )
    .unwrap_err();
    assert!(
        matches!(&refusal, ApplyRefusal::Stale { display_name, .. } if display_name == "gba.dat"),
        "{refusal:?}"
    );
    // All or nothing: the unchanged catalogue was not set either.
    assert_eq!(std::fs::read(&setup.config).unwrap(), saved);
}

#[test]
fn apply_refuses_when_a_catalogue_file_went_missing() {
    let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
    let preview = safe_matches(&setup.registry());
    std::fs::remove_file(setup.path("gbc.dat")).unwrap();
    assert!(matches!(
        apply_safe_matches(
            &setup.config,
            &setup.revision(),
            &setup.registry(),
            &preview
        )
        .unwrap_err(),
        ApplyRefusal::Stale { .. }
    ));
    assert!(platforms(&setup.registry())[0].1.is_none());
}

#[test]
fn apply_never_overrides_a_system_someone_chose_after_the_preview() {
    let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
    let preview = safe_matches(&setup.registry());
    setup.edit(|registry| registry.get_mut("gbc").unwrap().platform = Some("Game Boy".into()));
    // Even with the new revision, the previewed catalogue is no longer
    // unassigned, so nothing is applied.
    let refusal = apply_safe_matches(
        &setup.config,
        &setup.revision(),
        &setup.registry(),
        &preview,
    )
    .unwrap_err();
    assert!(matches!(refusal, ApplyRefusal::Stale { .. }), "{refusal:?}");
    assert_eq!(
        platforms(&setup.registry())[0].1.as_deref(),
        Some("Game Boy")
    );
}

#[test]
fn apply_refuses_a_preview_entry_that_is_not_a_safe_match() {
    let setup = Setup::new(&[("extra", "e.dat", "Nintendo - Game Boy Advance (e-Reader)")]);
    let registry = setup.registry();
    let header = registry.entries()[0].health.current_header().unwrap();
    let forged = SafeMatch {
        source_id: "extra".into(),
        display_name: "e.dat".into(),
        platform: "Game Boy Advance",
        header_name: header.name.clone().unwrap(),
        observed: header.observed.clone(),
    };
    assert!(matches!(
        apply_safe_matches(
            &setup.config,
            &setup.revision(),
            &setup.registry(),
            &[forged]
        )
        .unwrap_err(),
        ApplyRefusal::Stale { .. }
    ));
    assert!(platforms(&setup.registry())[0].1.is_none());
}

#[test]
fn an_unsaved_check_is_used_but_never_saved_by_apply() {
    let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
    // The saved setup has never been checked by this version.
    setup.edit(|registry| registry.get_mut("gbc").unwrap().health.header = None);
    let saved = setup.registry();
    assert!(safe_matches(&saved).is_empty());
    // The page checks the catalogue but has not saved the result yet.
    let mut checked = saved.clone();
    validate_into(checked.get_mut("gbc").unwrap());
    let preview = safe_matches(&checked);
    assert_eq!(preview.len(), 1);
    apply_safe_matches(&setup.config, &setup.revision(), &checked, &preview).unwrap();
    let after = setup.registry();
    assert_eq!(
        after.entries()[0].platform.as_deref(),
        Some("Game Boy Color")
    );
    assert_eq!(
        after.entries()[0].platform_recognised_from.as_deref(),
        Some("Nintendo - Game Boy Color")
    );
    // The check itself is Save setup's to save, so Save can still mark
    // earlier results for a changed catalogue stale.
    assert_eq!(after.entries()[0].health, saved.entries()[0].health);
    // Until then the saved setup says to check it again.
    assert_eq!(group_of(&after, "gbc"), RecognitionGroup::NeedsCheck);
}

#[test]
fn a_check_of_a_different_file_is_refused() {
    let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
    let mut checked = setup.registry();
    let other = setup.path("other.dat");
    std::fs::write(&other, dat("Nintendo - Game Boy Color")).unwrap();
    let entry = checked.get_mut("gbc").unwrap();
    entry.path = other;
    validate_into(entry);
    let preview = safe_matches(&checked);
    assert!(matches!(
        apply_safe_matches(&setup.config, &setup.revision(), &checked, &preview).unwrap_err(),
        ApplyRefusal::Stale { .. }
    ));
}

#[test]
fn an_empty_preview_applies_nothing() {
    let setup = Setup::new(&[("x", "x.dat", "Epoch - Super Cassette Vision")]);
    let saved = std::fs::read(&setup.config).unwrap();
    assert!(matches!(
        apply_safe_matches(&setup.config, &setup.revision(), &setup.registry(), &[]).unwrap_err(),
        ApplyRefusal::NothingToApply
    ));
    assert_eq!(std::fs::read(&setup.config).unwrap(), saved);
}

#[test]
fn a_changed_catalogue_needs_a_new_check_and_keeps_its_applied_system() {
    let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
    let preview = safe_matches(&setup.registry());
    apply_safe_matches(
        &setup.config,
        &setup.revision(),
        &setup.registry(),
        &preview,
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    touch(&setup.path("gbc.dat"));
    let registry = setup.registry();
    let row = &recognition_rows(&registry)[0];
    assert_eq!(row.state, RecognitionState::Changed);
    // The setting is not erased, but it is no longer shown as backed by the
    // header until the catalogue is checked again.
    assert_eq!(row.assigned.as_deref(), Some("Nintendo Game Boy Color"));
    assert!(row.assigned_by_recognition);
    assert_eq!(row.group, RecognitionGroup::NeedsCheck);
}

#[test]
fn a_new_header_that_disagrees_becomes_a_conflict_and_is_not_changed() {
    let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
    let preview = safe_matches(&setup.registry());
    apply_safe_matches(
        &setup.config,
        &setup.revision(),
        &setup.registry(),
        &preview,
    )
    .unwrap();
    std::fs::write(setup.path("gbc.dat"), dat("Sega - Game Gear")).unwrap();
    setup.edit(|registry| validate_into(registry.get_mut("gbc").unwrap()));
    let registry = setup.registry();
    assert_eq!(group_of(&registry, "gbc"), RecognitionGroup::Conflict);
    assert!(safe_matches(&registry).is_empty());
    assert_eq!(platforms(&registry)[0].1.as_deref(), Some("Game Boy Color"));
}

#[test]
fn an_older_build_revalidation_cannot_pass_off_an_old_header() {
    let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
    // An older build keeps the header keys but rewrites the observation.
    setup.edit(|registry| {
        registry.get_mut("gbc").unwrap().health.observed_size_bytes = Some(1);
    });
    let registry = setup.registry();
    assert!(registry.entries()[0].health.current_header().is_none());
    assert_eq!(group_of(&registry, "gbc"), RecognitionGroup::NeedsCheck);
}

#[test]
fn folders_and_failed_checks_are_never_matches() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.dat"), dat("Nintendo - Game Boy Color")).unwrap();
    let mut folder = DatSourceEntry::new(
        "folder".into(),
        "folder".into(),
        dir.path().to_path_buf(),
        DatSourceKind::Folder,
    );
    validate_into(&mut folder);
    assert!(folder.health.header.is_none());
    let broken_path = dir.path().join("broken.dat");
    std::fs::write(&broken_path, "not a dat").unwrap();
    let mut broken = DatSourceEntry::new(
        "broken".into(),
        "broken".into(),
        broken_path,
        DatSourceKind::File,
    );
    validate_into(&mut broken);
    let mut registry = DatSourceRegistry::new();
    registry.add(folder).unwrap();
    registry.add(broken).unwrap();
    assert!(safe_matches(&registry).is_empty());
    assert_eq!(group_of(&registry, "folder"), RecognitionGroup::CannotUse);
    assert_eq!(group_of(&registry, "broken"), RecognitionGroup::NeedsCheck);
}

#[test]
fn undo_clears_only_what_the_apply_set() {
    let setup = Setup::new(&[
        ("gbc", "gbc.dat", "Nintendo - Game Boy Color"),
        ("gba", "gba.dat", "Nintendo - Game Boy Advance"),
    ]);
    let preview = safe_matches(&setup.registry());
    let applied = apply_safe_matches(
        &setup.config,
        &setup.revision(),
        &setup.registry(),
        &preview,
    )
    .unwrap();
    // The person then chooses a different system for one of them.
    setup.edit(|registry| {
        let entry = registry.get_mut("gba").unwrap();
        entry.platform = Some("Game Boy".into());
        entry.platform_recognised_from = None;
    });
    let undone = undo_apply(&setup.config, &setup.revision(), &applied.batch).unwrap();
    assert_eq!(undone.cleared, vec!["gbc".to_string()]);
    assert_eq!(undone.left_alone, vec!["gba.dat".to_string()]);
    assert_eq!(
        platforms(&setup.registry()),
        vec![
            ("gba".into(), Some("Game Boy".into())),
            ("gbc".into(), None),
        ]
    );
}

#[test]
fn unknown_settings_keys_survive_an_apply() {
    let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
    let text = std::fs::read_to_string(&setup.config).unwrap();
    std::fs::write(
        &setup.config,
        text.replacen("[[sources]]\n", "[[sources]]\nfuture_key = \"kept\"\n", 1),
    )
    .unwrap();
    let preview = safe_matches(&setup.registry());
    apply_safe_matches(
        &setup.config,
        &setup.revision(),
        &setup.registry(),
        &preview,
    )
    .unwrap();
    assert!(
        std::fs::read_to_string(&setup.config)
            .unwrap()
            .contains("future_key = \"kept\"")
    );
}

mod conditional_save {
    use super::*;
    use crate::dat::sources::config::{DatSourcesConfig, save_dat_sources_config_if_unchanged};

    #[test]
    fn a_save_from_a_stale_read_is_refused_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dat_sources.toml");
        let (config, first) = load_dat_sources_config_with_revision(&path).unwrap();
        let second = save_dat_sources_config_if_unchanged(&path, &first, &config).unwrap();
        assert_ne!(first, second);
        let written = std::fs::read(&path).unwrap();
        // A page still holding the first revision cannot overwrite.
        assert!(matches!(
            save_dat_sources_config_if_unchanged(&path, &first, &DatSourcesConfig::default()),
            Err(DatSourcesSaveError::ChangedElsewhere)
        ));
        assert_eq!(std::fs::read(&path).unwrap(), written);
        // The current revision saves.
        save_dat_sources_config_if_unchanged(&path, &second, &config).unwrap();
    }

    #[test]
    fn two_saves_from_the_same_read_cannot_both_win() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dat_sources.toml");
        save_dat_sources_config_to(&path, &DatSourcesConfig::default()).unwrap();
        let (_, revision) = load_dat_sources_config_with_revision(&path).unwrap();
        for index in 0..8 {
            std::fs::write(
                dir.path().join(format!("{index}.dat")),
                dat("Nintendo - Game Boy"),
            )
            .unwrap();
        }
        let results: Vec<bool> = (0..8)
            .map(|index| {
                let path = path.clone();
                let revision = revision.clone();
                let file = dir.path().join(format!("{index}.dat"));
                std::thread::spawn(move || {
                    let mut registry = DatSourceRegistry::new();
                    registry
                        .add(DatSourceEntry::new(
                            format!("s{index}"),
                            format!("Source {index}"),
                            file,
                            DatSourceKind::File,
                        ))
                        .unwrap();
                    save_dat_sources_config_if_unchanged(&path, &revision, &registry.to_config())
                        .is_ok()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|won| **won).count(), 1);
        let (config, _) = load_dat_sources_config_with_revision(&path).unwrap();
        assert_eq!(config.sources.unwrap_or_default().len(), 1);
    }
}

mod verification_compatibility {
    use super::*;
    use crate::dat::catalogue_selection::{
        CatalogueInventoryInputs, EvidenceValue, list_installed_catalogues,
    };

    fn platform_offered(registry: &DatSourceRegistry, root: &Path) -> EvidenceValue<String> {
        list_installed_catalogues(CatalogueInventoryInputs {
            local_registry: registry,
            managed_sources: &Default::default(),
            managed_root: root,
            limits: DatLimits::default(),
        })
        .into_iter()
        .find(|row| row.display_name == "gbc.dat")
        .unwrap()
        .platform
    }

    #[test]
    fn a_recognised_system_is_not_used_until_it_is_applied() {
        let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
        assert_eq!(
            platform_offered(&setup.registry(), setup.dir.path()),
            EvidenceValue::Unknown
        );
        let preview = safe_matches(&setup.registry());
        apply_safe_matches(
            &setup.config,
            &setup.revision(),
            &setup.registry(),
            &preview,
        )
        .unwrap();
        assert!(matches!(
            platform_offered(&setup.registry(), setup.dir.path()),
            EvidenceValue::Assigned(_)
        ));
    }

    #[test]
    fn applying_touches_only_the_settings_file() {
        let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
        let catalogue = std::fs::read(setup.path("gbc.dat")).unwrap();
        let before: Vec<_> = std::fs::read_dir(setup.dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let preview = safe_matches(&setup.registry());
        apply_safe_matches(
            &setup.config,
            &setup.revision(),
            &setup.registry(),
            &preview,
        )
        .unwrap();
        assert_eq!(std::fs::read(setup.path("gbc.dat")).unwrap(), catalogue);
        let mut after: Vec<_> = std::fs::read_dir(setup.dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        // The only new file is the settings lock; no database or anything else.
        after.retain(|name| !before.contains(name));
        assert_eq!(
            after,
            vec![std::ffi::OsString::from("dat_sources.toml.lock")]
        );
    }
}

/// Applies the one safe match, then replaces the catalogue with `header`
/// and checks it again, as the page would.
fn applied_then_replaced(header: &str) -> Setup {
    let setup = Setup::new(&[("gb", "gb.dat", "Nintendo - Game Boy")]);
    let preview = safe_matches(&setup.registry());
    assert_eq!(preview.len(), 1);
    apply_safe_matches(
        &setup.config,
        &setup.revision(),
        &setup.registry(),
        &preview,
    )
    .unwrap();
    std::fs::write(setup.path("gb.dat"), dat(header)).unwrap();
    setup.edit(|registry| validate_into(registry.get_mut("gb").unwrap()));
    setup
}

#[test]
fn an_applied_system_is_not_backed_by_extras_or_an_unusable_header() {
    for header in [
        "Nintendo - Game Boy (Private)",
        "Nintendo - Game Boy (e-Reader)",
        "Source Code - Nintendo - Game Boy",
        "Totally Unknown Maker - Imaginary Console",
        "Arcade - PC-based",
    ] {
        let setup = applied_then_replaced(header);
        let registry = setup.registry();
        let row = &recognition_rows(&registry)[0];
        assert_eq!(row.group, RecognitionGroup::Conflict, "{header}");
        assert!(row.assigned_by_recognition, "{header}");
        // Nothing is changed or erased.
        assert_eq!(
            platforms(&registry)[0].1.as_deref(),
            Some("Game Boy"),
            "{header}"
        );
        assert!(registry.entries()[0].platform_recognised_from.is_some());
    }
}

#[test]
fn an_applied_system_still_backed_by_an_ordinary_list_stays_set() {
    let setup = applied_then_replaced("Nintendo - Game Boy");
    assert_eq!(
        group_of(&setup.registry(), "gb"),
        RecognitionGroup::AlreadySet
    );
}

#[test]
fn a_manual_choice_stands_unless_the_header_names_something_else() {
    let setup = Setup::new(&[
        (
            "extras",
            "extras.dat",
            "Nintendo - Game Boy Advance (e-Reader)",
        ),
        ("ibm", "ibm.dat", "IBM - PC and Compatibles (Flux)"),
        ("ordinary", "ordinary.dat", "Nintendo - Game Boy Color"),
        ("other", "other.dat", "Sega - Game Gear"),
        (
            "source",
            "source.dat",
            "Source Code - Nintendo - Game Boy Color",
        ),
        (
            "unknown",
            "unknown.dat",
            "Totally Unknown Maker - Imaginary Console",
        ),
    ]);
    setup.edit(|registry| {
        for (id, platform) in [
            ("extras", "Game Boy Advance"),
            ("ibm", "DOS"),
            ("ordinary", "Game Boy Color"),
            ("other", "Game Boy Color"),
            ("source", "Game Boy Color"),
            ("unknown", "Game Boy Color"),
        ] {
            registry
                .get_mut(id)
                .unwrap()
                .set_platform_by_person(Some(platform.into()));
        }
    });
    let registry = setup.registry();
    for (id, expected) in [
        ("extras", RecognitionGroup::AlreadySet),
        ("ibm", RecognitionGroup::AlreadySet),
        ("ordinary", RecognitionGroup::AlreadySet),
        ("other", RecognitionGroup::Conflict),
        ("source", RecognitionGroup::Conflict),
        ("unknown", RecognitionGroup::AlreadySet),
    ] {
        assert_eq!(group_of(&registry, id), expected, "{id}");
    }
    assert!(
        recognition_rows(&registry)
            .iter()
            .all(|row| !row.assigned_by_recognition)
    );
}

mod durable_undo {
    use super::*;

    fn apply_all(setup: &Setup) -> AppliedMatches {
        let registry = setup.registry();
        let preview = safe_matches(&registry);
        assert!(!preview.is_empty());
        apply_safe_matches(&setup.config, &setup.revision(), &registry, &preview).unwrap()
    }

    fn two_lists() -> Setup {
        Setup::new(&[
            ("gbc", "gbc.dat", "Nintendo - Game Boy Color"),
            ("gba", "gba.dat", "Nintendo - Game Boy Advance"),
        ])
    }

    #[test]
    fn the_receipt_is_saved_in_the_same_write_as_the_systems() {
        let setup = two_lists();
        let before = setup.revision();
        let applied = apply_all(&setup);
        assert!(applied.batch.ends_with(before.label()), "{}", applied.batch);
        // Read back from disk, as after a restart: every system set by the
        // apply carries its receipt and the exact value written.
        for entry in setup.registry().entries() {
            let receipt = entry.recognition_receipt.as_ref().unwrap();
            assert_eq!(receipt.batch, applied.batch);
            assert_eq!(Some(receipt.platform.as_str()), entry.platform.as_deref());
        }
        let text = std::fs::read_to_string(&setup.config).unwrap();
        assert_eq!(text.matches("platform_recognised_batch").count(), 2);
    }

    #[test]
    fn undo_is_offered_and_works_after_a_restart() {
        let setup = two_lists();
        let applied = apply_all(&setup);
        // Nothing from the apply is kept: start from the file alone.
        let fresh = setup.registry();
        let last = last_undoable_apply(&fresh).unwrap();
        assert_eq!(last.batch, applied.batch);
        assert_eq!(
            last.catalogues,
            vec!["gba.dat".to_string(), "gbc.dat".to_string()]
        );
        undo_apply(&setup.config, &setup.revision(), &last.batch).unwrap();
        let after = setup.registry();
        assert!(
            platforms(&after)
                .iter()
                .all(|(_, platform)| platform.is_none())
        );
        assert!(
            after
                .entries()
                .iter()
                .all(|entry| entry.recognition_receipt.is_none()
                    && entry.platform_recognised_from.is_none())
        );
        assert_eq!(last_undoable_apply(&after), None);
    }

    #[test]
    fn repeating_undo_changes_nothing() {
        let setup = two_lists();
        let applied = apply_all(&setup);
        undo_apply(&setup.config, &setup.revision(), &applied.batch).unwrap();
        let saved = std::fs::read(&setup.config).unwrap();
        assert!(matches!(
            undo_apply(&setup.config, &setup.revision(), &applied.batch),
            Err(ApplyRefusal::NothingToApply)
        ));
        assert_eq!(std::fs::read(&setup.config).unwrap(), saved);
    }

    #[test]
    fn undo_refuses_a_stale_page_and_keeps_an_edit_made_elsewhere() {
        let setup = two_lists();
        let applied = apply_all(&setup);
        let stale = setup.revision();
        setup.edit(|registry| {
            registry.get_mut("gbc").unwrap().display_name = "Renamed elsewhere".into();
        });
        let edited = std::fs::read(&setup.config).unwrap();
        assert!(matches!(
            undo_apply(&setup.config, &stale, &applied.batch),
            Err(ApplyRefusal::Settings(
                DatSourcesSaveError::ChangedElsewhere
            ))
        ));
        assert_eq!(std::fs::read(&setup.config).unwrap(), edited);
        // After reloading, Undo is still there and keeps the other edit.
        undo_apply(&setup.config, &setup.revision(), &applied.batch).unwrap();
        let registry = setup.registry();
        assert_eq!(
            registry.get("gbc").unwrap().display_name,
            "Renamed elsewhere"
        );
        assert!(
            platforms(&registry)
                .iter()
                .all(|(_, platform)| platform.is_none())
        );
    }

    #[test]
    fn undo_never_removes_a_later_choice() {
        let setup = Setup::new(&[
            ("gbc", "gbc.dat", "Nintendo - Game Boy Color"),
            ("gba", "gba.dat", "Nintendo - Game Boy Advance"),
            ("gb", "gb.dat", "Nintendo - Game Boy"),
        ]);
        let applied = apply_all(&setup);
        setup.edit(|registry| {
            // Chosen again by hand in this build: the receipt is dropped.
            registry
                .get_mut("gba")
                .unwrap()
                .set_platform_by_person(Some("Game Boy Advance".into()));
            // Changed by a build that keeps keys it does not know: the
            // receipt is still there, but the system is no longer the one
            // the apply wrote.
            registry.get_mut("gb").unwrap().platform = Some("Game Boy Color".into());
        });
        let undone = undo_apply(&setup.config, &setup.revision(), &applied.batch).unwrap();
        assert_eq!(undone.cleared, vec!["gbc".to_string()]);
        assert_eq!(undone.left_alone, vec!["gb.dat".to_string()]);
        // Undo never invents history for what it left alone.
        let registry = setup.registry();
        assert_eq!(
            registry.get("gb").unwrap().platform_provenance(),
            PlatformProvenance::Unrecorded
        );
        assert_eq!(
            registry.get("gba").unwrap().platform_provenance(),
            PlatformProvenance::ChosenByPerson
        );
        assert_eq!(
            platforms(&setup.registry()),
            vec![
                ("gb".into(), Some("Game Boy Color".into())),
                ("gba".into(), Some("Game Boy Advance".into())),
                ("gbc".into(), None),
            ]
        );
        assert_eq!(last_undoable_apply(&setup.registry()), None);
    }

    #[test]
    fn a_damaged_receipt_is_never_used_and_the_setting_is_kept() {
        let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
        apply_all(&setup);
        let text = std::fs::read_to_string(&setup.config).unwrap();
        let damaged: String = text
            .lines()
            .filter(|line| !line.starts_with("platform_recognised_platform"))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_ne!(damaged, text);
        std::fs::write(&setup.config, damaged).unwrap();
        let registry = setup.registry();
        assert_eq!(registry.entries()[0].recognition_receipt, None);
        assert_eq!(
            registry.entries()[0].platform.as_deref(),
            Some("Game Boy Color")
        );
        assert_eq!(last_undoable_apply(&registry), None);
    }

    #[test]
    fn undo_reverses_the_latest_apply_first() {
        let setup = Setup::new(&[
            ("gbc", "gbc.dat", "Nintendo - Game Boy Color"),
            ("gba", "gba.dat", "Nintendo - Game Boy Advance"),
        ]);
        setup.edit(|registry| registry.get_mut("gba").unwrap().enabled = false);
        let first = apply_all(&setup);
        setup.edit(|registry| registry.get_mut("gba").unwrap().enabled = true);
        let second = apply_all(&setup);
        assert_ne!(first.batch, second.batch);
        let last = last_undoable_apply(&setup.registry()).unwrap();
        assert_eq!(last.batch, second.batch);
        undo_apply(&setup.config, &setup.revision(), &last.batch).unwrap();
        assert_eq!(
            platforms(&setup.registry()),
            vec![
                ("gba".into(), None),
                ("gbc".into(), Some("Game Boy Color".into()))
            ]
        );
        assert_eq!(
            last_undoable_apply(&setup.registry()).unwrap().batch,
            first.batch
        );
    }

    #[test]
    fn a_refused_apply_writes_no_receipt() {
        let setup = two_lists();
        let registry = setup.registry();
        let preview = safe_matches(&registry);
        let stale = setup.revision();
        setup.edit(|registry| registry.get_mut("gbc").unwrap().display_name = "x".into());
        let saved = std::fs::read(&setup.config).unwrap();
        assert!(apply_safe_matches(&setup.config, &stale, &registry, &preview).is_err());
        assert_eq!(std::fs::read(&setup.config).unwrap(), saved);
        assert_eq!(last_undoable_apply(&setup.registry()), None);
    }
}

mod provenance {
    use super::*;
    use crate::dat::catalogue_selection::{CatalogueInventoryInputs, list_installed_catalogues};

    fn origin_of(setup: &Setup, id: &str) -> PlatformProvenance {
        setup.registry().get(id).unwrap().platform_provenance()
    }

    fn summary_origin(setup: &Setup, name: &str) -> PlatformProvenance {
        list_installed_catalogues(CatalogueInventoryInputs {
            local_registry: &setup.registry(),
            managed_sources: &Default::default(),
            managed_root: setup.dir.path(),
            limits: DatLimits::default(),
        })
        .into_iter()
        .find(|row| row.display_name == name)
        .unwrap()
        .platform_origin
    }

    #[test]
    fn who_set_a_system_is_saved_and_survives_a_reload_and_a_new_check() {
        let setup = Setup::new(&[
            ("gbc", "gbc.dat", "Nintendo - Game Boy Color"),
            ("gba", "gba.dat", "Nintendo - Game Boy Advance (e-Reader)"),
        ]);
        assert_eq!(origin_of(&setup, "gbc"), PlatformProvenance::NotSet);
        setup.edit(|registry| {
            registry
                .get_mut("gba")
                .unwrap()
                .set_platform_by_person(Some("Game Boy Advance".into()));
        });
        let registry = setup.registry();
        apply_safe_matches(
            &setup.config,
            &setup.revision(),
            &registry,
            &safe_matches(&registry),
        )
        .unwrap();
        // Read back from disk (as after a restart or Reload setup) and again
        // after both catalogues are checked once more.
        for _ in 0..2 {
            assert_eq!(origin_of(&setup, "gba"), PlatformProvenance::ChosenByPerson);
            assert_eq!(
                origin_of(&setup, "gbc"),
                PlatformProvenance::AppliedFromRecognition
            );
            assert_eq!(
                summary_origin(&setup, "gba.dat"),
                PlatformProvenance::ChosenByPerson
            );
            assert_eq!(
                summary_origin(&setup, "gbc.dat"),
                PlatformProvenance::AppliedFromRecognition
            );
            setup.edit(|registry| {
                validate_into(registry.get_mut("gba").unwrap());
                validate_into(registry.get_mut("gbc").unwrap());
            });
        }
        let text = std::fs::read_to_string(&setup.config).unwrap();
        assert_eq!(text.matches("platform_set_by = \"person\"").count(), 1);
    }

    #[test]
    fn undo_clears_provenance_and_never_undoes_a_later_hand_choice() {
        let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
        let registry = setup.registry();
        let applied = apply_safe_matches(
            &setup.config,
            &setup.revision(),
            &registry,
            &safe_matches(&registry),
        )
        .unwrap();
        undo_apply(&setup.config, &setup.revision(), &applied.batch).unwrap();
        assert_eq!(origin_of(&setup, "gbc"), PlatformProvenance::NotSet);
        assert_eq!(
            summary_origin(&setup, "gbc.dat"),
            PlatformProvenance::NotSet
        );

        let registry = setup.registry();
        let second = apply_safe_matches(
            &setup.config,
            &setup.revision(),
            &registry,
            &safe_matches(&registry),
        )
        .unwrap();
        setup.edit(|registry| {
            registry
                .get_mut("gbc")
                .unwrap()
                .set_platform_by_person(Some("Game Boy Color".into()));
        });
        assert_eq!(origin_of(&setup, "gbc"), PlatformProvenance::ChosenByPerson);
        assert_eq!(last_undoable_apply(&setup.registry()), None);
        // Even asked directly, Undo of that apply leaves the choice alone.
        let batch = second.batch.clone();
        assert!(matches!(
            undo_apply(&setup.config, &setup.revision(), &batch),
            Err(ApplyRefusal::NothingToApply)
        ));
        assert_eq!(origin_of(&setup, "gbc"), PlatformProvenance::ChosenByPerson);
    }

    #[test]
    fn an_older_assignment_is_unrecorded_never_guessed() {
        let setup = Setup::new(&[
            (
                "ereader",
                "ereader.dat",
                "Nintendo - Game Boy Advance (e-Reader)",
            ),
            ("gbc", "gbc.dat", "Nintendo - Game Boy Color"),
        ]);
        // Written as an older build would: a system and nothing else.
        setup.edit(|registry| {
            registry.get_mut("ereader").unwrap().platform = Some("Game Boy Advance".into());
            registry.get_mut("gbc").unwrap().platform = Some("Game Boy Color".into());
        });
        assert_eq!(origin_of(&setup, "ereader"), PlatformProvenance::Unrecorded);
        assert_eq!(
            summary_origin(&setup, "gbc.dat"),
            PlatformProvenance::Unrecorded
        );
        let registry = setup.registry();
        // Extras never count as backing a system nobody recorded choosing.
        assert_eq!(group_of(&registry, "ereader"), RecognitionGroup::Conflict);
        assert_eq!(group_of(&registry, "gbc"), RecognitionGroup::AlreadySet);
        // It is not a recognised apply, so there is nothing to undo.
        assert_eq!(last_undoable_apply(&registry), None);
        assert!(safe_matches(&registry).is_empty());
    }

    #[test]
    fn a_system_changed_by_a_build_that_does_not_record_provenance_is_unrecorded() {
        let setup = Setup::new(&[("gb", "gb.dat", "Nintendo - Game Boy")]);
        let registry = setup.registry();
        apply_safe_matches(
            &setup.config,
            &setup.revision(),
            &registry,
            &safe_matches(&registry),
        )
        .unwrap();
        setup.edit(|registry| {
            registry.get_mut("gb").unwrap().platform = Some("Game Boy Color".into());
        });
        assert_eq!(origin_of(&setup, "gb"), PlatformProvenance::Unrecorded);
    }
}

#[test]
fn an_unrecorded_system_needs_a_check_once_its_catalogue_changes() {
    let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
    setup.edit(|registry| {
        registry.get_mut("gbc").unwrap().platform = Some("Game Boy Color".into());
    });
    assert_eq!(
        group_of(&setup.registry(), "gbc"),
        RecognitionGroup::AlreadySet
    );
    std::thread::sleep(std::time::Duration::from_millis(20));
    touch(&setup.path("gbc.dat"));
    assert_eq!(
        group_of(&setup.registry(), "gbc"),
        RecognitionGroup::NeedsCheck
    );
    // A person's own choice is left as chosen.
    setup.edit(|registry| {
        registry
            .get_mut("gbc")
            .unwrap()
            .set_platform_by_person(Some("Game Boy Color".into()));
    });
    assert_eq!(
        group_of(&setup.registry(), "gbc"),
        RecognitionGroup::AlreadySet
    );
}

mod non_redump {
    use super::*;

    const DREAMCAST: &str = "Non-Redump - Sega - Dreamcast";

    fn setup() -> Setup {
        Setup::new(&[
            ("nr", "nr.dat", DREAMCAST),
            ("gb", "gb.dat", "Nintendo - Game Boy"),
            ("audio", "audio.dat", "Non-Redump - Audio CD"),
        ])
    }

    #[test]
    fn is_never_a_safe_match_and_shows_what_it_is() {
        let setup = setup();
        let registry = setup.registry();
        let safe: Vec<_> = safe_matches(&registry)
            .into_iter()
            .map(|item| item.source_id)
            .collect();
        assert_eq!(safe, ["gb"]);
        let row = recognition_rows(&registry)
            .into_iter()
            .find(|row| row.source_id == "nr")
            .unwrap();
        assert_eq!(row.group, RecognitionGroup::NeedsReview);
        // The person can see exactly which catalogue it is.
        assert_eq!(row.header_name.as_deref(), Some(DREAMCAST));
        assert_eq!(row.path, setup.path("nr.dat"));
        assert_eq!(row.origin, PlatformProvenance::NotSet);
        assert_eq!(group_of(&registry, "audio"), RecognitionGroup::CannotUse);
    }

    #[test]
    fn apply_all_never_sets_it() {
        let setup = setup();
        let preview = safe_matches(&setup.registry());
        apply_safe_matches(
            &setup.config,
            &setup.revision(),
            &setup.registry(),
            &preview,
        )
        .unwrap();
        let registry = setup.registry();
        assert_eq!(registry.get("nr").unwrap().platform, None);
        assert_eq!(group_of(&registry, "nr"), RecognitionGroup::NeedsReview);

        // A forged preview entry for it is refused and writes nothing.
        let header = registry.get("nr").unwrap().health.current_header().unwrap();
        let forged = SafeMatch {
            source_id: "nr".into(),
            display_name: "nr.dat".into(),
            platform: "Dreamcast",
            header_name: header.name.clone().unwrap(),
            observed: header.observed.clone(),
        };
        let before = std::fs::read(&setup.config).unwrap();
        assert!(matches!(
            apply_safe_matches(&setup.config, &setup.revision(), &registry, &[forged]),
            Err(ApplyRefusal::Stale { .. })
        ));
        assert_eq!(std::fs::read(&setup.config).unwrap(), before);
    }

    #[test]
    fn a_person_may_choose_it_and_it_stays_their_choice() {
        let setup = setup();
        setup.edit(|registry| {
            registry
                .get_mut("nr")
                .unwrap()
                .set_platform_by_person(Some("Dreamcast".into()));
        });
        let registry = setup.registry();
        let row = recognition_rows(&registry)
            .into_iter()
            .find(|row| row.source_id == "nr")
            .unwrap();
        assert_eq!(row.group, RecognitionGroup::AlreadySet);
        assert_eq!(row.origin, PlatformProvenance::ChosenByPerson);
        assert!(!row.assigned_by_recognition);
        // The choice is not an Undo-able apply.
        assert_eq!(last_undoable_apply(&registry), None);
    }

    #[test]
    fn a_system_nobody_chose_is_not_backed_by_it() {
        // Applied automatically to an ordinary list later replaced by
        // Non-Redump discs for the same system.
        let setup = applied_then_replaced("Non-Redump - Nintendo - Game Boy");
        assert_eq!(
            group_of(&setup.registry(), "gb"),
            RecognitionGroup::Conflict
        );
        // Saved with no record of who set it.
        let setup = Setup::new(&[("nr", "nr.dat", DREAMCAST)]);
        setup.edit(|registry| {
            registry.get_mut("nr").unwrap().platform = Some("Dreamcast".into());
        });
        let registry = setup.registry();
        assert_eq!(
            registry.get("nr").unwrap().platform_provenance(),
            PlatformProvenance::Unrecorded
        );
        assert_eq!(group_of(&registry, "nr"), RecognitionGroup::Conflict);
    }
}

/// A TOSEC release pack, registered, checked and given its systems in one
/// bulk step, exactly as the DAT page does after an import.
mod tosec_release_pack_bulk {
    use super::*;
    use crate::dat::tosec_release_pack::{apply_selection_to_registry, inventory_release_pack};

    fn tosec_dat(header: &str) -> String {
        format!(
            r#"<?xml version="1.0"?>
<datafile>
  <header>
    <name>{header}</name>
    <description>{header} (TOSEC-v2025-01-15_CM)</description>
    <version>2025-01-15</version>
    <author>TOSEC</author>
    <homepage>TOSEC</homepage>
    <url>https://www.tosecdev.org/</url>
  </header>
  <game name="Example (1985)(Maker)">
    <rom name="Example (1985)(Maker).bin" size="4" crc="0c7e7fd8" md5="098f6bcd4621d373cade4e832627b4f6" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"/>
  </game>
</datafile>
"#
        )
    }

    /// Header text as written in the file (XML-escaped) and as it reads.
    const SPORTS: (&str, &str) = (
        "Commodore C64 - Games - Sports - [D64]",
        "Commodore C64 - Games - Sports - [D64]",
    );
    const SHOOT: (&str, &str) = (
        "Commodore C64 - Games - Shoot&apos;em Up - [D64]",
        "Commodore C64 - Games - Shoot'em Up - [D64]",
    );
    const PLAIN: (&str, &str) = (
        "Commodore C64 - Games - [T64]",
        "Commodore C64 - Games - [T64]",
    );
    const BOULDER: (&str, &str) = (
        "Commodore C64 - Games - Boulder Dash - [D64]",
        "Commodore C64 - Games - Boulder Dash - [D64]",
    );
    const RACING: (&str, &str) = (
        "Commodore C64 - Games - Racing - [D64]",
        "Commodore C64 - Games - Racing - [D64]",
    );
    const TRS80: (&str, &str) = (
        "Tandy Radio Shack TRS-80 Model 4 - Games - Arcade",
        "Tandy Radio Shack TRS-80 Model 4 - Games - Arcade",
    );

    struct Pack {
        _dir: tempfile::TempDir,
        config: PathBuf,
    }

    impl Pack {
        /// Registers every DAT of a synthetic pack (nothing enabled until
        /// selected, as on the DAT page), then checks each catalogue once and
        /// saves, which is what "Check catalogues" then "Save setup" do.
        fn registered_and_checked() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("TOSEC - DAT Pack (TOSEC-v2025-01-15)");
            std::fs::create_dir_all(&root).unwrap();
            for (written, read) in [SPORTS, SHOOT, PLAIN, BOULDER, RACING, TRS80] {
                let file = format!("{} (TOSEC-v2025-01-15_CM).dat", read.replace('\'', ""));
                std::fs::write(root.join(file), tosec_dat(written)).unwrap();
            }
            let inventory = inventory_release_pack(&root).unwrap();
            let mut pack = crate::dat::tosec_release_pack::PersistedTosecPack {
                pack_id: inventory.pack_id.clone(),
                root_path: inventory.pack_root.clone(),
                imported_unix_seconds: 1_700_000_000,
                selections: Default::default(),
                ticked_dats: Default::default(),
                away_dats: Default::default(),
                news: Vec::new(),
                dats: inventory.dats.clone(),
            };
            pack.selections = pack.dats.iter().map(|dat| dat.selection_key()).collect();
            let config = dir.path().join("dat_sources.toml");
            let outcome = apply_selection_to_registry(&pack, &config, 42).unwrap();
            assert_eq!(outcome.registered.len(), 6, "{outcome:?}");
            let mut registry =
                DatSourceRegistry::from_config(&load_dat_sources_config_from(&config).unwrap()).0;
            assert!(
                registry
                    .entries()
                    .iter()
                    .all(|entry| entry.platform.is_none())
            );
            let ids: Vec<String> = registry.entries().iter().map(|e| e.id.clone()).collect();
            for id in ids {
                validate_into(registry.get_mut(&id).unwrap());
            }
            save_dat_sources_config_to(&config, &registry.to_config()).unwrap();
            Self { _dir: dir, config }
        }

        fn registry(&self) -> DatSourceRegistry {
            DatSourceRegistry::from_config(&load_dat_sources_config_from(&self.config).unwrap()).0
        }

        fn revision(&self) -> DatSourcesRevision {
            load_dat_sources_config_with_revision(&self.config)
                .unwrap()
                .1
        }

        fn id(&self, header: (&str, &str)) -> String {
            self.registry()
                .entries()
                .iter()
                .find(|entry| {
                    entry
                        .display_name
                        .starts_with(header.1.replace('\'', "").as_str())
                })
                .unwrap_or_else(|| panic!("{} not registered", header.1))
                .id
                .clone()
        }

        fn platform(&self, header: (&str, &str)) -> Option<String> {
            self.registry()
                .get(&self.id(header))
                .unwrap()
                .platform
                .clone()
        }

        fn edit(&self, change: impl FnOnce(&mut DatSourceRegistry)) {
            let mut registry = self.registry();
            change(&mut registry);
            save_dat_sources_config_to(&self.config, &registry.to_config()).unwrap();
        }
    }

    #[test]
    fn genre_split_game_lists_become_safe_matches_and_nothing_else_does() {
        let pack = Pack::registered_and_checked();
        let registry = pack.registry();
        let mut safe: Vec<(String, &str)> = safe_matches(&registry)
            .into_iter()
            .map(|item| (item.header_name, item.platform))
            .collect();
        safe.sort();
        assert_eq!(
            safe,
            vec![
                (RACING.1.to_string(), "Commodore 64"),
                (SHOOT.1.to_string(), "Commodore 64"),
                (SPORTS.1.to_string(), "Commodore 64"),
                (PLAIN.1.to_string(), "Commodore 64"),
            ]
        );
        assert_eq!(
            group_of(&registry, &pack.id(BOULDER)),
            RecognitionGroup::Extras
        );
        assert_eq!(
            group_of(&registry, &pack.id(TRS80)),
            RecognitionGroup::CannotUse
        );
    }

    #[test]
    fn one_bulk_apply_sets_them_all_never_overwrites_a_choice_and_undo_reverses_it() {
        let pack = Pack::registered_and_checked();
        // The person already chose systems by hand: one agrees with the
        // header, one is a different machine. Neither may be changed.
        let (agrees, differs) = (pack.id(SPORTS), pack.id(RACING));
        pack.edit(|registry| {
            registry
                .get_mut(&agrees)
                .unwrap()
                .set_platform_by_person(Some("Commodore 64".into()));
            registry
                .get_mut(&differs)
                .unwrap()
                .set_platform_by_person(Some("Commodore 128".into()));
        });
        let registry = pack.registry();
        assert_eq!(group_of(&registry, &agrees), RecognitionGroup::AlreadySet);
        assert_eq!(group_of(&registry, &differs), RecognitionGroup::Conflict);
        let preview = safe_matches(&registry);
        assert_eq!(preview.len(), 2, "{preview:?}");
        let applied =
            apply_safe_matches(&pack.config, &pack.revision(), &registry, &preview).unwrap();

        assert_eq!(pack.platform(PLAIN).as_deref(), Some("Commodore 64"));
        assert_eq!(pack.platform(SHOOT).as_deref(), Some("Commodore 64"));
        assert_eq!(pack.platform(SPORTS).as_deref(), Some("Commodore 64"));
        assert_eq!(pack.platform(RACING).as_deref(), Some("Commodore 128"));
        assert_eq!(pack.platform(BOULDER), None);
        assert_eq!(pack.platform(TRS80), None);
        for header in [SPORTS, RACING] {
            assert_eq!(
                pack.registry()
                    .get(&pack.id(header))
                    .unwrap()
                    .platform_provenance(),
                PlatformProvenance::ChosenByPerson
            );
        }

        let undo = last_undoable_apply(&pack.registry()).unwrap();
        assert_eq!(undo.batch, applied.batch);
        undo_apply(&pack.config, &pack.revision(), &undo.batch).unwrap();
        assert_eq!(pack.platform(PLAIN), None);
        assert_eq!(pack.platform(SHOOT), None);
        assert_eq!(pack.platform(SPORTS).as_deref(), Some("Commodore 64"));
        assert_eq!(pack.platform(RACING).as_deref(), Some("Commodore 128"));
    }
}

#[test]
fn automatic_matches_set_the_certain_systems_only_and_settle() {
    let setup = Setup::new(&[
        ("gbc", "gbc.dat", "Nintendo - Game Boy Color"),
        ("extra", "e.dat", "Nintendo - Game Boy Advance (e-Reader)"),
        ("off", "off.dat", "Nintendo - Game Boy"),
        ("mine", "mine.dat", "Sega - Game Gear"),
    ]);
    setup.edit(|registry| {
        registry.get_mut("off").unwrap().enabled = false;
        registry
            .get_mut("mine")
            .unwrap()
            .set_platform_by_person(Some("MasterSystem".into()));
    });
    // Switched off while the files were being looked at.
    let before = std::fs::read(&setup.config).unwrap();
    assert!(
        apply_automatic_matches(&setup.config, &|| false)
            .unwrap()
            .is_none()
    );
    assert_eq!(std::fs::read(&setup.config).unwrap(), before);
    let applied = apply_automatic_matches(&setup.config, &|| true)
        .unwrap()
        .unwrap();
    assert_eq!(applied.applied.len(), 1);
    let after = setup.registry();
    assert_eq!(
        platforms(&after),
        vec![
            ("extra".into(), None),
            ("gbc".into(), Some("Game Boy Color".into())),
            ("mine".into(), Some("MasterSystem".into())),
            ("off".into(), None),
        ]
    );
    assert_eq!(
        after.get("gbc").unwrap().platform_provenance(),
        PlatformProvenance::AppliedFromRecognition
    );
    // Nothing left to set: a second run writes nothing.
    let saved = std::fs::read(&setup.config).unwrap();
    assert!(
        apply_automatic_matches(&setup.config, &|| true)
            .unwrap()
            .is_none()
    );
    assert_eq!(std::fs::read(&setup.config).unwrap(), saved);
}

#[test]
fn an_undone_automatic_system_is_never_set_by_itself_again() {
    let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
    apply_automatic_matches(&setup.config, &|| true)
        .unwrap()
        .unwrap();
    // As after a restart: everything is read back from the settings.
    let last = last_undoable_apply(&setup.registry()).unwrap();
    undo_apply(&setup.config, &setup.revision(), &last.batch).unwrap();
    assert_eq!(platforms(&setup.registry())[0].1, None);
    assert!(
        apply_automatic_matches(&setup.config, &|| true)
            .unwrap()
            .is_none()
    );
    assert_eq!(platforms(&setup.registry())[0].1, None);
    // The person can still apply it themselves, which takes the "no" back.
    let preview = safe_matches(&setup.registry());
    assert_eq!(preview.len(), 1);
    apply_safe_matches(
        &setup.config,
        &setup.revision(),
        &setup.registry(),
        &preview,
    )
    .unwrap();
    assert!(
        !setup
            .registry()
            .get("gbc")
            .unwrap()
            .automatic_system_declined
    );
}

#[test]
fn a_system_the_person_cleared_is_not_set_by_itself() {
    let setup = Setup::new(&[
        ("cleared", "c.dat", "Nintendo - Game Boy Color"),
        ("never", "n.dat", "Nintendo - Game Boy Advance"),
    ]);
    setup.edit(|registry| {
        let cleared = registry.get_mut("cleared").unwrap();
        cleared.set_platform_by_person(Some("Game Boy Color".into()));
        cleared.set_platform_by_person(None);
        // Clearing what was never set is no decision.
        registry
            .get_mut("never")
            .unwrap()
            .set_platform_by_person(None);
    });
    apply_automatic_matches(&setup.config, &|| true)
        .unwrap()
        .unwrap();
    assert_eq!(
        platforms(&setup.registry()),
        vec![
            ("cleared".into(), None),
            ("never".into(), Some("Game Boy Advance".into())),
        ]
    );
}

/// One catalogue that proved itself on a game: only its own system, only as
/// EmuWiz's finding, and never against what the person did.
#[test]
fn a_catalogue_that_verified_a_game_gets_its_system_unless_the_person_decided() {
    let setup = Setup::new(&[
        ("gbc", "gbc.dat", "Nintendo - Game Boy Color"),
        ("gba", "gba.dat", "Nintendo - Game Boy Advance"),
        ("cleared", "c.dat", "Nintendo - Game Boy Color"),
        ("mine", "mine.dat", "Nintendo - Game Boy Color"),
    ]);
    setup.edit(|registry| {
        let cleared = registry.get_mut("cleared").unwrap();
        cleared.set_platform_by_person(Some("Game Boy Color".into()));
        cleared.set_platform_by_person(None);
        registry
            .get_mut("mine")
            .unwrap()
            .set_platform_by_person(Some("Game Boy".into()));
    });
    let known = setup.registry();
    let saved = std::fs::read(&setup.config).unwrap();
    for (id, platform) in [
        ("cleared", "Game Boy Color"),
        ("mine", "Game Boy Color"),
        ("gba", "Game Boy Color"),
        ("gone", "Game Boy Color"),
    ] {
        let set = apply_automatic_match_for(&setup.config, id, platform).unwrap();
        assert!(set.is_none(), "{id}");
    }
    assert_eq!(std::fs::read(&setup.config).unwrap(), saved);

    let change = apply_automatic_match_for(&setup.config, "gbc", "Game Boy Color")
        .unwrap()
        .unwrap();
    let after = setup.registry();
    let entry = after.get("gbc").unwrap();
    assert_eq!(entry.platform.as_deref(), Some("Game Boy Color"));
    assert_eq!(
        entry.platform_provenance(),
        PlatformProvenance::AppliedFromRecognition
    );
    assert!(last_undoable_apply(&after).is_some(), "it can be undone");
    assert_eq!(after.get("gba").unwrap().platform, None);

    // A page with the list open takes it up, except where the person chose.
    let mut page = known.clone();
    page.take_up(&change);
    assert_eq!(page.get("gbc"), Some(entry));
    let mut edited = known;
    edited
        .get_mut("gbc")
        .unwrap()
        .set_platform_by_person(Some("Game Boy".into()));
    edited.take_up(&change);
    assert_eq!(
        edited.get("gbc").unwrap().platform.as_deref(),
        Some("Game Boy")
    );
}

#[test]
fn a_catalogue_changed_since_its_check_is_not_set_by_itself() {
    let setup = Setup::new(&[("gbc", "gbc.dat", "Nintendo - Game Boy Color")]);
    std::thread::sleep(std::time::Duration::from_millis(20));
    touch(&setup.path("gbc.dat"));
    let saved = std::fs::read(&setup.config).unwrap();
    assert!(
        apply_automatic_matches(&setup.config, &|| true)
            .unwrap()
            .is_none()
    );
    assert_eq!(std::fs::read(&setup.config).unwrap(), saved);
}

/// The game check refuses a list with no MD5 or SHA-1 for a game file, so the
/// page must not call it in use.
#[test]
fn a_list_without_comparable_checksums_is_not_in_use() {
    let dir = tempfile::tempdir().unwrap();
    for (rom, in_use) in [
        (
            r#"name="g.gb" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3""#,
            true,
        ),
        (r#"name="g.gb" crc="0c7e7fd8""#, false),
        (
            r#"name="g" sha1="a94a8fe5ccb19ba61c4c0873d391e987982fbbd3""#,
            false,
        ),
    ] {
        let path = dir.path().join("gb.dat");
        std::fs::write(
            &path,
            format!(
                "<datafile><header><name>Nintendo - Game Boy</name><version>1</version></header>\
                 <game name=\"G\"><rom size=\"4\" {rom}/></game></datafile>"
            ),
        )
        .unwrap();
        let mut entry =
            DatSourceEntry::new("gb".into(), "gb".into(), path.clone(), DatSourceKind::File);
        entry.set_platform_by_person(Some("Game Boy".into()));
        let (report, _) = crate::dat::sources::validate_dat_source(
            &entry,
            crate::dat::limits::DatLimits::default(),
        );
        entry.health = report.to_health(&path, DatSourceKind::File);
        let mut registry = DatSourceRegistry::new();
        registry.add(entry).unwrap();
        // The answer is kept with the settings.
        let (registry, _) = DatSourceRegistry::from_config(&registry.to_config());
        let expected = if in_use {
            CatalogueUse::InUse
        } else {
            CatalogueUse::NoChecksums
        };
        assert_eq!(
            recognition_rows(&registry)[0].catalogue_use(),
            expected,
            "{rom}"
        );
    }
}

mod refiling {
    use super::*;

    /// What an older build left: the header is the one the system was applied
    /// from, but its mapping then gave another system (Game Boy).
    fn filed_by_an_older_reading() -> Setup {
        let setup = Setup::new(&[("gb", "gb.dat", "Nintendo - Game Boy Color")]);
        setup.edit(|registry| {
            let entry = registry.get_mut("gb").unwrap();
            entry.platform = Some("Game Boy".into());
            entry.platform_recognised_from = Some("Nintendo - Game Boy Color".into());
        });
        setup
    }

    #[test]
    fn a_system_set_from_an_older_reading_is_filed_again_when_the_header_names_another() {
        // Filed under Game Boy by EmuWiz; the header now says Game Boy Color
        // for certain (an older version filed Apple IIGS lists under Apple II).
        let setup = filed_by_an_older_reading();
        let registry = setup.registry();
        assert_eq!(group_of(&registry, "gb"), RecognitionGroup::Conflict);
        let preview = safe_matches(&registry);
        assert_eq!(preview.len(), 1, "{preview:?}");
        assert_eq!(preview[0].platform, "Game Boy Color");
        apply_safe_matches(&setup.config, &setup.revision(), &registry, &preview).unwrap();
        let registry = setup.registry();
        assert_eq!(platforms(&registry)[0].1.as_deref(), Some("Game Boy Color"));
        assert_eq!(group_of(&registry, "gb"), RecognitionGroup::AlreadySet);
        // Undo is offered for it, like any other apply.
        assert!(last_undoable_apply(&registry).is_some());
    }

    #[test]
    fn a_system_a_person_chose_is_never_filed_again() {
        let setup = Setup::new(&[("gb", "gb.dat", "Nintendo - Game Boy Color")]);
        setup.edit(|registry| {
            let entry = registry.get_mut("gb").unwrap();
            entry.platform = Some("Game Boy".into());
            entry.platform_chosen_by_person = true;
        });
        let registry = setup.registry();
        assert_eq!(group_of(&registry, "gb"), RecognitionGroup::Conflict);
        assert!(safe_matches(&registry).is_empty());
    }

    #[test]
    fn a_system_saved_without_a_record_of_who_set_it_is_not_filed_again() {
        let setup = Setup::new(&[("gb", "gb.dat", "Nintendo - Game Boy Color")]);
        setup.edit(|registry| {
            registry.get_mut("gb").unwrap().platform = Some("Game Boy".into());
        });
        assert!(safe_matches(&setup.registry()).is_empty());
    }

    #[test]
    fn a_persons_undo_of_a_refile_is_not_applied_again_at_the_next_start() {
        let setup = filed_by_an_older_reading();
        let registry = setup.registry();
        let preview = safe_matches(&registry);
        apply_safe_matches(&setup.config, &setup.revision(), &registry, &preview).unwrap();
        let batch = last_undoable_apply(&setup.registry()).unwrap().batch;
        undo_apply(&setup.config, &setup.revision(), &batch).unwrap();
        assert_eq!(platforms(&setup.registry())[0].1, None);
        // The start-up apply leaves it alone: the person's Undo sticks.
        assert!(
            apply_automatic_matches(&setup.config, &|| true)
                .unwrap()
                .is_none()
        );
        assert_eq!(platforms(&setup.registry())[0].1, None);
    }
}

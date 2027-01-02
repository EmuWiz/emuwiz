//! The catalogue recognition journey on the Check My Games page, on
//! disposable settings and catalogue files only.
use super::*;
use archivefs_core::dat::sources::recognition::RecognitionGroup;
use archivefs_core::dat::sources::{
    DatSourceEntry, DatSourceKind, load_dat_sources_config_from, save_dat_sources_config_to,
};

fn dat(header: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?><datafile><header><name>{header}</name><version>1</version></header>\
         <game name=\"G\"><rom name=\"g.bin\" size=\"3\" sha1=\"a9993e364706816aba3e25717850c26c9cd0d89d\"/></game></datafile>"
    )
}

/// Registers catalogues that have never been checked, as an older version
/// left them, and returns the settings path.
fn setup(root: &Path, catalogues: &[(&str, &str)]) -> PathBuf {
    let mut registry = DatSourceRegistry::new();
    for (id, header) in catalogues {
        let path = root.join(format!("{id}.dat"));
        std::fs::write(&path, dat(header)).unwrap();
        registry
            .add(DatSourceEntry::new(
                id.to_string(),
                format!("No-Intro: {header}"),
                path,
                DatSourceKind::File,
            ))
            .unwrap();
    }
    let config = root.join("dat_sources.toml");
    save_dat_sources_config_to(&config, &registry.to_config()).unwrap();
    config
}

fn saved_platforms(config: &Path) -> Vec<(String, Option<String>, bool)> {
    let (registry, _) =
        DatSourceRegistry::from_config(&load_dat_sources_config_from(config).unwrap());
    registry
        .entries()
        .iter()
        .map(|entry| (entry.id.clone(), entry.platform.clone(), entry.enabled))
        .collect()
}

fn edit_elsewhere(config: &Path) {
    let (mut registry, _) =
        DatSourceRegistry::from_config(&load_dat_sources_config_from(config).unwrap());
    let id = registry.entries()[0].id.clone();
    registry.get_mut(&id).unwrap().display_name = "Renamed in another window".into();
    save_dat_sources_config_to(config, &registry.to_config()).unwrap();
}

const CATALOGUES: &[(&str, &str)] = &[
    ("src-165", "Nintendo - Game Boy Color"),
    ("src-170", "Nintendo - Game Boy Advance (e-Reader)"),
    ("src-901", "Source Code - Nintendo - Game Boy Color"),
];

#[test]
fn opening_the_page_checks_nothing_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), CATALOGUES);
    let before = std::fs::read(&config).unwrap();
    let mut state = page(dir.path());
    let text = render(&state.view(), &mut DatSourcesPageUi::default()).join("\n");
    assert!(!state.is_busy(), "opening must not start a check");
    state.poll();
    assert!(
        text.contains("3 catalogues haven\u{2019}t had their system checked yet"),
        "{text}"
    );
    assert!(text.contains("Check catalogues and find systems"), "{text}");
    assert!(!text.contains("Apply all safe matches"), "{text}");
    assert_eq!(std::fs::read(&config).unwrap(), before);
    assert!(
        state
            .draft
            .entries()
            .iter()
            .all(|entry| entry.health.header.is_none() && entry.platform.is_none())
    );
}

#[test]
fn checking_then_applying_sets_only_the_safe_match_and_undo_reverts_it() {
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), CATALOGUES);
    let mut state = page(dir.path());
    let mut ui = DatSourcesPageUi::default();

    let action = click(&state.view(), &mut ui, "Check catalogues and find systems");
    assert_eq!(action, DatSourcesPageAction::ValidateAll);
    state.apply(action);
    finish(&mut state);
    // Checking alone changes no setting.
    assert!(
        saved_platforms(&config)
            .iter()
            .all(|(_, platform, _)| platform.is_none())
    );

    let view = state.view();
    let text = render(&view, &mut ui).join("\n");
    assert!(
        text.contains("1 ordinary game list is ready to set"),
        "{text}"
    );
    assert!(
        text.contains("1 catalogue has extras for a system"),
        "{text}"
    );
    assert!(
        text.contains("1 catalogue can\u{2019}t be used to check single games"),
        "{text}"
    );
    assert!(
        text.contains("Checked your catalogues. 1 can be set automatically"),
        "{text}"
    );
    // The check leads straight to the preview: no separate hidden step.
    assert!(text.contains("These systems will be set"), "{text}");
    // Plain English: no internal source IDs.
    assert!(
        !text.contains("src-165") && !text.contains("src-170"),
        "{text}"
    );

    let text = render(&view, &mut ui).join("\n");
    assert!(
        text.contains("No-Intro: Nintendo - Game Boy Color \u{2192} Nintendo Game Boy Color"),
        "{text}"
    );
    assert!(
        !text.contains("e-Reader) \u{2192}"),
        "extras are never previewed: {text}"
    );
    let action = click(&view, &mut ui, "Apply all safe matches (1)");
    assert!(matches!(
        &action,
        DatSourcesPageAction::ApplyRecognisedSystems { preview } if preview.len() == 1
    ));
    state.apply(action);
    assert_eq!(
        saved_platforms(&config),
        vec![
            ("src-165".into(), Some("Game Boy Color".into()), true),
            ("src-170".into(), None, true),
            ("src-901".into(), None, true),
        ]
    );
    let text = render(&state.view(), &mut ui).join("\n");
    assert!(text.contains("Set the system for 1 catalogue."), "{text}");
    assert!(
        text.contains("1 catalogue already has its system"),
        "{text}"
    );

    let action = click(&state.view(), &mut ui, "Undo");
    assert_eq!(action, DatSourcesPageAction::UndoRecognisedSystems);
    state.apply(action);
    assert!(
        saved_platforms(&config)
            .iter()
            .all(|(_, platform, _)| platform.is_none())
    );
}

#[test]
fn apply_is_refused_when_the_settings_changed_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), CATALOGUES);
    let mut state = page(dir.path());
    state.apply(DatSourcesPageAction::ValidateAll);
    finish(&mut state);
    edit_elsewhere(&config);
    let after_edit = std::fs::read(&config).unwrap();
    let preview = state.view().recognition.safe;
    assert_eq!(preview.len(), 1);
    state.apply(DatSourcesPageAction::ApplyRecognisedSystems { preview });
    let message = state.view().recognition.message.unwrap().unwrap_err();
    assert!(message.contains("changed somewhere else"), "{message}");
    assert_eq!(std::fs::read(&config).unwrap(), after_edit);
    // Reload shows the other window's edit; checking again then applies.
    state.apply(DatSourcesPageAction::ReloadSetup);
    assert_eq!(
        state.saved.entries()[0].display_name,
        "Renamed in another window"
    );
    state.apply(DatSourcesPageAction::ValidateAll);
    finish(&mut state);
    let preview = state.view().recognition.safe;
    state.apply(DatSourcesPageAction::ApplyRecognisedSystems { preview });
    assert!(state.view().recognition.message.unwrap().is_ok());
    assert_eq!(
        saved_platforms(&config)[0].1.as_deref(),
        Some("Game Boy Color")
    );
}

#[test]
fn save_setup_never_overwrites_an_edit_made_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), CATALOGUES);
    let mut state = page(dir.path());
    state.apply(DatSourcesPageAction::SetEnabled {
        id: "src-901".into(),
        enabled: false,
    });
    edit_elsewhere(&config);
    let after_edit = std::fs::read(&config).unwrap();
    state.apply(DatSourcesPageAction::Save);
    match &state.save_state {
        DatSaveState::Failed(error) => assert!(error.contains("changed somewhere else"), "{error}"),
        other => panic!("save must be refused, got {other:?}"),
    }
    assert_eq!(std::fs::read(&config).unwrap(), after_edit);
}

#[test]
fn a_single_assignment_never_overwrites_an_edit_made_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), CATALOGUES);
    let mut state = page(dir.path());
    edit_elsewhere(&config);
    let after_edit = std::fs::read(&config).unwrap();
    state.apply(DatSourcesPageAction::AssignPlatformNow {
        id: "src-170".into(),
        platform: "Game Boy Advance".into(),
    });
    let result = state.view().platform_assignment.unwrap();
    assert!(
        matches!(&result, Err(error) if error.contains("changed somewhere else")),
        "{result:?}"
    );
    assert_eq!(std::fs::read(&config).unwrap(), after_edit);
}

#[test]
fn choosing_extras_is_an_individual_explicit_choice() {
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), CATALOGUES);
    let mut state = page(dir.path());
    state.apply(DatSourcesPageAction::ValidateAll);
    finish(&mut state);
    state.apply(DatSourcesPageAction::AssignPlatformNow {
        id: "src-170".into(),
        platform: "Game Boy Advance".into(),
    });
    assert!(state.view().platform_assignment.unwrap().is_ok());
    let saved = saved_platforms(&config);
    assert_eq!(saved[1].1.as_deref(), Some("Game Boy Advance"));
    // The ordinary list was not touched by that choice.
    assert_eq!(saved[0].1, None);
    let row = state
        .view()
        .recognition
        .rows
        .into_iter()
        .find(|row| row.source_id == "src-170")
        .unwrap();
    // The choice is kept, and the row still says what the catalogue holds.
    let text = super::recognition::row_text(&row);
    assert!(
        text.starts_with("Used for Nintendo Game Boy Advance (your choice). The catalogue says:")
            && text.contains("e-Reader cards"),
        "{text}"
    );
    assert_eq!(row.group, RecognitionGroup::AlreadySet);
}

#[test]
fn a_replaced_catalogue_no_longer_backs_its_automatically_set_system() {
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), &[("src-165", "Nintendo - Game Boy Color")]);
    let mut state = page(dir.path());
    let mut ui = DatSourcesPageUi::default();
    state.apply(DatSourcesPageAction::ValidateAll);
    finish(&mut state);
    let preview = state.view().recognition.safe.clone();
    state.apply(DatSourcesPageAction::ApplyRecognisedSystems { preview });
    assert_eq!(
        saved_platforms(&config)[0].1.as_deref(),
        Some("Game Boy Color")
    );

    // The catalogue is replaced by extras for the same system.
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(
        dir.path().join("src-165.dat"),
        dat("Nintendo - Game Boy Color (Private)"),
    )
    .unwrap();
    let row = state.view().recognition.rows[0].clone();
    assert_eq!(row.group, RecognitionGroup::NeedsCheck);
    assert!(
        super::recognition::row_text(&row).contains("check catalogues again"),
        "{row:?}"
    );

    state.apply(DatSourcesPageAction::ValidateAll);
    finish(&mut state);
    let view = state.view();
    let row = view.recognition.rows[0].clone();
    assert_eq!(row.group, RecognitionGroup::Conflict);
    let text = super::recognition::row_text(&row);
    assert!(
        text.starts_with(
            "Set to Nintendo Game Boy Color automatically, but the catalogue now says:"
        ) && text.contains("Nothing was changed"),
        "{text}"
    );
    let summary = render(&view, &mut ui).join("\n");
    assert!(
        summary.contains("1 catalogue doesn\u{2019}t confirm the system set for it"),
        "{summary}"
    );
    // The system itself is never erased by recognition.
    assert_eq!(
        saved_platforms(&config)[0].1.as_deref(),
        Some("Game Boy Color")
    );
}

#[test]
fn applying_systems_and_undoing_them_each_ask_identification_once() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path(), CATALOGUES);
    let mut state = page(dir.path());
    state.apply(DatSourcesPageAction::ValidateAll);
    finish(&mut state);
    let preview = state.view().recognition.safe.clone();
    assert!(!preview.is_empty());

    let start = state.identity_enrichment_generation();
    state.apply(DatSourcesPageAction::ApplyRecognisedSystems { preview });
    assert_eq!(state.identity_enrichment_generation(), start + 1);
    state.apply(DatSourcesPageAction::UndoRecognisedSystems);
    assert_eq!(state.identity_enrichment_generation(), start + 2);
    // Nothing is left to undo, so nothing is asked for.
    state.apply(DatSourcesPageAction::UndoRecognisedSystems);
    assert_eq!(state.identity_enrichment_generation(), start + 2);
}

#[test]
fn undo_still_works_after_reloading_a_setup_changed_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), CATALOGUES);
    let mut state = page(dir.path());
    let mut ui = DatSourcesPageUi::default();
    state.apply(DatSourcesPageAction::ValidateAll);
    finish(&mut state);
    let preview = state.view().recognition.safe.clone();
    state.apply(DatSourcesPageAction::ApplyRecognisedSystems { preview });
    edit_elsewhere(&config);

    state.apply(DatSourcesPageAction::UndoRecognisedSystems);
    let text = render(&state.view(), &mut ui).join("\n");
    assert!(text.contains("changed somewhere else"), "{text}");
    assert_eq!(
        saved_platforms(&config)[0].1.as_deref(),
        Some("Game Boy Color")
    );

    let action = click(&state.view(), &mut ui, "Reload setup");
    state.apply(action);
    let action = click(&state.view(), &mut ui, "Undo");
    state.apply(action);
    assert!(
        saved_platforms(&config)
            .iter()
            .all(|(_, platform, _)| platform.is_none())
    );
    // The edit made elsewhere survives the undo.
    let (registry, _) =
        DatSourceRegistry::from_config(&load_dat_sources_config_from(&config).unwrap());
    assert_eq!(
        registry.entries()[0].display_name,
        "Renamed in another window"
    );
}

#[test]
fn undo_is_still_offered_after_restarting_emuwiz() {
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), CATALOGUES);
    {
        let mut state = page(dir.path());
        state.apply(DatSourcesPageAction::ValidateAll);
        finish(&mut state);
        let preview = state.view().recognition.safe.clone();
        state.apply(DatSourcesPageAction::ApplyRecognisedSystems { preview });
        assert_eq!(
            saved_platforms(&config)[0].1.as_deref(),
            Some("Game Boy Color")
        );
    }
    // A new page reads only the saved files, as after a restart.
    let mut state = page(dir.path());
    let mut ui = DatSourcesPageUi::default();
    let undo = state.view().recognition.undo.clone().unwrap();
    assert_eq!(undo.catalogues.len(), 1);
    let action = click(&state.view(), &mut ui, "Undo");
    assert_eq!(action, DatSourcesPageAction::UndoRecognisedSystems);
    state.apply(action);
    assert!(
        saved_platforms(&config)
            .iter()
            .all(|(_, platform, _)| platform.is_none())
    );
    assert!(state.view().recognition.undo.is_none());
    // Pressing Undo again changes nothing.
    let saved = std::fs::read(&config).unwrap();
    state.apply(DatSourcesPageAction::UndoRecognisedSystems);
    assert_eq!(std::fs::read(&config).unwrap(), saved);
    let text = render(&state.view(), &mut ui).join("\n");
    assert!(text.contains("There is nothing to undo."), "{text}");
}

#[test]
fn the_catalogue_picker_says_who_set_each_system() {
    use archivefs_core::dat::catalogue_selection::{
        CatalogueInventoryInputs, list_installed_catalogues,
    };
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), CATALOGUES);
    let mut state = page(dir.path());
    state.apply(DatSourcesPageAction::ValidateAll);
    finish(&mut state);
    let preview = state.view().recognition.safe.clone();
    state.apply(DatSourcesPageAction::ApplyRecognisedSystems { preview });
    state.apply(DatSourcesPageAction::AssignPlatformNow {
        id: "src-170".into(),
        platform: "Game Boy Advance".into(),
    });
    // A system an older build saved, with no record of who set it.
    let (mut registry, _) =
        DatSourceRegistry::from_config(&load_dat_sources_config_from(&config).unwrap());
    registry.get_mut("src-901").unwrap().platform = Some("Game Boy Color".into());
    save_dat_sources_config_to(&config, &registry.to_config()).unwrap();

    let (registry, _) =
        DatSourceRegistry::from_config(&load_dat_sources_config_from(&config).unwrap());
    let labels: Vec<(String, String)> = list_installed_catalogues(CatalogueInventoryInputs {
        local_registry: &registry,
        managed_sources: &Default::default(),
        managed_root: dir.path(),
        limits: Default::default(),
    })
    .iter()
    .map(|summary| {
        (
            summary.display_name.clone(),
            crate::dat_catalogue_picker::platform_label(summary),
        )
    })
    .collect();
    let label = |name: &str| {
        labels
            .iter()
            .find(|(display, _)| display.ends_with(name))
            .unwrap()
            .1
            .clone()
    };
    assert!(
        label("Nintendo - Game Boy Color").ends_with("(set from the catalogue\u{2019}s own name)"),
        "{labels:?}"
    );
    assert!(label("(e-Reader)").ends_with("(your choice)"), "{labels:?}");
    assert!(
        label("Source Code - Nintendo - Game Boy Color").ends_with("(not recorded who set it)"),
        "{labels:?}"
    );
}

#[test]
fn a_non_redump_catalogue_is_shown_for_review_and_only_set_by_a_person() {
    let dir = tempfile::tempdir().unwrap();
    let config = setup(
        dir.path(),
        &[
            ("src-165", "Nintendo - Game Boy Color"),
            ("src-300", "Non-Redump - Sega - Dreamcast"),
        ],
    );
    let mut state = page(dir.path());
    let mut ui = DatSourcesPageUi::default();
    state.apply(DatSourcesPageAction::ValidateAll);
    finish(&mut state);
    let view = state.view();
    let text = render(&view, &mut ui).join("\n");
    assert!(
        text.contains(
            "1 catalogue of discs collected outside Redump needs your review (never set automatically)"
        ),
        "{text}"
    );
    // The check opens the preview itself; the Review button only returns after Cancel.
    assert!(text.contains("These systems will be set"), "{text}");
    // Excluded from Apply all safe matches.
    assert_eq!(
        view.recognition
            .safe
            .iter()
            .map(|item| item.source_id.as_str())
            .collect::<Vec<_>>(),
        ["src-165"]
    );
    let row = view
        .recognition
        .rows
        .iter()
        .find(|row| row.source_id == "src-300")
        .unwrap()
        .clone();
    assert_eq!(row.group, RecognitionGroup::NeedsReview);
    let text = super::recognition::row_text(&row);
    assert!(
        text.starts_with("Sega Dreamcast discs collected outside Redump. Never set automatically"),
        "{text}"
    );
    // The catalogue's own identity is shown next to the choice.
    let identity = super::recognition::identity_text(&row);
    assert!(
        identity.contains("\u{201c}Non-Redump - Sega - Dreamcast\u{201d}")
            && identity.contains("src-300.dat"),
        "{identity}"
    );
    assert_eq!(
        super::recognition::individual_choice(&row),
        Some("Dreamcast")
    );
    assert!(
        super::recognition::review_hover("Dreamcast").contains("your own choice"),
        "the button says it is a manual choice"
    );

    // Applying every safe match leaves it alone.
    let preview = view.recognition.safe.clone();
    state.apply(DatSourcesPageAction::ApplyRecognisedSystems { preview });
    assert_eq!(saved_platforms(&config)[1].1, None);

    // The person's explicit choice is saved as theirs.
    state.apply(DatSourcesPageAction::AssignPlatformNow {
        id: "src-300".into(),
        platform: "Dreamcast".into(),
    });
    assert!(state.view().platform_assignment.unwrap().is_ok());
    let (registry, _) =
        DatSourceRegistry::from_config(&load_dat_sources_config_from(&config).unwrap());
    let entry = registry.get("src-300").unwrap();
    assert_eq!(entry.platform.as_deref(), Some("Dreamcast"));
    assert_eq!(
        entry.platform_provenance(),
        archivefs_core::dat::sources::PlatformProvenance::ChosenByPerson
    );
    let row = state
        .view()
        .recognition
        .rows
        .into_iter()
        .find(|row| row.source_id == "src-300")
        .unwrap();
    assert_eq!(row.group, RecognitionGroup::AlreadySet);
    assert!(
        super::recognition::row_text(&row).starts_with("Used for Sega Dreamcast (your choice)."),
        "{row:?}"
    );
    // Undo only reverses the automatic apply, never the person's choice.
    state.apply(DatSourcesPageAction::UndoRecognisedSystems);
    let saved = saved_platforms(&config);
    assert_eq!(saved[0].1, None);
    assert_eq!(saved[1].1.as_deref(), Some("Dreamcast"));
}

#[test]
fn undo_leaves_a_system_changed_since_as_unrecorded_in_the_page_too() {
    use archivefs_core::dat::sources::PlatformProvenance;
    let dir = tempfile::tempdir().unwrap();
    let config = setup(
        dir.path(),
        &[
            ("src-a", "Nintendo - Game Boy Color"),
            ("src-b", "Nintendo - Game Boy Advance"),
        ],
    );
    let mut state = page(dir.path());
    state.apply(DatSourcesPageAction::ValidateAll);
    finish(&mut state);
    let preview = state.view().recognition.safe.clone();
    assert_eq!(preview.len(), 2);
    state.apply(DatSourcesPageAction::ApplyRecognisedSystems { preview });

    // A build that does not record who set a system changes one of them,
    // keeping the fields it does not know about.
    let (mut registry, _) =
        DatSourceRegistry::from_config(&load_dat_sources_config_from(&config).unwrap());
    registry.get_mut("src-a").unwrap().platform = Some("Game Boy".into());
    save_dat_sources_config_to(&config, &registry.to_config()).unwrap();
    state.apply(DatSourcesPageAction::ReloadSetup);

    state.apply(DatSourcesPageAction::UndoRecognisedSystems);
    let (saved, _) =
        DatSourceRegistry::from_config(&load_dat_sources_config_from(&config).unwrap());
    let on_disk = saved.get("src-a").unwrap();
    assert_eq!(on_disk.platform.as_deref(), Some("Game Boy"));
    assert_eq!(
        on_disk.platform_provenance(),
        PlatformProvenance::Unrecorded
    );
    assert_eq!(saved.get("src-b").unwrap().platform, None);
    // The page's unsaved copy says the same, so Save setup cannot write the
    // recognised label back.
    let draft = state.draft.get("src-a").unwrap();
    assert_eq!(draft.platform.as_deref(), Some("Game Boy"));
    assert_eq!(draft.platform_recognised_from, None);
    assert_eq!(draft.recognition_receipt, None);
    assert_eq!(draft.platform_provenance(), PlatformProvenance::Unrecorded);
    assert_eq!(state.draft.get("src-b").unwrap().platform, None);
}

fn mame_setup(root: &Path) -> PathBuf {
    let mut registry = DatSourceRegistry::new();
    let path = root.join("mame.dat");
    std::fs::write(
        &path,
        r#"<?xml version="1.0"?><mame build="0.174"><machine name="pacman"><rom name="a.bin" size="4" crc="d87f7e0c"/></machine></mame>"#,
    )
    .unwrap();
    registry
        .add(DatSourceEntry::new(
            "mame-1".to_string(),
            "MAME 0.174 Arcade".to_string(),
            path,
            DatSourceKind::File,
        ))
        .unwrap();
    let config = root.join("dat_sources.toml");
    save_dat_sources_config_to(&config, &registry.to_config()).unwrap();
    config
}

#[test]
fn one_guided_step_checks_assigns_arcade_and_keeps_the_result() {
    let dir = tempfile::tempdir().unwrap();
    let config = mame_setup(dir.path());
    let mut state = page(dir.path());
    // Fresh profile: a MAME catalogue is installed but never checked.
    assert_eq!(
        super::super::arcade_setup_state(&state.view()),
        super::super::ArcadeSetupState::NeedsCheck
    );

    state.apply(DatSourcesPageAction::SetUpArcadeVerification);
    finish(&mut state);

    // Assigned the Arcade system, journaled with a receipt Undo can use.
    assert_eq!(
        saved_platforms(&config),
        vec![("mame-1".into(), Some("Arcade".into()), true)]
    );
    // The check result was saved with it: a fresh page load (a new session)
    // sees a checked catalogue, not "needs checking".
    let reloaded = page(dir.path());
    assert_eq!(
        super::super::arcade_setup_state(&reloaded.view()),
        super::super::ArcadeSetupState::Ready
    );
    assert!(state.view().recognition.undo.is_some(), "Undo is offered");
    let text = render(&state.view(), &mut DatSourcesPageUi::default()).join("\n");
    assert!(
        text.contains("Arcade catalogues checked and saved"),
        "{text}"
    );
}

/// Identify Games and the Sources page ask without the catalogues page ever
/// being drawn. Files of a list this long are looked at beside the window.
#[test]
fn a_long_list_tells_other_pages_the_same() {
    use super::super::ArcadeSetupState;
    let dir = tempfile::tempdir().unwrap();
    let config = mame_setup(dir.path());
    let mut state = page(dir.path());
    state.apply(DatSourcesPageAction::SetUpArcadeVerification);
    finish(&mut state);
    let (mut registry, _) =
        DatSourceRegistry::from_config(&load_dat_sources_config_from(&config).unwrap());
    for number in 0..200 {
        let path = dir.path().join(format!("{number}.dat"));
        std::fs::write(&path, dat("Nintendo - Game Boy")).unwrap();
        let name = number.to_string();
        registry
            .add(DatSourceEntry::new(
                name.clone(),
                name,
                path,
                DatSourceKind::File,
            ))
            .unwrap();
    }
    assert_eq!(registry.entries().len(), 201);
    save_dat_sources_config_to(&config, &registry.to_config()).unwrap();

    let mut state = page(dir.path());
    let arcade = |state: &DatSourcesPageState| super::super::arcade_setup_state(&state.view());
    let settle = |state: &mut DatSourcesPageState| {
        let begun = std::time::Instant::now();
        loop {
            state.poll();
            if !state.file_looks.is_looking() && !state.is_busy() {
                break;
            }
            assert!(begun.elapsed().as_secs() < 30, "never settled");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    assert_eq!(arcade(&state), ArcadeSetupState::Ready, "not looked at yet");
    settle(&mut state);
    assert_eq!(arcade(&state), ArcadeSetupState::Ready);

    // The file is another one than was checked.
    std::fs::write(dir.path().join("mame.dat"), "something else").unwrap();
    let begun = std::time::Instant::now();
    while arcade(&state) == ArcadeSetupState::Ready {
        assert!(begun.elapsed().as_secs() < 30, "never noticed");
        settle(&mut state);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let view = state.view();
    let mame = view.rows.iter().find(|row| row.id == "mame-1").unwrap();
    assert!(mame.health_stale, "the Sources page says stale validation");
}

#[test]
fn without_any_mame_catalogue_the_state_says_so() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path(), CATALOGUES);
    let state = page(dir.path());
    assert_eq!(
        super::super::arcade_setup_state(&state.view()),
        super::super::ArcadeSetupState::NoCatalogue
    );
}

#[test]
fn arcade_setup_never_saves_unrelated_unsaved_catalogue_edits() {
    let dir = tempfile::tempdir().unwrap();
    let config = mame_setup(dir.path());
    let mut state = page(dir.path());
    // An unsaved edit the person has not reviewed.
    state.draft.get_mut("mame-1").unwrap().display_name = "MAME renamed, unsaved".into();
    state.apply(DatSourcesPageAction::SetUpArcadeVerification);
    finish(&mut state);
    let (saved, _) =
        DatSourceRegistry::from_config(&load_dat_sources_config_from(&config).unwrap());
    let entry = saved.get("mame-1").unwrap();
    assert_eq!(
        entry.display_name, "MAME 0.174 Arcade",
        "edit was not saved"
    );
    assert_eq!(entry.platform, None, "nothing was assigned");
    let text = render(&state.view(), &mut DatSourcesPageUi::default()).join("\n");
    assert!(text.contains("unsaved catalogue changes"), "{text}");
}

#[test]
fn arcade_setup_does_not_claim_success_without_a_usable_mame_catalogue() {
    let dir = tempfile::tempdir().unwrap();
    let config = mame_setup(dir.path());
    let (mut registry, _) =
        DatSourceRegistry::from_config(&load_dat_sources_config_from(&config).unwrap());
    registry.get_mut("mame-1").unwrap().enabled = false;
    save_dat_sources_config_to(&config, &registry.to_config()).unwrap();
    let mut state = page(dir.path());
    state.apply(DatSourcesPageAction::SetUpArcadeVerification);
    finish(&mut state);
    let text = render(&state.view(), &mut DatSourcesPageUi::default()).join("\n");
    assert!(!text.contains("checked and saved"), "{text}");
    assert!(text.contains("No usable MAME catalogue"), "{text}");
}

#[test]
fn a_reconcile_sets_certain_systems_says_so_and_undo_is_remembered() {
    use crate::dat_sources_page::pack_autodetect::{Reconciled, reconcile_catalogues};
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), CATALOGUES);
    let automatic = dir.path().join("auto_catalogues.json");
    let mut state = page(dir.path());
    // Never checked: nothing is certain yet, so nothing is set.
    assert_eq!(
        reconcile_catalogues(&automatic, &config, None),
        Reconciled::default()
    );
    // The check of a pack just imported saves itself.
    state.apply(DatSourcesPageAction::ValidateAll);
    state.pack_checks_autosave = true;
    finish(&mut state);
    assert!(!state.is_dirty(), "the checks were saved");

    let reconciled = reconcile_catalogues(&automatic, &config, None);
    assert_eq!(reconciled.systems_set, 1);
    let list = state.list_known().read_now(&config);
    let told = state.identity_enrichment_generation;
    let (answer, receiver) = std::sync::mpsc::channel();
    state.pack_reconcile = Some(receiver);
    answer.send((reconciled, Some(list))).unwrap();
    assert!(state.poll_pack_reconcile());
    assert!(state.identity_enrichment_generation > told);
    // What it changed itself does not start it again.
    assert!(!state.poll_pack_reconcile());
    assert!(state.pack_reconcile.is_none());
    assert_eq!(
        saved_platforms(&config)[0].1.as_deref(),
        Some("Game Boy Color")
    );
    assert_eq!(
        state.draft.get("src-165").unwrap().platform.as_deref(),
        Some("Game Boy Color")
    );
    let notice = state.view().pack_notice.unwrap();
    assert!(
        notice.contains("set the system for 1 catalogue"),
        "{notice}"
    );
    // It names the real way to change or take off the system (Change\u{2026} or
    // Clear on the row, then Save), not an Undo that belongs to something else.
    assert!(
        notice.contains(
            "To change it or take it off, press Change\u{2026} or Clear beside that catalogue in the list below, then Save under \u{201c}Unsaved changes\u{201d} above the list."
        ),
        "{notice}"
    );
    assert!(!notice.contains("undo"), "{notice}");

    state.apply(DatSourcesPageAction::UndoRecognisedSystems);
    assert!(!state.is_dirty());
    assert_eq!(
        reconcile_catalogues(&automatic, &config, None),
        Reconciled::default(),
        "an undone system stays undone"
    );
    assert_eq!(saved_platforms(&config)[0].1, None);
}

#[test]
fn a_reconcile_leaves_systems_alone_when_automatic_catalogues_are_off() {
    use crate::dat_sources_page::pack_autodetect::{Reconciled, reconcile_catalogues};
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), CATALOGUES);
    let mut state = page(dir.path());
    state.apply(DatSourcesPageAction::ValidateAll);
    state.pack_checks_autosave = true;
    finish(&mut state);
    let automatic = dir.path().join("auto_catalogues.json");
    std::fs::write(&automatic, r#"{"enabled": false}"#).unwrap();
    assert_eq!(
        reconcile_catalogues(&automatic, &config, None),
        Reconciled::default()
    );
    assert_eq!(saved_platforms(&config)[0].1, None);
}

/// A list left off for want of a system is switched on by itself only while
/// automatic catalogues are on.
#[test]
fn a_left_off_catalogue_stays_off_while_automatic_catalogues_are_off() {
    use crate::dat_sources_page::pack_autodetect::{Reconciled, reconcile_catalogues};
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), CATALOGUES);
    let (mut registry, _) =
        DatSourceRegistry::from_config(&load_dat_sources_config_from(&config).unwrap());
    let entry = registry.get_mut("src-165").unwrap();
    entry.enabled = false;
    // As the import of a pack leaves it.
    entry.origin = Some("browser-assisted No-Intro pack import".into());
    save_dat_sources_config_to(&config, &registry.to_config()).unwrap();
    let automatic = dir.path().join("auto_catalogues.json");
    let on = || {
        let list = load_dat_sources_config_from(&config).unwrap();
        let (registry, _) = DatSourceRegistry::from_config(&list);
        registry.get("src-165").unwrap().enabled
    };
    let state = |enabled| format!(r#"{{"enabled": {enabled}, "inactive_pack_ids": ["src-165"]}}"#);
    std::fs::write(&automatic, state(false)).unwrap();
    assert_eq!(
        reconcile_catalogues(&automatic, &config, None),
        Reconciled::default()
    );
    assert!(!on());
    std::fs::write(&automatic, state(true)).unwrap();
    let done = reconcile_catalogues(&automatic, &config, None);
    assert_eq!(done.switched_on, 1);
    assert!(on());
}

/// Catalogues that have been read, while automatic catalogues are off.
fn read_with_automatic_off(root: &Path) -> (PathBuf, PathBuf, DatSourcesPageState) {
    let config = setup(root, CATALOGUES);
    let automatic = root.join("auto_catalogues.json");
    std::fs::write(&automatic, r#"{"enabled": false}"#).unwrap();
    let mut state = page(root);
    state.apply(DatSourcesPageAction::ValidateAll);
    state.pack_checks_autosave = true;
    finish(&mut state);
    // The save above asks for a reconcile on its own thread, started while the
    // switch is off. A test that turns the switch on next must not meet it
    // half done (it would read the switch on, and file a system), so it
    // finishes here, as the answer of a look that found nothing to do.
    let deadline = Instant::now() + Duration::from_secs(30);
    while state.pack_reconcile.is_some() {
        state.poll();
        assert!(Instant::now() < deadline, "the reconcile never ended");
        std::thread::sleep(Duration::from_millis(5));
    }
    (config, automatic, state)
}

/// Polls until the look at the catalogues has begun and ended.
fn look(state: &mut DatSourcesPageState) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        state.poll();
        if state.pack_look_wanted.is_none()
            && state.pack_detect.is_none()
            && state.pack_reconcile.is_none()
        {
            return;
        }
        assert!(Instant::now() < deadline, "never looked");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Until dev.10.5 the look belonged to the start alone: switched on later, the
/// catalogues stayed without a system until EmuWiz was started again.
#[test]
fn turning_automatic_catalogues_on_sets_the_certain_systems_now_and_off_undoes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (config, automatic, mut state) = read_with_automatic_off(dir.path());
    let context = egui::Context::default();
    look(&mut state);
    assert_eq!(saved_platforms(&config)[0].1, None);

    // It waits for what is not saved.
    state.apply(DatSourcesPageAction::SetEnabled {
        id: "src-901".into(),
        enabled: false,
    });
    state.auto_card.turn(&automatic, true, &context);
    state.poll();
    let said = state.auto_card.message().unwrap().to_string();
    assert!(said.contains("saved or reverted"), "{said}");
    assert!(state.pack_look_wanted.is_some());
    assert_eq!(saved_platforms(&config)[0].1, None);

    state.apply(DatSourcesPageAction::SetEnabled {
        id: "src-901".into(),
        enabled: true,
    });
    look(&mut state);
    let set = |config: &Path| saved_platforms(config)[0].1.clone();
    assert_eq!(set(&config).as_deref(), Some("Game Boy Color"));
    assert!(state.take_automatic_turned_on(), "for the window");
    assert!(!state.take_automatic_turned_on(), "once");
    assert_eq!(state.auto_card.message(), None);

    let before = std::fs::read(&config).unwrap();
    state.auto_card.turn(&automatic, false, &context);
    look(&mut state);
    assert!(!state.take_automatic_turned_on());
    assert_eq!(std::fs::read(&config).unwrap(), before);

    // With nothing left to do it says so.
    state.auto_card.turn(&automatic, true, &context);
    look(&mut state);
    let said = state.auto_card.message().unwrap().to_string();
    assert!(said.contains("EmuWiz has looked"), "{said}");
    assert_eq!(std::fs::read(&config).unwrap(), before);
}

/// A No-Intro pack in Downloads, as the look finds it.
fn found_pack(root: &Path) -> archivefs_core::dat::pack_detect::DetectedPack {
    archivefs_core::dat::pack_detect::DetectedPack {
        path: root.join("Downloads/No-Intro Love Pack.zip"),
        kind: archivefs_core::dat::pack_detect::DetectedPackKind::NoIntro,
        dat_count: 200,
        dat_names: Default::default(),
        size_bytes: 5_000_000,
        modified_unix_seconds: 1,
    }
}

#[test]
fn what_a_look_finds_after_the_switch_went_off_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (config, automatic, mut state) = read_with_automatic_off(dir.path());
    let context = egui::Context::default();
    let before = std::fs::read(&config).unwrap();
    state.auto_card.turn(&automatic, true, &context);
    let turned = state.auto_card.take_turned().unwrap();
    state.automatic_catalogues_turned(turned);
    // The look runs, and its answer comes after the switch went off.
    state.pack_look_wanted = None;
    let (sender, receiver) = std::sync::mpsc::channel();
    state.pack_detect = Some(receiver);
    state.poll();
    state.auto_card.turn(&automatic, false, &context);
    state.poll();
    let found = vec![found_pack(dir.path())];
    sender
        .send((None, found, Default::default(), None))
        .unwrap();
    look(&mut state);
    assert!(state.update_all.found_pack.is_none());
    assert!(!state.is_busy());
    assert_eq!(state.auto_card.message(), None);
    // The worker's own last step looks at the switch, too.
    let set =
        crate::dat_sources_page::pack_autodetect::reconcile_catalogues(&automatic, &config, None);
    assert_eq!(set, Default::default());
    assert_eq!(std::fs::read(&config).unwrap(), before);
}

#[test]
fn turning_automatic_catalogues_on_never_changes_a_system_a_person_chose() {
    let dir = tempfile::tempdir().unwrap();
    let (config, automatic, mut state) = read_with_automatic_off(dir.path());
    // Another one than its header names.
    state.apply(DatSourcesPageAction::AssignPlatformNow {
        id: "src-165".into(),
        platform: "Virtual Boy".into(),
    });
    let chosen = std::fs::read(&config).unwrap();
    state
        .auto_card
        .turn(&automatic, true, &egui::Context::default());
    look(&mut state);
    assert_eq!(
        saved_platforms(&config)[0].1.as_deref(),
        Some("Virtual Boy")
    );
    assert_eq!(std::fs::read(&config).unwrap(), chosen);
}

#[test]
fn a_restart_keeps_the_switch_and_what_it_did_and_does_nothing_twice() {
    use archivefs_core::dat::auto_catalogues::AutoState;
    let dir = tempfile::tempdir().unwrap();
    let (config, automatic, mut state) = read_with_automatic_off(dir.path());
    let context = egui::Context::default();
    state.auto_card.turn(&automatic, true, &context);
    look(&mut state);
    assert!(state.act_on_detected_packs(vec![found_pack(dir.path())]));
    // Until its lists are in use or declined, the next start finds it again.
    assert!(state.update_all.found_pack.is_some());
    assert!(AutoState::load(&automatic).unwrap().packs_seen.is_empty());
    state.update_all.pack_folder = Some(found_pack(dir.path()).path);
    state.settle_pack_folder(true);
    // Undone, it does not come back by itself either.
    use archivefs_core::identity_source::no_intro as pack;
    state.finish_no_intro_rollback(Ok(pack::NoIntroPackActivationReport {
        import: pack::NoIntroPackImportReport {
            status: pack::NoIntroPackImportStatus::Updated,
            pack_sha256: "0".repeat(64),
            snapshot_path: dir.path().join("earlier"),
            accepted: Vec::new(),
            rejected: Vec::new(),
        },
        verification:
            archivefs_core::identity_source::managed_snapshot::VerificationFreshness::NeedsRecheck,
    }));
    look(&mut state);
    let list = std::fs::read(&config).unwrap();
    let switch = std::fs::read(&automatic).unwrap();
    assert!(AutoState::load(&automatic).unwrap().enabled);
    drop(state);

    let mut state = page(dir.path());
    assert_eq!(
        state.draft.get("src-165").unwrap().platform.as_deref(),
        Some("Game Boy Color")
    );
    // What a start does with the switch on: the same look, with the same pack
    // still in Downloads.
    state.pack_look_wanted = Some(context);
    look(&mut state);
    assert!(!state.act_on_detected_packs(vec![found_pack(dir.path())]));
    assert!(state.update_all.found_pack.is_none());
    assert_eq!(state.view().pack_notice, None);
    assert_eq!(std::fs::read(&config).unwrap(), list);
    assert_eq!(std::fs::read(&automatic).unwrap(), switch);
}

/// The page never says that everything is ready while games wait for a
/// catalogue that only lacks its system.
#[test]
fn a_catalogue_without_its_certain_system_is_told_and_one_press_sets_it() {
    use archivefs_core::dat::workflow_status::{Step, SystemWithoutCatalogue};
    let dir = tempfile::tempdir().unwrap();
    let (config, _, mut state) = read_with_automatic_off(dir.path());
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = |state: &DatSourcesPageState| {
        state.workflow_status(crate::workflow_status_view::Identification {
            games: Some(Default::default()),
            systems_without_catalogue: vec![SystemWithoutCatalogue {
                system: "Game Boy Color".into(),
                games: 3,
                ..Default::default()
            }],
            ..Default::default()
        })
    };
    let step = Step::SetSystems {
        ids: vec!["src-165".into()],
    };
    while !status(&state).needs.iter().any(|need| need.step == step) {
        assert!(Instant::now() < deadline, "{:?}", status(&state));
        state.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
    // An offer: everything else works without it.
    assert_eq!(status(&state).next_step(), None);
    assert_eq!(saved_platforms(&config)[0].1, None, "only told");

    assert!(state.take_status_step(&step));
    assert_eq!(
        saved_platforms(&config)[0].1.as_deref(),
        Some("Game Boy Color")
    );
    while status(&state).needs.iter().any(|need| need.step == step) {
        assert!(Instant::now() < deadline, "{:?}", status(&state));
        state.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_wrong_system_can_be_replaced_by_the_one_the_catalogue_names() {
    let dir = tempfile::tempdir().unwrap();
    let (config, _, mut state) = read_with_automatic_off(dir.path());
    let named = |state: &DatSourcesPageState, id: &str| {
        let rows = state.view().rows;
        rows.iter().find(|row| row.id == id).unwrap().named_system
    };
    for id in ["src-165", "src-170", "src-901"] {
        state.apply(DatSourcesPageAction::AssignPlatformNow {
            id: id.into(),
            platform: "Virtual Boy".into(),
        });
    }
    assert_eq!(named(&state, "src-165"), Some("Game Boy Color"));
    // Part of a system's games, or no games: nothing to offer for certain.
    assert_eq!(named(&state, "src-170"), None);
    assert_eq!(named(&state, "src-901"), None);
    let rows = state.view().rows;
    let row = rows.iter().find(|row| row.id == "src-165").unwrap();
    let mut ui_state = DatSourcesPageUi::default();
    let context = egui::Context::default();
    let mut frame = |events| {
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        let mut action = None;
        let output = context.run(input, |context| {
            egui::CentralPanel::default().show(context, |ui| {
                action = crate::dat_sources_page::show_platform_control(ui, row, &mut ui_state);
            });
        });
        (output, action)
    };
    frame(Vec::new());
    let (output, _) = frame(Vec::new());
    let label = format!(
        "Use it for {}",
        archivefs_core::platform::display_name_for("Game Boy Color")
    );
    let button = output.shapes.iter().find_map(|shape| match &shape.shape {
        egui::Shape::Text(text) if text.galley.text() == label => {
            Some(text.pos + text.galley.size() * 0.5)
        }
        _ => None,
    });
    let pos = button.expect("beside the warning");
    let press = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    let (_, action) = frame(vec![
        egui::Event::PointerMoved(pos),
        press(true),
        press(false),
    ]);
    assert_eq!(
        saved_platforms(&config)[0].1.as_deref(),
        Some("Virtual Boy"),
        "a person chose it, so only a person changes it"
    );
    state.apply(action.expect("pressed"));
    assert_eq!(
        saved_platforms(&config)[0].1.as_deref(),
        Some("Game Boy Color")
    );
    assert!(!state.is_dirty());
    assert_eq!(named(&state, "src-165"), None);
}

#[test]
fn the_checks_of_an_import_never_save_an_edit_made_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), CATALOGUES);
    let mut state = page(dir.path());
    state.apply(DatSourcesPageAction::ValidateAll);
    state.pack_checks_autosave = true;
    state.apply(DatSourcesPageAction::SetEnabled {
        id: "src-901".into(),
        enabled: false,
    });
    finish(&mut state);
    assert!(state.is_dirty(), "left for the person to save");
    // The checks' own results are recorded at once; the edit is not: the
    // catalogue the person switched off is still on in the saved file.
    let enabled = |config: &Path| {
        saved_platforms(config)
            .into_iter()
            .find(|(id, _, _)| id == "src-901")
            .map(|(_, _, enabled)| enabled)
    };
    assert_eq!(
        enabled(&config),
        Some(true),
        "the unsaved edit must not reach the file"
    );
}

/// Only No-Intro's own catalogues are added from Downloads without a click,
/// whatever a ZIP and its folders are called.
#[test]
fn a_zip_in_downloads_without_no_intro_lists_is_left_alone() {
    use archivefs_core::dat::auto_catalogues::AutoState;
    use archivefs_core::dat::catalogue_import::{ImportReport, ListsRead};
    let dir = tempfile::tempdir().unwrap();
    let (config, automatic, mut state) = read_with_automatic_off(dir.path());
    let before = std::fs::read(&config).unwrap();
    let path = found_pack(dir.path()).path;
    state.update_all.found_pack = Some((path.clone(), "this file".into()));
    let read = ListsRead {
        report: ImportReport {
            imported: vec!["Sony - PlayStation".into()],
            ..Default::default()
        },
        ..Default::default()
    };
    state.lists_read(path, Ok(read));
    let notice = state.view().pack_notice.unwrap();
    assert!(notice.contains("nothing was added"), "{notice}");
    assert!(state.view().lists_import.is_empty());
    assert_eq!(std::fs::read(&config).unwrap(), before);
    let seen = AutoState::load(&automatic).unwrap().packs_seen;
    assert_eq!(seen, ["this file"]);
}
